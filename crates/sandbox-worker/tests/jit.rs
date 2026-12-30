//! JIT の差分テスト。同じ物を kwemu だけの VM と JIT を使う VM で動かし、結果を比べる。
//!
//! - 命令単位: `jit/cases/` のアセンブリ。書き方は `jit/prelude.S` にある。足したら [`INSTRUCTIONS`] に加える。
//!   `jit/random.rs` は、乱数で命令列を作る
//! - プログラム単位: [`PROGRAMS`]。initramfs のシェルで動かす
//!
//! 結果が同じでも、全て kwemu で動いていれば、変換器を何も確かめていない。変換できるようになった物には
//! [`Case::kwemu_per_round`] か [`Program::translated_percent`] を付け、機械語で動いたことも確かめる。
//!
//! この 2 つは、テストを動かすホストごとに値を決める関数にする。ホストの拡張 (SHA など) がなければ変換できない命令は、
//! 別のケースに分け、拡張があるときだけ値を返す (`is_x86_feature_detected!`)。値がなくても、結果は必ず比べる。
//!
//! 初回の実行から変換する設定で動かす。命令単位では、既定の設定でも比べる。

#[cfg(not(kernel_linked))]
#[test]
#[ignore = "kernel/out がない。kernel/build.sh を実行する"]
fn kernel() {}

#[cfg(kernel_linked)]
mod common;
#[cfg(kernel_linked)]
#[path = "jit/guest.rs"]
mod guest;
#[cfg(kernel_linked)]
#[path = "jit/random.rs"]
#[expect(dead_code, reason = "src/jit/differential.rs だけが使う物がある")]
mod random;

#[cfg(kernel_linked)]
mod linked {
    use std::io::{self, Write};
    use std::thread;

    use sandbox_worker::session::ExitStatus;
    use sandbox_worker::{JitCalls, JitSettings, JitStats};

    use super::common::{End, Machine, Output, SUCCESS, config};
    use super::guest::{ROUNDS, WRITTEN, build, compare, source};
    use super::random;

    struct Case {
        name: &'static str,
        source: fn(&str) -> String,
        /// 1 周のうち、kwemu で動いてよい命令の数。None なら、機械語で動いたことを確かめない。
        ///
        /// 1 周には、ケースの命令だけでなく、どのケースにも共通の部分 (始めの値の用意、CHECK、周の終わり) も
        /// 入る。0 にするには、それらも変換できる必要がある
        kwemu_per_round: fn() -> Option<u64>,
    }

    const INSTRUCTIONS: &[Case] = &[
        Case {
            kwemu_per_round: || common_kwemu(13, 0),
            ..Case::new("integer")
        },
        Case {
            // ページをまたぐ読み書きが 3 つ。aarch64 では、ベクトルの即値と複写の 8 つも
            kwemu_per_round: || vector_kwemu(5, 3, 8 + 3),
            ..Case::new("memory")
        },
        Case {
            // 実行したページへの書き込みと、DC CVAU と IC IVAU が 2 つずつ
            kwemu_per_round: || common_kwemu(3, 6),
            ..Case::new("branch")
        },
        Case {
            kwemu_per_round: || common_kwemu(1, 0),
            ..Case::new("control")
        },
        Case {
            // 実行したページへの書き込み
            kwemu_per_round: || common_kwemu(1, 6),
            ..Case::new("rewrite")
        },
        // カーネルが書いた後の動き方は、機械語の割合では決まらない
        Case::new("read"),
        Case {
            // 有効な拡張か kwemu の版で値が変わる ID レジスタ 3 つと、aarch64 では、FPCR と FPSR の読み書き 14 個
            kwemu_per_round: || common_kwemu(4, if TRANSLATES_FLOATS { 3 } else { 3 + 14 }),
            ..Case::new("system")
        },
        Case {
            kwemu_per_round: || common_kwemu(8, 0),
            ..Case::new("atomic")
        },
        Case {
            // FZ が 1 の 1 周分、NaN と範囲の外の値
            kwemu_per_round: || float_kwemu(92),
            ..Case::new("float")
        },
        Case {
            // aarch64 では、読み書きの他のベクトルの命令
            kwemu_per_round: || vector_kwemu(2, 0, 55),
            ..Case::new("vector")
        },
        Case {
            // ページをまたぐ読み書き。aarch64 では、構造体の読み書き 36 個と、ベクトルの命令 10 個の全て
            kwemu_per_round: || vector_kwemu(4, 4, 36 + 10),
            ..Case::new("structure")
        },
        Case {
            source: |_| random::integer(24),
            // 始めの値の読み込みのうち、ページをまたぐ LDP
            kwemu_per_round: || common_kwemu(24, 2),
            ..Case::new("random-integer")
        },
        Case {
            source: |_| random::float(16),
            // NaN、範囲の外の値、FZ
            kwemu_per_round: || float_kwemu(45),
            ..Case::new("random-float")
        },
        Case {
            source: |_| random::vector(16),
            // 始めの値の読み込みの、ページをまたぐ LDP。aarch64 では、16 組の 10 個ずつと、FPCR への 2 回ずつの書き込みも
            kwemu_per_round: || vector_kwemu(16, 1, 1 + 16 * (10 + 2)),
            ..Case::new("random-vector")
        },
        Case {
            source: |_| random::arithmetic(43),
            // 始めの値の読み込みの、ページをまたぐ LDP。aarch64 では、random-vector と同じ物も
            kwemu_per_round: || vector_kwemu(43, 3, 3 + 43 * (10 + 2)),
            ..Case::new("random-arithmetic")
        },
        Case {
            source: |_| random::float_vector(16),
            // NaN などの特別な値、FZ
            kwemu_per_round: || float_kwemu(45),
            ..Case::new("random-float-vector")
        },
        Case {
            source: |_| random::crypto(4),
            // random-vector と同じ物
            kwemu_per_round: || crypto_kwemu(4, 1, 1 + 4 * (10 + 2)),
            ..Case::new("random-crypto")
        },
    ];

    /// ケースの `others` 個の他に kwemu で動く、どのケースにも共通の命令の数。
    ///
    /// 周の始めと終わりと、`checks` 個の CHECK のそれぞれで、FPCR と FPSR を読み書きする。aarch64 では、まだ変換しない
    fn common_kwemu(checks: u64, others: u64) -> Option<u64> {
        let common = if TRANSLATES_FLOATS { 0 } else { 2 + 2 * checks };
        Some(common + others)
    }

    /// 浮動小数点を全て変換できるホストだけで確かめるケースの、kwemu で動いてよい命令の数
    fn float_kwemu(insns: u64) -> Option<u64> {
        translates_floats().then_some(insns)
    }

    /// 浮動小数点の、どの命令も変換するホストか。x86_64 でも、CPU か OS が対応しなければ、一部を kwemu に任せる
    fn translates_floats() -> bool {
        #[cfg(target_arch = "x86_64")]
        return is_x86_feature_detected!("sse4.1")
            && is_x86_feature_detected!("avx")
            && is_x86_feature_detected!("fma")
            && is_x86_feature_detected!("f16c");
        #[cfg(not(target_arch = "x86_64"))]
        false
    }

    /// ベクトルの命令があるケースの、[`common_kwemu`]。`others` に、x86_64 の数か、まだ変換しない aarch64 (#64) の数を渡す。
    ///
    /// x86_64 では、SSSE3 と SSE4.1 のないホストなら確かめない
    fn vector_kwemu(checks: u64, x86_64: u64, aarch64: u64) -> Option<u64> {
        #[cfg(target_arch = "x86_64")]
        if !(is_x86_feature_detected!("ssse3") && is_x86_feature_detected!("sse4.1")) {
            return None;
        }
        common_kwemu(checks, if TRANSLATES_FLOATS { x86_64 } else { aarch64 })
    }

    /// 暗号の命令があるケースの、[`vector_kwemu`]。x86_64 では、AES-NI、PCLMULQDQ、SHA-NI のないホストなら確かめない
    fn crypto_kwemu(checks: u64, x86_64: u64, aarch64: u64) -> Option<u64> {
        #[cfg(target_arch = "x86_64")]
        if !(is_x86_feature_detected!("aes")
            && is_x86_feature_detected!("pclmulqdq")
            && is_x86_feature_detected!("sha"))
        {
            return None;
        }
        common_kwemu(checks, if TRANSLATES_FLOATS { x86_64 } else { aarch64 })
    }

    /// FPCR と FPSR の読み書きと、FMOV などを変換するホストか (#64)
    const TRANSLATES_FLOATS: bool = cfg!(target_arch = "x86_64");

    impl Case {
        const fn new(name: &'static str) -> Self {
            Self {
                name,
                source: |name| source(&format!("cases/{name}.S")),
                kwemu_per_round: || None,
            }
        }

        fn build(&self) -> Vec<u8> {
            build(self.name, &(self.source)(self.name))
        }
    }

    struct Program {
        name: &'static str,
        script: &'static str,
        /// 実行した命令のうち、機械語で動くべき割合 (%)。None なら確かめない。シェルなど、同じ間に動いた
        /// 物も全て含む
        translated_percent: fn() -> Option<u64>,
    }

    impl Program {
        const fn new(name: &'static str, script: &'static str) -> Self {
            Self {
                name,
                script,
                translated_percent: || None,
            }
        }

        /// 変換できるホストで求める割合。測った値 (どれも 98% 以上) より少し低くする
        const fn percent(self, translated_percent: fn() -> Option<u64>) -> Self {
            Self {
                translated_percent,
                ..self
            }
        }
    }

    /// どれも、時刻や pid で変わる物を出力しない。
    const PROGRAMS: &[Program] = &[
        Program::new(
            "シェルのループ",
            "i=0; s=1; while [ $i -lt 2000 ]; do s=$((s * 31 % 65521)); i=$((i+1)); done; echo $s",
        )
        .percent(|| Some(98)),
        Program::new(
            "浮動小数点",
            "awk 'BEGIN { for (i = 1; i < 500; i++) x += sin(i) / i; print x, exp(1) }'",
        )
        .percent(|| translates_floats().then_some(98)),
        Program::new("sha256sum", "head -c 400000 /dev/zero | sha256sum").percent(|| Some(99)),
        Program::new(
            "ハッシュ",
            "seq 3000 | tee /tmp/seq | md5sum; sha1sum /tmp/seq; sha512sum /tmp/seq",
        ),
        Program::new("並べ替え", "seq 1000 | sort -r | md5sum").percent(|| Some(95)),
        Program::new("圧縮", "seq 5000 | gzip | gunzip | md5sum").percent(|| Some(95)),
        Program::new(
            "fork",
            "i=0; while [ $i -lt 30 ]; do (exit $i); s=$((s + $?)); i=$((i+1)); done; echo $s",
        ),
        Program::new(
            "シグナル",
            "sh -c 'kill -11 $$'; echo $?; trap 'echo got' USR1; kill -USR1 $$",
        ),
    ];

    fn boot(jit: Option<JitSettings>) -> Machine {
        let mut config = config(128);
        config.jit = jit;
        Machine::boot(config)
    }

    fn sh(machine: &Machine, script: &str) -> Output {
        machine.run(&["sh", "-c", script], b"")
    }

    /// ケースをゲストに置く。
    fn install(machine: &Machine, program: &[u8]) {
        let script = "cat >/tmp/case && chmod +x /tmp/case";
        let output = machine.run(&["sh", "-c", script], program);
        assert_eq!(output.text(), ("", "", &SUCCESS));
    }

    fn rounds(machine: &Machine, count: usize) -> Output {
        machine.run(&["/tmp/case", &count.to_string()], b"")
    }

    /// `run` の間に増えた分
    fn counted<T>(machine: &Machine, run: impl FnOnce() -> T) -> (T, JitStats) {
        let before = machine.handle.jit_stats();
        let result = run();
        let after = machine.handle.jit_stats();
        let stats = JitStats {
            translated: after.translated - before.translated,
            kwemu: after.kwemu - before.kwemu,
            refused: after.refused - before.refused,
            entered: after.entered - before.entered,
            linked: after.linked - before.linked,
        };
        (result, stats)
    }

    /// 命令の数を測るために足す周の数。同じ間に動くセッションサービスなどの命令 (測るたびに数千変わる) が、
    /// 1 周あたりに直して四捨五入すると消えるほど多くする
    const EXTRA_ROUNDS: usize = 20_000;

    /// ゲストに置いたプログラムの 1 周あたりの、命令の数を測る。
    fn per_round(machine: &Machine) -> JitStats {
        let run = |count| counted(machine, || assert_eq!(rounds(machine, count).end, SUCCESS)).1;
        let short = run(ROUNDS);
        let long = run(ROUNDS + EXTRA_ROUNDS);
        let extra = EXTRA_ROUNDS as u64;
        let each = |short: u64, long: u64| (long.saturating_sub(short) + extra / 2) / extra;
        JitStats {
            translated: each(short.translated, long.translated),
            kwemu: each(short.kwemu, long.kwemu),
            refused: long.refused,
            entered: each(short.entered, long.entered),
            linked: each(short.linked, long.linked),
        }
    }

    /// 1 周あたりの数が、求めた条件を満たすか。
    fn check_rounds(stats: JitStats, kwemu_per_round: u64) -> Result<(), String> {
        if stats.translated == 0 {
            return Err(format!("何も変換していない: {stats:?}"));
        }
        if stats.kwemu > kwemu_per_round {
            return Err(format!(
                "1 周に {kwemu_per_round} 命令を超えて kwemu で動いた: {stats:?}"
            ));
        }
        Ok(())
    }

    fn check_percent(stats: JitStats, translated_percent: u64) -> Result<(), String> {
        let total = stats.translated + stats.kwemu;
        if stats.translated == 0 || stats.translated * 100 < total * translated_percent {
            return Err(format!(
                "機械語で動いた命令が {translated_percent}% に届かない: {stats:?}"
            ));
        }
        Ok(())
    }

    /// 機械語に 1 度入って進む命令の数の、下限。ブロックは平均 6 命令ほどで、つながなければ届かない。
    /// 測った値は 100 以上
    const CHAINED_INSNS: u64 = 50;

    fn check_chained(stats: JitStats) -> Result<(), String> {
        if stats.linked == 0 || stats.translated < CHAINED_INSNS * stats.entered {
            return Err(format!("機械語のまま進んでいない: {stats:?}"));
        }
        Ok(())
    }

    /// 1 周あたりの命令の数を、kwemu だけの VM と比べる。違えば、JIT がカーネルに見せる命令の数
    /// (`icount` と `budget`) が間違っていて、時計や割り込みがずれる。
    fn check_count(kwemu: JitStats, jit: JitStats) -> Result<(), String> {
        let total = |stats: JitStats| stats.translated + stats.kwemu;
        if total(kwemu) != total(jit) {
            return Err(format!(
                "1 周の命令の数が違う: kwemu {kwemu:?}, JIT {jit:?}"
            ));
        }
        Ok(())
    }

    /// ゲストに置いてあるケースを両方で動かし、結果の違いを返す。
    fn check_results(kwemu: &Machine, jit: &Machine) -> Vec<String> {
        let [expected, actual] = [kwemu, jit].map(|machine| rounds(machine, ROUNDS));
        assert_eq!((expected.end, expected.stderr), (SUCCESS, vec![]));
        let mut problems = Vec::new();
        if (&actual.end, &actual.stderr[..]) != (&SUCCESS, &[]) {
            problems.push(format!("終わり方が違う: {:?}", actual.end));
        }
        let differences = compare(&expected.stdout, &actual.stdout);
        problems.extend(differences.iter().take(10).map(ToString::to_string));
        if differences.len() > 10 {
            problems.push(format!("ほかに {} か所", differences.len() - 10));
        }
        problems
    }

    /// 数えるには多くの周が要るため、最適化したビルドだけにする。命令の数は、どちらのビルドでも、
    /// `src/jit/differential.rs` が `kw_run` の 1 回ごとに確かめる
    const COUNTS: bool = !cfg!(debug_assertions);

    /// 置いてあるケースの 1 周の命令の数が、kwemu と同じで、機械語で動いているか。
    fn check_counts(kwemu: &Machine, jit: &Machine, case: &Case) -> Vec<String> {
        let (expected, actual) = thread::scope(|scope| {
            let expected = scope.spawn(|| per_round(kwemu));
            let actual = per_round(jit);
            (expected.join().unwrap(), actual)
        });
        report(&format!("{}: 1 周あたり {actual:?}", case.name));
        let mut problems = Vec::from_iter(check_count(expected, actual).err());
        if let Some(limit) = (case.kwemu_per_round)() {
            problems.extend(check_rounds(actual, limit).err());
        }
        problems
    }

    /// 1 つのケースを、全て kwemu で動かす VM と JIT の VM で動かし、問題を全て返す。
    fn check_case(kwemu: &Machine, jit: &Machine, case: &Case) -> Vec<String> {
        let program = case.build();
        for machine in [kwemu, jit] {
            install(machine, &program);
        }
        let mut problems = check_results(kwemu, jit);
        // 結果が違えば、終わらないこともあるため、数えない
        if problems.is_empty() && COUNTS {
            problems = check_counts(kwemu, jit, case);
        }
        named(case.name, problems)
    }

    fn named(name: &str, problems: Vec<String>) -> Vec<String> {
        problems
            .into_iter()
            .map(|problem| format!("{name}: {problem}"))
            .collect()
    }

    /// eprintln! と違い、成功しても表示される
    fn report(text: &str) {
        let mut stderr = io::stderr();
        writeln!(stderr, "{text}").unwrap();
    }

    /// 検証器は、変換器の作った物を拒否しない。差し替えた関数は、全て通っている。
    fn check_totals(machine: &Machine) {
        let stats = machine.handle.jit_stats();
        assert_eq!(stats.refused, 0);
        assert!(stats.translated + stats.kwemu > 0);
        let calls = machine.handle.jit_calls();
        let JitCalls {
            run,
            set_pgd,
            flush_all,
            flush_range,
        } = calls;
        assert!(
            [run, set_pgd, flush_all, flush_range]
                .iter()
                .all(|&count| count > 0),
            "{calls:?}"
        );
        report(&format!("{stats:?}, {calls:?}"));
    }

    #[test]
    fn instructions_match_kwemu() {
        // 命令の数を比べるため、JIT なしの VM ではなく、変換しない設定の VM を基準にする
        let [kwemu, jit, default] = [
            JitSettings::NEVER,
            JitSettings::FIRST_RUN,
            JitSettings::REPEATED,
        ]
        .map(|settings| boot(Some(settings)));
        assert!((JitSettings::REPEATED.translate_from as usize) < ROUNDS);
        let mut problems = Vec::new();
        for case in INSTRUCTIONS {
            problems.extend(check_case(&kwemu, &jit, case));
            install(&default, &case.build());
            let found = check_results(&kwemu, &default);
            problems.extend(named(&format!("{} (既定の設定)", case.name), found));
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
        assert_eq!(kwemu.handle.jit_stats().translated, 0);
        check_totals(&jit);
        check_totals(&default);
    }

    /// 違うプログラムが、同じ番地を交代で使う。前のプログラムのコードは残らない。
    #[test]
    fn replaced_programs_match_kwemu() {
        let machines = [None, Some(JitSettings::FIRST_RUN)].map(boot);
        let script = "for i in 1 2 3 4 5; do /tmp/a 5 | md5sum; /tmp/b 5 | md5sum; done";
        let [expected, actual] = machines.each_ref().map(|machine| {
            for (path, case) in [("a", "control"), ("b", "branch")] {
                let program = build(
                    &format!("replaced-{path}"),
                    &source(&format!("cases/{case}.S")),
                );
                let script = format!("cat >/tmp/{path} && chmod +x /tmp/{path}");
                let output = machine.run(&["sh", "-c", &script], &program);
                assert_eq!(output.text(), ("", "", &SUCCESS));
            }
            sh(machine, script)
        });
        let (sums, _, end) = expected.text();
        assert_eq!((sums.lines().count(), end), (10, &SUCCESS));
        assert_ne!(sums.lines().next(), sums.lines().nth(1));
        assert_eq!(actual.text(), expected.text());
        assert_eq!(machines[1].handle.jit_stats().refused, 0);
    }

    /// 複数のスレッドが、排他アクセスと LSE で同じメモリを数える。切り替わる所によらず、合計は決まる。
    #[test]
    fn threads_share_atomic_counters() {
        let program = build("threads", &source("threads.S"));
        let expected = {
            let machine = boot(None);
            install(&machine, &program);
            rounds(&machine, ROUNDS)
        };
        assert_eq!((&expected.end, &expected.stderr[..]), (&SUCCESS, &[][..]));
        for settings in [JitSettings::FIRST_RUN, JitSettings::REPEATED] {
            let machine = boot(Some(settings));
            install(&machine, &program);
            let (actual, stats) = counted(&machine, || rounds(&machine, ROUNDS));
            assert_eq!(actual.end, SUCCESS);
            assert_eq!(compare(&expected.stdout, &actual.stdout), []);
            assert_eq!(stats.refused, 0);
            report(&format!("スレッド: {stats:?}"));
            check_percent(stats, 99).unwrap();
        }
        // 最後の周の終わりの、data の始め。3 スレッド × 1,000 回 × 周の数
        let data = &expected.stdout[expected.stdout.len() - 8192..];
        let total = 3000 * ROUNDS as u64;
        let totals = [1, 0, 1, 2, 5, 3, 0, 7, 1, 9].map(|step| step * total);
        for (index, (bytes, total)) in data.chunks(8).zip(totals).enumerate() {
            assert_eq!(bytes, total.to_le_bytes(), "{index}");
        }
    }

    /// 終わらないプログラムも、ゲストの時計で止まり、他のプロセスは動き続ける。
    #[test]
    fn endless_loops_are_preempted() {
        let machine = boot(Some(JitSettings::FIRST_RUN));
        install(&machine, &build("endless", "\tb\t.\n"));
        let script = "/tmp/case 1 & timeout 1 /tmp/case 1; echo $?; kill $!; wait $!; echo $?";
        let (output, stats) = counted(&machine, || sh(&machine, script));
        assert_eq!(output.text().0, "143\n143\n");
        check_percent(stats, 90).unwrap();
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "時間のため、最適化したビルドだけで動かす")]
    fn programs_match_kwemu() {
        let (kwemu, jit) = (boot(None), boot(Some(JitSettings::FIRST_RUN)));
        let mut problems = Vec::new();
        for program in PROGRAMS {
            let (expected, (actual, stats)) = thread::scope(|scope| {
                let expected = scope.spawn(|| sh(&kwemu, program.script));
                let actual = counted(&jit, || sh(&jit, program.script));
                (expected.join().unwrap(), actual)
            });
            assert!(!expected.stdout.is_empty(), "{}", program.name);
            assert_eq!(expected.end, SUCCESS, "{}", program.name);
            if actual.text() != expected.text() {
                let (expected, actual) = (expected.text(), actual.text());
                problems.push(format!("{}: {expected:?} != {actual:?}", program.name));
            }
            report(&format!("{}: {stats:?}", program.name));
            if let Some(percent) = (program.translated_percent)() {
                let result = check_percent(stats, percent).and_then(|()| check_chained(stats));
                problems.extend(result.err().map(|e| format!("{}: {e}", program.name)));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
        assert_eq!(kwemu.handle.jit_stats(), JitStats::default());
        assert_eq!(kwemu.handle.jit_calls(), JitCalls::default());
        check_totals(&jit);
    }

    /// 比べる仕組み自体の確認。1 か所だけが違うプログラムを、JIT の結果の代わりに使う。
    #[test]
    fn broken_results_are_found() {
        let machine = boot(None);
        let run = |broken: u32| {
            let case = format!("\t.equ BROKEN, {broken}\n{}", source("broken.S"));
            install(&machine, &build(&format!("broken-{broken}"), &case));
            rounds(&machine, ROUNDS)
        };
        let expected = run(0);
        assert_eq!(expected.end, SUCCESS);
        assert_eq!(compare(&expected.stdout, &expected.stdout), []);
        for (broken, place) in [
            (1, "first の x5"),
            (2, "first の nzcv"),
            (3, "first の v31"),
            (4, "data + 4096"),
            (5, "first の fpsr"),
            // 何周か動いた後だけの間違い
            (8, "first の x5"),
        ] {
            let actual = run(broken);
            assert_eq!(actual.end, SUCCESS);
            let differences = compare(&expected.stdout, &actual.stdout);
            let places: Vec<_> = differences
                .iter()
                .map(|found| (found.round, &*found.place))
                .collect();
            if broken == 8 {
                assert_eq!(places, [(ROUNDS, place)]);
                continue;
            }
            let everywhere: Vec<_> = WRITTEN.map(|round| (round, place)).into();
            assert_eq!(places, everywhere);
        }
        let extra = run(6);
        assert!(!compare(&expected.stdout, &extra.stdout).is_empty());
        // 途中で止まると、出力はない
        let stopped = run(7);
        assert_eq!(stopped.end, End::Exited(ExitStatus::Signal(4)));
        assert!(!compare(&expected.stdout, &stopped.stdout).is_empty());
    }

    /// 何も変換しなければ、結果が同じでも、変換を求めるケースだけが失敗する。
    #[test]
    fn code_that_was_not_translated_is_found() {
        let [kwemu, jit] = [(); 2].map(|()| boot(Some(JitSettings::NEVER)));
        let mut case = Case {
            source: |_| source("cases/integer.S"),
            ..Case::new("untranslated")
        };
        assert_eq!(check_case(&kwemu, &jit, &case), Vec::<String>::new());
        assert_eq!(check_counts(&kwemu, &jit, &case), Vec::<String>::new());
        case.kwemu_per_round = || Some(u64::MAX);
        let problems = check_counts(&kwemu, &jit, &case);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("何も変換していない"), "{problems:?}");

        let (_, stats) = counted(&jit, || sh(&jit, "true"));
        assert!(check_percent(stats, 0).is_err());
    }

    #[test]
    fn requirements_are_checked() {
        let stats = |translated, kwemu| JitStats {
            translated,
            kwemu,
            ..JitStats::default()
        };
        assert!(check_rounds(stats(100, 0), 0).is_ok());
        assert!(check_rounds(stats(100, 3), 3).is_ok());
        assert!(check_rounds(stats(100, 4), 3).is_err());
        assert!(check_rounds(stats(0, 0), 3).is_err());
        // 測る間に動いた他の物を除いた、1 周の命令の数が、1 つでも違えば見つかる
        assert!(check_count(stats(0, 100), stats(90, 10)).is_ok());
        assert!(check_count(stats(0, 100), stats(91, 10)).is_err());
        assert!(check_count(stats(0, 100), stats(90, 9)).is_err());
        assert!(check_percent(stats(90, 10), 90).is_ok());
        assert!(check_percent(stats(89, 11), 90).is_err());
        assert!(check_percent(stats(0, 0), 0).is_err());
        let chained = |translated, linked| JitStats {
            translated,
            entered: 10,
            linked,
            ..JitStats::default()
        };
        assert!(check_chained(chained(500, 1)).is_ok());
        assert!(check_chained(chained(499, 1)).is_err());
        assert!(check_chained(chained(500, 0)).is_err());
    }
}
