//! JIT の差分テスト。同じ物を kwemu だけの VM と JIT を使う VM で動かし、結果を比べる。
//!
//! - 命令単位: `jit/cases/` のアセンブリ。書き方は `jit/prelude.S` にある。足したら [`INSTRUCTIONS`] に加える
//! - プログラム単位: [`PROGRAMS`]。initramfs のシェルで動かす
//!
//! 結果が同じでも、全て kwemu で動いていれば、変換器を何も確かめていない。変換できるようになった物には
//! [`Case::kwemu_per_round`] か [`Program::translated_percent`] を付け、機械語で動いたことも確かめる。
//!
//! どれも、初回の実行から変換する設定で動かす。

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
mod linked {
    use std::io::{self, Write};

    use sandbox_worker::session::ExitStatus;
    use sandbox_worker::{JitCalls, JitSettings, JitStats};

    use super::common::{End, Machine, Output, SUCCESS, config};
    use super::guest::{WRITTEN_ROUNDS, build, compare};

    /// `jit/cases/` の 1 つ
    struct Case {
        name: &'static str,
        /// 1 周のうち、kwemu で動いてよい命令の数。None なら、機械語で動いたことを確かめない
        kwemu_per_round: Option<u64>,
    }

    const INSTRUCTIONS: &[Case] = &[
        Case::new("integer"),
        Case::new("memory"),
        Case::new("branch"),
        Case::new("system"),
        Case::new("atomic"),
        Case::new("float"),
        Case::new("vector"),
    ];

    impl Case {
        const fn new(name: &'static str) -> Self {
            Self {
                name,
                kwemu_per_round: None,
            }
        }
    }

    struct Program {
        name: &'static str,
        script: &'static str,
        /// 実行した命令のうち、機械語で動くべき割合 (%)。None なら確かめない
        translated_percent: Option<u64>,
    }

    impl Program {
        const fn new(name: &'static str, script: &'static str) -> Self {
            Self {
                name,
                script,
                translated_percent: None,
            }
        }
    }

    /// どれも、時刻や pid で変わる物を出力しない。
    const PROGRAMS: &[Program] = &[
        Program::new(
            "シェルのループ",
            "i=0; s=1; while [ $i -lt 5000 ]; do s=$((s * 31 % 65521)); i=$((i+1)); done; echo $s",
        ),
        Program::new(
            "浮動小数点",
            "awk 'BEGIN { for (i = 1; i < 500; i++) x += sin(i) / i; print x, exp(1) }'",
        ),
        Program::new("sha256sum", "head -c 1000000 /dev/zero | sha256sum"),
        Program::new(
            "ハッシュ",
            "seq 3000 | tee /tmp/seq | md5sum; sha1sum /tmp/seq; sha512sum /tmp/seq",
        ),
        Program::new("並べ替え", "seq 1000 | sort -r | md5sum"),
        Program::new("圧縮", "seq 5000 | gzip | gunzip | md5sum"),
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

    /// `case` をゲストに置き、`rounds` 周動かす。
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
        };
        (result, stats)
    }

    /// 結果を書き出さずに動かす周の数。1 周あたりの命令の数を求めるため、セッションサービスなどが使う分を
    /// 無視できるほど多くする
    const EXTRA_ROUNDS: usize = 2000;

    /// ゲストに置いたプログラムの 1 周あたりの、命令の数を測る。
    fn per_round(machine: &Machine) -> JitStats {
        let run = |count| counted(machine, || assert_eq!(rounds(machine, count).end, SUCCESS)).1;
        let short = run(WRITTEN_ROUNDS);
        let long = run(WRITTEN_ROUNDS + EXTRA_ROUNDS);
        let each = |short: u64, long: u64| long.saturating_sub(short) / EXTRA_ROUNDS as u64;
        JitStats {
            translated: each(short.translated, long.translated),
            kwemu: each(short.kwemu, long.kwemu),
            refused: long.refused,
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

    /// 1 つのケースを 2 つの VM で動かし、問題を全て返す。
    fn check_case(kwemu: &Machine, jit: &Machine, case: &Case, program: &[u8]) -> Vec<String> {
        let [expected, actual] = [kwemu, jit].map(|machine| {
            install(machine, program);
            rounds(machine, WRITTEN_ROUNDS)
        });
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
        if let Some(limit) = case.kwemu_per_round {
            problems.extend(check_rounds(per_round(jit), limit).err());
        }
        problems
            .into_iter()
            .map(|problem| format!("{}: {problem}", case.name))
            .collect()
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
        // eprintln! と違い、成功しても表示される
        let mut stderr = io::stderr();
        writeln!(stderr, "{stats:?}, {calls:?}").unwrap();
    }

    #[test]
    fn instructions_match_kwemu() {
        let (kwemu, jit) = (boot(None), boot(Some(JitSettings::FIRST_RUN)));
        let mut problems = Vec::new();
        for case in INSTRUCTIONS {
            let program = build(case.name, &format!("cases/{}.S", case.name), "");
            problems.extend(check_case(&kwemu, &jit, case, &program));
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
        assert_eq!(kwemu.handle.jit_stats(), JitStats::default());
        assert_eq!(kwemu.handle.jit_calls(), JitCalls::default());
        check_totals(&jit);
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "時間のため、最適化したビルドだけで動かす")]
    fn programs_match_kwemu() {
        let (kwemu, jit) = (boot(None), boot(Some(JitSettings::FIRST_RUN)));
        let mut problems = Vec::new();
        for program in PROGRAMS {
            let expected = sh(&kwemu, program.script);
            assert!(!expected.stdout.is_empty(), "{}", program.name);
            assert_eq!(expected.end, SUCCESS, "{}", program.name);
            let (actual, stats) = counted(&jit, || sh(&jit, program.script));
            if actual.text() != expected.text() {
                let (expected, actual) = (expected.text(), actual.text());
                problems.push(format!("{}: {expected:?} != {actual:?}", program.name));
            }
            if let Some(percent) = program.translated_percent {
                let result = check_percent(stats, percent);
                problems.extend(result.err().map(|e| format!("{}: {e}", program.name)));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
        check_totals(&jit);
    }

    /// 比べる仕組み自体の確認。1 か所だけが違うプログラムを、JIT の結果の代わりに使う。
    #[test]
    fn broken_results_are_found() {
        let machine = boot(None);
        let run = |broken: u32| {
            let definitions = format!(".equ BROKEN, {broken}");
            let program = build(&format!("broken-{broken}"), "broken.S", &definitions);
            install(&machine, &program);
            rounds(&machine, WRITTEN_ROUNDS)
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
        ] {
            let actual = run(broken);
            assert_eq!(actual.end, SUCCESS);
            let differences = compare(&expected.stdout, &actual.stdout);
            let places: Vec<_> = differences
                .iter()
                .map(|found| (found.round, &*found.place))
                .collect();
            let everywhere: Vec<_> = (1..=WRITTEN_ROUNDS).map(|round| (round, place)).collect();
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
        let (kwemu, jit) = (boot(None), boot(Some(JitSettings::NEVER)));
        let program = build("untranslated", "cases/integer.S", "");
        let mut case = Case::new("integer");
        let check = |case: &Case| check_case(&kwemu, &jit, case, &program);
        assert_eq!(check(&case), Vec::<String>::new());
        case.kwemu_per_round = Some(u64::MAX);
        let problems = check(&case);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("何も変換していない"), "{problems:?}");

        // 1 周の命令の数を、他のプロセスの分に埋もれずに測れている
        let stats = per_round(&jit);
        assert!((150..1000).contains(&stats.kwemu), "{stats:?}");
        let (_, stats) = counted(&jit, || sh(&jit, "true"));
        assert!(check_percent(stats, 0).is_err());
    }

    #[test]
    fn requirements_are_checked() {
        let stats = |translated, kwemu| JitStats {
            translated,
            kwemu,
            refused: 0,
        };
        assert!(check_rounds(stats(100, 0), 0).is_ok());
        assert!(check_rounds(stats(100, 3), 3).is_ok());
        assert!(check_rounds(stats(100, 4), 3).is_err());
        assert!(check_rounds(stats(0, 0), 3).is_err());
        assert!(check_percent(stats(90, 10), 90).is_ok());
        assert!(check_percent(stats(89, 11), 90).is_err());
        assert!(check_percent(stats(0, 0), 0).is_err());
    }
}
