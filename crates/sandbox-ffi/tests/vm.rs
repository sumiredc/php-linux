//! 本物のワーカーで VM を動かす。`ci/ffi.sh` で動かす。

mod common;

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use std::{fs, thread};

use common::{
    Install, Outcome, Session, alpine, children, command, only_child, run_c_program, within,
};
use serde_json::{Value, json};

fn open_with(config: &Value) -> Session {
    // 置いたディレクトリは、開くときだけ要る
    let install = Install::real();
    let session = install.load().open(config);
    session.unwrap_or_else(|e| panic!("{e:?}"))
}

fn open() -> Session {
    open_with(&json!({}))
}

fn kill(pid: i32) {
    // SAFETY: まだ回収していないワーカーを指す
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
}

fn binary(len: u32) -> Vec<u8> {
    (0..len)
        .map(|i| (i.wrapping_mul(0x9e37_79b1) >> 24) as u8)
        .collect()
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn c_program_runs_commands_and_leaves_nothing() {
    eprintln!("{}", run_c_program(&Install::real().0, "vm"));
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn large_binary_data_survives() {
    let session = open();
    let data = binary(3_000_000);
    let outcome = session.exec(&command(&["cat"]), &data);
    outcome.assert_success();
    assert!(outcome.stdout == data, "{} バイト", outcome.stdout.len());

    // 出力が終わるまで stdin を読まない
    let script = "yes | head -c 1000000; yes e | head -c 1000000 >&2; wc -c";
    let outcome = session.sh(script, &data);
    outcome.assert_success();
    assert!(outcome.stdout == [&b"y\n".repeat(500_000)[..], b"3000000\n"].concat());
    assert!(outcome.stderr == b"e\n".repeat(500_000));

    // 読まれなかった stdin は、次のコマンドに混ざらない
    let outcome = session.exec(&command(&["head", "-c", "5"]), &data);
    outcome.assert_success();
    assert_eq!(outcome.stdout, &data[..5]);
    let outcome = session.exec(&command(&["cat"]), b"next");
    outcome.assert_success();
    assert_eq!(outcome.stdout, b"next");
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn options_reach_the_guest() {
    let session = open_with(&json!({"memory_limit_mb": 64}));
    let script = r#"echo "$A|$PWD"; awk '/MemTotal/ { print ($2 < 65536) }' /proc/meminfo"#;
    let outcome = session.exec(
        &json!({"command": ["sh", "-c", script], "env": {"A": "b c"}, "cwd": "/tmp", "user": "0"}),
        b"",
    );
    outcome.assert_success();
    assert_eq!(outcome.stdout, b"b c|/tmp\n1\n");

    // 長さの上限の計算が、ワーカーと一致する
    let rest = 10 + (3 + "echo".len()) + 3 + (3 + "/work".len()) + (3 + "user".len()) + 3;
    let echo = |len| session.exec(&command(&["echo", &"x".repeat(len)]), b"");
    let outcome = echo(65535 - rest);
    outcome.assert_success();
    assert_eq!(outcome.stdout.len(), 65535 - rest + 1);
    let outcome = echo(65536 - rest);
    assert_eq!(outcome.status(), "invalid_request");
    assert_eq!(outcome.meta["session_alive"], true);
}

/// 代表的な操作だけを動かす。詳しい比較は、ワーカーのテストにある。
#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn a_vm_with_the_jit_gives_the_same_results() {
    let data = binary(1_000_000);
    let script = "cat >f; sha256sum f; seq 3000 | awk '{ s += $1 / 7 } END { print s }'; exit 3";
    let [expected, actual] = [false, true].map(|jit| {
        let session = open_with(&json!({"jit": jit}));
        let outcome = session.sh(script, &data);
        round_trip(&session, "/work/g", &data);
        (outcome.stdout, outcome.meta["exit_code"].clone())
    });
    assert_eq!(expected.1, 3);
    assert_eq!(actual, expected);
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn a_worker_killed_during_a_command_is_an_engine_error() {
    let session = open();
    let worker = only_child();
    let outcome = thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(500));
            kill(worker);
        });
        session.sh("echo before; sleep 1000", b"")
    });
    outcome.assert_dead("engine_error", "シグナル 9");
    assert_eq!(outcome.stdout, b"before\n");
    assert_eq!(children(), Vec::<i32>::new());
    let outcome = session.sh("true", b"");
    outcome.assert_dead("session_closed", "シグナル 9");
    assert_eq!(outcome.meta["error"]["code"], "worker_died");
}

/// 本物のワーカーに、許可していないシステムコールを呼ばせる。
#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn a_worker_that_breaks_out_is_killed_by_seccomp() {
    for name in ["php-linux-worke", "control", "deadline"] {
        let session = open();
        let worker = only_child();
        let tasks = fs::read_dir(format!("/proc/{worker}/task")).unwrap();
        let tasks: Vec<_> = tasks.map(|task| task.unwrap().path()).collect();
        assert_eq!(tasks.len(), 3);
        let is_target =
            |task: &PathBuf| fs::read_to_string(task.join("comm")).unwrap().trim_end() == name;
        let thread = tasks.into_iter().find(is_target).unwrap();
        let outcome = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(500));
                let output = inject_syscall(&thread, libc::SYS_socket);
                if !output.status.success() {
                    // 終わらない exec を待たずに失敗させる
                    kill(worker);
                    panic!("{output:?}");
                }
            });
            session.sh("echo before; sleep 1000", b"")
        });
        outcome.assert_dead("engine_error", "シグナル 31");
        assert_eq!(outcome.stdout, b"before\n");
        assert_eq!(children(), Vec::<i32>::new());
    }
}

/// 特権で、スレッドが次に呼ぶシステムコールをすり替える (`ci/inject-syscall.pl`)。
fn inject_syscall(task: &Path, number: libc::c_long) -> Output {
    let mut command = match std::env::var_os("SANDBOX_PRIVILEGED_PERL") {
        Some(perl) => Command::new(perl),
        None => {
            let mut sudo = Command::new("sudo");
            sudo.args(["-n", "perl"]);
            sudo
        }
    };
    command
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ci/inject-syscall.pl"))
        .arg(task.file_name().unwrap())
        .arg(number.to_string())
        .output()
        .unwrap()
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn a_vm_that_ended_while_idle_is_closed() {
    let session = open();
    let pid = only_child();
    kill(pid);
    wait_for_zombie(pid);
    session
        .sh("true", b"")
        .assert_dead("session_closed", "シグナル 9");
    assert_eq!(children(), Vec::<i32>::new());

    let session = open();
    let script = "(sleep 0.3; echo c >/proc/sysrq-trigger) &";
    session.root_sh(script).assert_success();
    wait_for_zombie(only_child());
    session
        .sh("true", b"")
        .assert_dead("session_closed", "カーネルパニック");
    assert_eq!(children(), Vec::<i32>::new());
}

/// 待機中のワーカーは自分で終わり、呼び出しの間は `idle_timeout_ms` を数えない。
#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn an_unused_vm_ends_by_itself() {
    let session = open_with(&json!({"idle_timeout_ms": 700}));
    session.sh("sleep 1.5", b"").assert_success();
    within(700, || {
        // ゲストが動いていても、呼び出しがなければ使われていないとみなす
        session
            .sh("while :; do :; done >/dev/null 2>&1 &", b"")
            .assert_success();
        wait_for_zombie(only_child());
    });
    let outcome = session.sh("true", b"");
    outcome.assert_dead("session_closed", "idle_timeout_ms");
    assert_eq!(outcome.meta["error"]["code"], "idle_timeout");
    assert_eq!(children(), Vec::<i32>::new());
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn a_session_ends_at_its_deadline() {
    // 混んでいても、起動してコマンドを始めるまでは間に合う長さ
    const MS: u64 = 5000;
    let config = json!({"session_timeout_ms": MS});
    let during_a_call = || {
        within(MS, || {
            let session = open_with(&config);
            let outcome = session.sh("echo before; sleep 1000", b"");
            outcome.assert_dead("timeout", "session_timeout_ms の 5000 ミリ秒");
            assert_eq!(outcome.meta["error"]["code"], "session_timeout");
            assert_eq!(outcome.stdout, b"before\n");
            assert_eq!(children(), Vec::<i32>::new());
        });
    };
    let between_calls = || {
        let session = within(MS, || {
            let session = open_with(&config);
            wait_for_zombie(only_child());
            session
        });
        let outcome = session.sh("true", b"");
        outcome.assert_dead("session_closed", "session_timeout_ms");
        assert_eq!(outcome.meta["error"]["code"], "session_timeout");
        assert_eq!(children(), Vec::<i32>::new());
    };
    thread::scope(|scope| {
        scope.spawn(during_a_call);
        scope.spawn(between_calls);
    });
}

/// 終わって、まだ回収されていない状態になるまで待つ。
/// ワーカーの終了を待つ。回収はしない。最初のスレッドが先に終わることがあるため、残りがないことも確かめる。
fn wait_for_zombie(pid: i32) {
    let threads = || fs::read_dir(format!("/proc/{pid}/task")).unwrap().count();
    let stat = || fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    while threads() > 1 || !stat().contains(") Z ") {
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn the_end_of_the_vm_during_a_command_is_an_engine_error() {
    let session = open();
    // 止まった理由を待つため、2、3 秒かかることがある。timeout_ms がそれより短ければ、timeout になる
    let outcome = session.root_sh("echo before; sleep 0.1; poweroff -f; sleep 1000");
    outcome.assert_dead("engine_error", "ゲストが電源を切った");
    assert_eq!(outcome.stdout, b"before\n");
    assert_eq!(children(), Vec::<i32>::new());
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn output_is_limited() {
    let limit = 8 << 20;
    let session = open();
    let half = limit / 2;
    let script = format!("head -c {half} /dev/zero; head -c {half} /dev/zero >&2");
    let outcome = session.sh(&script, b"");
    outcome.assert_success();
    assert_eq!((outcome.stdout.len(), outcome.stderr.len()), (half, half));

    // ゲストの出力は遅いため、小さい上限で確かめる
    let request = json!({"command": ["yes"], "output_limit_bytes": 1 << 20});
    let outcome = session.exec(&request, b"");
    outcome.assert_dead("output_limit", "1048576 バイト");
    assert!(outcome.stdout == b"y\n".repeat(1 << 19));
    assert_eq!(children(), Vec::<i32>::new());
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn sessions_in_threads_are_separate() {
    let install = Install::real();
    let library = install.load();
    thread::scope(|scope| {
        for i in 0..4 {
            scope.spawn(move || {
                for _ in 0..3 {
                    let session = library.open(&json!({"image": "alpine"})).ok().unwrap();
                    let script = format!("test ! -e f && echo {i} >f && sleep 0.1");
                    session.sh(&script, b"").assert_success();
                    let outcome = session.sh("cat /work/f", b"");
                    assert_eq!(outcome.stdout, format!("{i}\n").as_bytes());
                    drop(session);
                    assert_eq!(children(), Vec::<i32>::new());
                }
            });
        }
    });
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn the_registered_image_runs_as_an_ordinary_user_in_work() {
    let before = fs::read(alpine()).unwrap();
    let modified = fs::metadata(alpine()).unwrap().mtime();
    let session = open_with(&json!({"image": "alpine"}));
    let script = "id -u; id -g; pwd; stat -c '%U %a' .; echo mine >f; cat /work/f; . /etc/os-release; echo $ID";
    let outcome = session.sh(script, b"");
    outcome.assert_success();
    assert_eq!(
        str::from_utf8(&outcome.stdout).unwrap(),
        "1000\n1000\n/work\nuser 755\nmine\nalpine\n"
    );
    session
        .root_sh("echo changed >/etc/os-release; sync")
        .assert_success();

    // 同時に開いた、同じイメージの別のセッションには、どちらの変更も見えない
    let other = open_with(&json!({"image": "alpine"}));
    let outcome = other.sh("ls -A /work; grep -c changed /etc/os-release", b"");
    assert_eq!(outcome.stdout, b"0\n");
    session.sh("test -e f", b"").assert_success();
    drop((session, other));
    assert_eq!(children(), Vec::<i32>::new());
    assert!(
        fs::read(alpine()).unwrap() == before,
        "イメージが書き換わった"
    );
    assert_eq!(fs::metadata(alpine()).unwrap().mtime(), modified);
}

/// どれも root の基本シェルでは動かず、ワーカーも残らない。
#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn unusable_images_are_engine_errors() {
    let good = fs::read(alpine()).unwrap();
    // passwd と superblock は圧縮されていない
    let replaced = |from: &str, to: &str| {
        let mut image = good.clone();
        let mut places =
            (0..good.len() - from.len()).filter(|&i| good[i..].starts_with(from.as_bytes()));
        let at = places.next().unwrap();
        assert_eq!(places.next(), None, "{from} が複数ある");
        image[at..at + to.len()].copy_from_slice(to.as_bytes());
        image
    };
    let mut damaged = good.clone();
    damaged[4096..].fill(0xff);
    let install = Install::real();
    let images = [
        ("label", replaced("kwroot", "kwroo!"), "kwroo!"),
        ("not-erofs", vec![0; good.len()], "erofs ではない"),
        ("short", good[..good.len() - 1].to_vec(), "途中で切れている"),
        ("empty", vec![], "erofs ではない"),
        ("damaged", damaged, "基本シェルで起動した"),
        (
            "no-user",
            replaced("user:x:1000:1000", "usex:x:1000:1000"),
            "no \"user\"",
        ),
        (
            "other-uid",
            replaced("user:x:1000:1000", "user:x:1001:1000"),
            "no \"user\"",
        ),
        // 使われるのは最初の行
        (
            "two-users",
            replaced("mail:x:8:12:", "user:x:8:12:"),
            "no \"user\"",
        ),
        // 起動の途中で cgroup を外す
        (
            "no-cgroup",
            replaced(
                "::sysinit:/usr/lib/kw/welcome\n::sysinit:/usr/lib/kw/net\n",
                "::sysinit:/bin/umount /sys/fs/cgroup\n###################\n",
            ),
            "no pids controller in /sys/fs/cgroup",
        ),
    ];
    let names: Value = images
        .iter()
        .map(|(name, content, _)| {
            fs::write(install.path(name), content).unwrap();
            ((*name).to_owned(), Value::from(*name))
        })
        .collect::<serde_json::Map<_, _>>()
        .into();
    install.write_images(&json!({"default": "label", "images": names}));
    let library = install.load();
    thread::scope(|scope| {
        for (name, _, expected) in &images {
            scope.spawn(move || {
                let (status, message) = library.open_error_with(&json!({"image": name}));
                assert_eq!(status, "engine_error", "{name}: {message}");
                assert!(message.contains(expected), "{name}: {message}");
            });
        }
    });
}

/// 期限を過ぎたら VM ごと破棄し、すぐに次の VM を使える。
#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn endless_commands_end_at_the_deadline() {
    const MS: u64 = 1000;
    let install = Install::real();
    let library = install.load();
    let input = vec![0; 4 << 20];
    let cases = [
        ("echo before; while :; do :; done", &b""[..]),
        ("echo before; exec sleep 1000", b""),
        (
            "trap '' TERM INT HUP; echo before; while :; do sleep 1; done",
            b"",
        ),
        // stdin を読まない
        ("echo before; exec sleep 1000", &input),
        // 出力が届き続ける
        ("echo before; while :; do echo x >&2; sleep 0.01; done", b""),
        // 直接の子ではないプロセス
        ("echo before; (sleep 1000 & wait) & wait", b""),
    ];
    // 遅いランナーでも起動の時間を取り合わないように、2 つずつ動かす
    for pair in cases.chunks(2) {
        thread::scope(|scope| {
            for (script, stdin) in pair {
                scope.spawn(move || {
                    let session = library.open(&json!({})).ok().unwrap();
                    let request = json!({"command": ["sh", "-c", script], "timeout_ms": MS});
                    let outcome = within(MS, || session.exec(&request, stdin));
                    outcome.assert_dead("timeout", "timeout_ms の 1000 ミリ秒");
                    assert_eq!(outcome.stdout, b"before\n", "{script}");
                    assert_eq!(children(), Vec::<i32>::new());
                    let next = library.open(&json!({})).ok().unwrap();
                    next.sh("true", b"").assert_success();
                    let outcome = session.sh("true", b"");
                    outcome.assert_dead("session_closed", "timeout_ms の");
                });
            }
        });
    }
}

/// 実行している間の、ワーカーの最大 RSS (MiB) も返す。
fn exec_measured(session: &Session, request: &Value) -> (Outcome, u64) {
    let status = format!("/proc/{}/status", only_child());
    let done = AtomicBool::new(false);
    let (ready, started) = mpsc::channel();
    thread::scope(|scope| {
        let (status, done) = (&status, &done);
        // 測る側が落ちたら、待つ側も止まらずに失敗するように、ready は渡してしまう
        let peak = scope.spawn(move || {
            let mut peak = 0;
            while !done.load(Ordering::Relaxed) {
                // 終わった後は、読めないか、行がない
                let status = fs::read_to_string(status).unwrap_or_default();
                let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:"));
                let kib = line.map(|l| l.trim_end_matches("kB").trim().parse::<u64>().unwrap());
                peak = peak.max(kib.unwrap_or(0) / 1024);
                let _ = ready.send(());
                thread::sleep(Duration::from_millis(1));
            }
            peak
        });
        // CPU が混んでいても、測り始める前に終わらないようにする
        started.recv().unwrap();
        let outcome = session.exec(request, b"");
        done.store(true, Ordering::Relaxed);
        (outcome, peak.join().unwrap())
    })
}

/// ワーカーの RSS の上限 (PRD §5.3)
#[track_caller]
fn assert_rss(peak: u64, memory_mb: u64, jit: bool) {
    let jit = if jit { 96 } else { 0 };
    assert!(
        peak > 0 && peak <= memory_mb + 64 + jit,
        "RAM {memory_mb} MiB に対して {peak} MiB"
    );
}

/// 終わったまま回収されないプロセスを増やす。スタックを持たないため、ホストからは見えない。
const ZOMBIES: &str =
    "z() { for i in 1 2 3 4 5 6 7 8 9; do : & done; exec sleep 1000; }; while :; do z & done";

const TOO_MANY: &str = "プロセスとスレッドの数が、上限を超えた";

/// 増え方が違っても、どれも VM ごと破棄し、すぐに次の VM を使える。
#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn fork_bombs_end_the_vm() {
    let install = Install::real();
    let library = install.load();
    // RAM の多くに 1 度触れておく
    let touch = "mkdir /m; mount -t tmpfs -o size=1g t /m; dd if=/dev/zero of=/m/f bs=1M count=30; rm /m/f;";
    for (memory_mb, user, jit, script) in [
        // 増える側が fork に失敗し続けても、一番外のシェルが先に終わることはない
        (
            64,
            "user",
            false,
            "b() { b | b & }; b; sleep 1000".to_owned(),
        ),
        (
            128,
            "user",
            true,
            "b() { b | b & }; b; sleep 1000".to_owned(),
        ),
        // 終わったまま回収されないプロセスだけが増える
        (64, "user", false, ZOMBIES.to_owned()),
        // root で、プロセス数の上限を外してから
        (
            64,
            "root",
            true,
            format!("{touch} echo $$ >/sys/fs/cgroup/cgroup.procs; while :; do sleep 1000 & done"),
        ),
    ] {
        let session = library.open(&json!({"memory_limit_mb": memory_mb, "jit": jit}));
        let session = session.ok().unwrap();
        let request = json!({"command": ["sh", "-c", script], "user": user});
        let start = Instant::now();
        let (outcome, peak) = exec_measured(&session, &request);
        eprintln!("{memory_mb} MiB: {:?}、RSS {peak} MiB", start.elapsed());
        outcome.assert_dead("engine_error", TOO_MANY);
        assert_rss(peak, memory_mb, jit);
        assert_eq!(children(), Vec::<i32>::new());
        let next = library.open(&json!({})).ok().unwrap();
        next.sh("true", b"").assert_success();
    }

    // コマンドが終わった後に増え続けた場合は、次の呼び出しで分かる
    let session = library.open(&json!({})).ok().unwrap();
    session
        .sh("(sleep 0.3; b() { b | b & }; b) >/dev/null 2>&1 &", b"")
        .assert_success();
    wait_for_zombie(only_child());
    session
        .sh("true", b"")
        .assert_dead("session_closed", TOO_MANY);
    assert_eq!(children(), Vec::<i32>::new());
}

/// init が作り直すプロセスからも、上限の外には出られない。
#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn respawned_processes_are_limited_too() {
    let install = Install::real();
    let library = install.load();
    let open = || library.open(&json!({"memory_limit_mb": 64})).ok().unwrap();

    // コンソールのログインシェルは user で動き、user が書ける ~/.profile を読む
    let session = open();
    let script = format!(
        r#"echo 'echo >/tmp/started; {ZOMBIES}' >~/.profile
        while [ ! -e /tmp/started ]; do
            kill -9 $(ps -o pid,args | awk '$2 == "-sh" {{ print $1 }}')
            sleep 3
        done
        exec sleep 1000"#
    );
    let request = json!({"command": ["sh", "-c", script], "timeout_ms": 30_000});
    session
        .exec(&request, b"")
        .assert_dead("engine_error", TOO_MANY);

    // セッションサービス。このコマンドを受け持つ $PPID も、サービスが終わると init の子になる
    let session = open();
    let restart = r#"service() {
            ps -o pid,ppid,args | awk -v me=$PPID '$2 == 1 && $1 != me && /tty serve/ { print $1 }'
        }
        old=$(service)
        kill -9 "$old" || exit
        while new=$(service); [ -z "$new" ] || [ "$new" = "$old" ]; do sleep 0.1; done
        sleep 1"#;
    let request = json!({"command": ["sh", "-c", restart], "user": "root", "timeout_ms": 30_000});
    session.exec(&request, b"").assert_success();
    let request = json!({"command": ["sh", "-c", ZOMBIES], "timeout_ms": 30_000});
    session
        .exec(&request, b"")
        .assert_dead("engine_error", TOO_MANY);
    assert_eq!(children(), Vec::<i32>::new());
}

/// 64 MiB の VM で `script` を動かす。
fn exhaust(script: &str, jit: bool) -> (Session, Outcome) {
    let session = open_with(&json!({"memory_limit_mb": 64, "jit": jit}));
    let request = json!({"command": ["sh", "-c", script]});
    let start = Instant::now();
    let (outcome, peak) = exec_measured(&session, &request);
    eprintln!("{:?}、RSS {peak} MiB: {}", start.elapsed(), outcome.meta);
    assert_rss(peak, 64, jit);
    (session, outcome)
}

/// 大きなプロセスだけが止められ、期限を待たずに終わる。VM は使い続けられる。
#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn a_process_that_uses_all_memory_is_killed() {
    let (session, outcome) = exhaust("exec tail /dev/zero", true);
    assert_eq!(outcome.status(), "signaled", "{}", outcome.meta);
    assert_eq!(outcome.meta["signal"], 9);
    assert_eq!(outcome.meta["session_alive"], true);
    round_trip(&session, "/work/f", b"after");
}

/// ファイルで埋めると、止めても空かない。これも期限を待たない。
#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn memory_filled_with_files_ends_the_vm() {
    let fill =
        "for d in /tmp /work /dev/shm; do dd if=/dev/zero of=$d/f bs=64k; done; tail /dev/zero";
    let (_session, outcome) = exhaust(fill, false);
    outcome.assert_dead("engine_error", "");
    assert_eq!(children(), Vec::<i32>::new());
}

/// 上限に届かなければ、多くのプロセスを同時に使える。
#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn parallel_work_below_the_limit_is_not_disturbed() {
    let session = open();
    let script = r#"
        c="echo ok"; i=0
        while [ $i -lt 200 ]; do c="$c | cat"; i=$((i + 1)); done
        eval "$c"
        seq 300 | xargs -P 100 -n 1 sh -c 'sleep 0.1; echo x' | wc -l
        cat /sys/fs/cgroup/commands/pids.max"#;
    let outcome = session.sh(script, b"");
    outcome.assert_success();
    assert_eq!(str::from_utf8(&outcome.stdout), Ok("ok\n300\n256\n"));

    // 残っているプロセスが多くても、ファイル操作は動く
    let script = "i=0; while [ $i -lt 240 ]; do sleep 1000 >/dev/null 2>&1 & i=$((i + 1)); done";
    session.sh(script, b"").assert_success();
    round_trip(&session, "/work/f", b"x");
    // 上限を超えれば、ファイル操作でも VM を破棄する
    let lower = "echo 2 >/sys/fs/cgroup/commands/pids.max";
    session.root_sh(lower).assert_success();
    let outcome = session.write_file(b"/work/f", b"y");
    outcome.assert_dead("engine_error", TOO_MANY);
    assert_eq!(children(), Vec::<i32>::new());
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn the_deadline_is_for_each_command() {
    let session = open();
    let request = json!({"command": ["sleep", "1"], "timeout_ms": 2500});
    for _ in 0..3 {
        session.exec(&request, b"").assert_success();
    }
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn opening_has_a_deadline() {
    let install = Install::real();
    let library = install.load();
    for _ in 0..3 {
        let config = json!({"boot_timeout_ms": 10});
        let (status, message) = within(10, || library.open_error_with(&config));
        assert_eq!(status, "timeout", "{message}");
    }
}

/// ゲストの root が、手順で使う `cat` を、終わらない物に置き換える。
#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn file_operations_have_a_deadline() {
    let install = Install::real();
    let library = install.load();
    let replace = r#"cp "$(command -v busybox)" /tmp/busybox
        printf '#!/tmp/busybox sh\necho partial\nexec /tmp/busybox sleep 1000\n' >/tmp/cat
        chmod 755 /tmp/cat; echo x >/work/f; chown user /work/f; rm /bin/cat; cp /tmp/cat /bin/cat"#;
    let data = vec![0; 1 << 20];
    for write in [false, true] {
        let session = library.open(&json!({"io_timeout_ms": 700})).ok().unwrap();
        session.root_sh(replace).assert_success();
        let outcome = within(700, || match write {
            true => session.write_file(b"/work/f", &data),
            false => session.read_file(b"/work/f", 100),
        });
        outcome.assert_dead("timeout", "io_timeout_ms の 700 ミリ秒");
        assert_eq!(outcome.stdout, b"");
        assert_eq!(children(), Vec::<i32>::new());
    }
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn the_output_limit_counts_both_streams() {
    let session = open();
    let exec = |script: &str| {
        let command = ["sh", "-c", script];
        session.exec(
            &json!({"command": command, "output_limit_bytes": 1000}),
            b"",
        )
    };
    let outcome = exec("head -c 600 /dev/zero; head -c 400 /dev/zero >&2");
    outcome.assert_success();
    assert_eq!((outcome.stdout.len(), outcome.stderr.len()), (600, 400));
    let outcome = exec("head -c 600 /dev/zero; sleep 0.1; head -c 401 /dev/zero >&2");
    outcome.assert_dead("output_limit", "output_limit_bytes の 1000 バイト");
    assert_eq!((outcome.stdout.len(), outcome.stderr.len()), (600, 400));
    assert_eq!(children(), Vec::<i32>::new());
}

const LIMIT: usize = 8 << 20;

/// 書いて読み戻す。
#[track_caller]
fn round_trip(session: &Session, path: &str, data: &[u8]) {
    session.write_file(path.as_bytes(), data).assert_ok();
    let outcome = session.read_file(path.as_bytes(), data.len());
    outcome.assert_ok();
    assert!(outcome.stdout == data, "{path:?}: {}", outcome.stdout.len());
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn files_are_shared_with_commands() {
    let session = open();
    let data = binary(LIMIT as u32);
    for size in [0, 1, 65536, 1_500_001] {
        round_trip(&session, "/work/f", &data[..size]);
        let outcome = session.sh("cat f", b"");
        assert!(outcome.stdout == data[..size], "{size}");
    }
    let start = Instant::now();
    session.write_file(b"/work/f", &data).assert_ok();
    let written = start.elapsed();
    let outcome = session.read_file(b"/work/f", LIMIT);
    let read = start.elapsed() - written;
    assert!(outcome.stdout == data, "{}", outcome.meta);
    eprintln!("8 MiB の書き込み {written:?}、読み込み {read:?}");
    let start = Instant::now();
    round_trip(&session, "/work/small", b"x");
    eprintln!("1 バイトの書き込みと読み込み {:?}", start.elapsed());

    session.sh("cat >made", &data[..100_000]).assert_success();
    let outcome = session.read_file(b"/work/made", LIMIT);
    assert!(outcome.stdout == data[..100_000]);
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn paths_are_data() {
    let session = open();
    let name = "x".repeat(255);
    // 一時ファイルの名前を足すと、長さの上限を超える
    let deep = format!(
        "/work{}/abcdefghi",
        format!("/{}", "d".repeat(199)).repeat(20)
    );
    let long = format!(
        "{}/{}",
        &deep[..deep.len() - 10],
        "e".repeat(4095 - deep.len() + 9)
    );
    assert_eq!(long.len(), 4095);
    for path in [
        "/work/a b/ c ",
        "/work/-rf/--help",
        "/work/\n/\n\n",
        "/work/'\"\\",
        "/work/$(touch bad)`touch bad`;touch bad&*?[a]~",
        "/work/日本語/\u{1}\u{7f}",
        "//work/./x/../y",
        &format!("/work/{name}"),
        &long,
    ] {
        round_trip(&session, path, path.as_bytes());
    }
    let outcome = session.sh("ls -A . 'a b' -- -rf; find . -name bad; find / -name '.php-linux*' 2>/dev/null; cat -- \"$(printf '\\n/\\n\\n.')\" | wc -c", b"");
    let listing = String::from_utf8_lossy(&outcome.stdout);
    assert!(
        listing.contains(" c \n") && listing.contains("--help\n"),
        "{listing}"
    );
    assert!(
        !listing.contains("./bad") && !listing.contains(".php-linux"),
        "{listing}"
    );
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn file_failures_are_classified_and_keep_the_session() {
    let session = open();
    let prepare = "
        umask 022; cd /work
        echo secret >/root/f; mkdir -p /root/d; ln -s /root/f to-secret
        mkdir locked; echo old >locked/f; chmod 700 locked
        echo old >mine; chown user mine; chmod 400 mine
        echo old >root-file; echo old >unreadable; chmod 600 unreadable
        echo old >/tmp/sticky; chmod 666 /tmp/sticky
        echo old >mounted; chmod 666 mounted; mount --bind mounted mounted
        ln -s mine link; ln -s absent dangling; ln -s loop loop; ln -s /tmp dir-link
        mkfifo fifo; chmod 666 fifo; printf 12345 >five; chown user five";
    session.root_sh(prepare).assert_success();

    let denied = "permission_denied";
    let (missing, special) = ("not_found", "not_regular_file");
    for (path, read, write) in [
        ("/work/missing", missing, ""),
        ("/work/no/such/dir", missing, ""),
        ("/work/five/under/a/file", missing, missing),
        ("/work/dangling", missing, special),
        ("/work/dangling/x", missing, missing),
        ("/work/loop", missing, special),
        ("/work/loop/x", missing, missing),
        ("/root/f", denied, denied),
        ("/root/new/dir/f", denied, denied),
        ("/work/to-secret", denied, special),
        ("/work/locked/f", denied, denied),
        ("/work/unreadable", denied, denied),
        ("/work/mine", "", denied),
        ("/work/root-file", "", denied),
        ("/tmp/sticky", "", denied),
        ("/etc/new", missing, denied),
        ("/new", missing, denied),
        ("/proc/new", missing, denied),
        ("/work", special, special),
        ("/tmp/../work", special, special),
        ("/work/fifo", special, special),
        ("/dev/zero", special, special),
        ("/dev/null", special, special),
        ("/sys/class/net/lo/speed", special, denied),
        ("/work/link", "", special),
        ("/work/mounted", "", special),
    ] {
        for (code, outcome) in [
            (read, session.read_file(path.as_bytes(), LIMIT)),
            (write, session.write_file(path.as_bytes(), b"new")),
        ] {
            eprintln!("{path}: {}", outcome.meta["error"]);
            match code {
                "" => outcome.assert_ok(),
                code => outcome.assert_file_error(code),
            }
        }
    }
    // 断った書き込みは、何も変えていない
    let check =
        "cd /work; cat mine root-file unreadable locked/f /tmp/sticky /root/f; readlink link";
    let outcome = session.root_sh(check);
    assert_eq!(outcome.stdout, b"old\nold\nold\nold\nold\nsecret\nmine\n");

    session
        .read_file(b"/work/five", 4)
        .assert_file_error("too_large");
    session
        .read_file(b"/work/five", 0)
        .assert_file_error("too_large");
    assert_eq!(session.read_file(b"/work/five", 5).stdout, b"12345");
    assert_eq!(
        session.read_file(b"/work/five", usize::MAX).stdout,
        b"12345"
    );
    session.sh("truncate -s 100G huge", b"").assert_success();
    session
        .read_file(b"/work/huge", LIMIT)
        .assert_file_error("too_large");
    // 大きさが 0 と見えるファイルでも、中身と上限を確かめる
    let outcome = session.read_file(b"/proc/version", LIMIT);
    assert!(outcome.stdout.starts_with(b"Linux"), "{}", outcome.meta);
    session
        .read_file(b"/proc/version", 5)
        .assert_file_error("too_large");

    // ディレクトリへのリンクは辿る
    session
        .write_file(b"/work/dir-link/through", b"x")
        .assert_ok();
    session.sh("test -f /tmp/through", b"").assert_success();
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn replacing_a_file_is_atomic_and_keeps_its_mode() {
    let session = open();
    session.write_file(b"/work/new/f", b"first").assert_ok();
    let stat = "stat -c '%a %U' new new/f";
    assert_eq!(session.sh(stat, b"").stdout, b"755 user\n644 user\n");

    session
        .sh(
            "chmod 4750 new/f; ln new/f hard; exec 3<new/f; (sleep 1; cat <&3 >late) &",
            b"",
        )
        .assert_success();
    session.write_file(b"/work/new/f", b"second").assert_ok();
    // 開いていた物と、ハードリンクの他の名前は、元のまま
    let outcome = session.sh(&format!("{stat}; cat hard; sleep 1.5; cat late"), b"");
    assert_eq!(outcome.stdout, b"755 user\n750 user\nfirstfirst");

    // 失敗しても元のまま残り、一時ファイルは残らず、空きが戻る
    let big = vec![1; 200 << 20];
    for _ in 0..3 {
        let outcome = session.write_file(b"/work/new/f", &big);
        outcome.assert_file_error("no_space");
    }
    session
        .sh("dd if=/dev/zero of=fill bs=64k 2>/dev/null; :", b"")
        .assert_success();
    session
        .write_file(b"/work/new/f", &big[..1 << 20])
        .assert_file_error("no_space");
    let outcome = session.sh("cat new/f; ls -A new; rm fill", b"");
    assert_eq!(outcome.stdout, b"secondf\n");
    round_trip(&session, "/work/new/f", &big[..1 << 20]);
}

/// ゲストの root は、手順で使うコマンドを置き換えられる。
#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn a_lying_guest_cannot_exceed_the_limit() {
    let session = open();
    let replace = r#"cp "$(command -v busybox)" /tmp/busybox
        printf '#!/tmp/busybox sh\n[ -p /dev/stdin ] || exec /tmp/busybox yes\n' >/tmp/cat; chmod 755 /tmp/cat
        rm /bin/cat; cp /tmp/cat /bin/cat"#;
    session.root_sh(replace).assert_success();
    // 何も書かずに成功したと偽る
    session
        .write_file(b"/work/f", b"x")
        .assert_file_error("no_space");
    session.sh("echo x >f", b"").assert_success();
    for max_bytes in [2, 100_000] {
        let outcome = session.read_file(b"/work/f", max_bytes);
        outcome.assert_file_error("too_large");
    }
    session.sh("true", b"").assert_success();

    // 手順を動かせなければ、VM を破棄する
    session.root_sh("rm /bin/cat").assert_success();
    let outcome = session.read_file(b"/work/f", 10);
    outcome.assert_dead("engine_error", "手順を動かせない");
    assert_eq!(children(), Vec::<i32>::new());
    session
        .read_file(b"/work/f", 10)
        .assert_dead("session_closed", "手順");
}

/// 手順が壊れていれば、書き込みを成功や容量の不足にせず、VM を破棄する。
#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn a_broken_write_procedure_is_not_a_success() {
    // 途中の緩衝には入り切らない大きさ
    let data = vec![1; LIMIT];
    // 読まずに終わると、kwtty が残りの stdin を捨て、送り切ったように見えることがある。stdin を開いたままの
    // プロセスを残し、捨てられないようにする
    let fake = "#!/tmp/busybox sh\\nexec 3<&0; /tmp/busybox sleep 1000 >/dev/null 2>&1 &\\n";
    let early = "成功したと伝えてきた";
    for (break_it, expected) in [
        (
            format!("printf '{fake}exit 0\\n' >/tmp/f; mv /tmp/f /bin/sh"),
            early,
        ),
        (
            format!(
                "printf '{fake}exit 0\\n' >/tmp/f; printf '{fake}echo {LIMIT}\\n' >/tmp/g
                chmod 755 /tmp/g; mv /tmp/f /bin/cat; mv /tmp/g \"$(command -v stat)\""
            ),
            early,
        ),
        ("rm /bin/cat".into(), "Code(127)"),
        ("rm \"$(command -v stat)\"".into(), "Code(127)"),
        ("rm \"$(command -v mktemp)\"".into(), "Code(127)"),
    ] {
        let session = open();
        let prepare = format!("cp \"$(command -v busybox)\" /tmp/busybox; umask 0; {break_it}");
        let prepare = prepare.replace("; mv /tmp/f", "; chmod 755 /tmp/f; mv /tmp/f");
        session.root_sh(&prepare).assert_success();
        let outcome = session.write_file(b"/work/f", &data);
        outcome.assert_dead("engine_error", expected);
        assert_eq!(children(), Vec::<i32>::new());
    }
}
