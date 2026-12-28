//! 本物のワーカーで VM を動かす。`ci/ffi.sh` で動かす。

mod common;

use std::thread;
use std::time::Duration;

use common::{LIBRARY, Library, Session, build_dir, children, only_child, root, run_c_program};
use serde_json::json;

fn open() -> Session {
    let library = Library::load(&build_dir().join(LIBRARY));
    library.open(&json!({})).unwrap_or_else(|e| panic!("{e:?}"))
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
    eprintln!("{}", run_c_program(&build_dir(), "vm"));
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn large_binary_data_survives() {
    let session = open();
    let data = binary(3_000_000);
    let outcome = session.exec(&root(&["cat"]), &data);
    outcome.assert_success();
    assert!(outcome.stdout == data, "{} バイト", outcome.stdout.len());

    // 出力が終わるまで stdin を読まない
    let script = "yes | head -c 1000000; yes e | head -c 1000000 >&2; wc -c";
    let outcome = session.sh(script, &data);
    outcome.assert_success();
    assert!(outcome.stdout == [&b"y\n".repeat(500_000)[..], b"3000000\n"].concat());
    assert!(outcome.stderr == b"e\n".repeat(500_000));

    // 読まれなかった stdin は、次のコマンドに混ざらない
    let outcome = session.exec(&root(&["head", "-c", "5"]), &data);
    outcome.assert_success();
    assert_eq!(outcome.stdout, &data[..5]);
    let outcome = session.exec(&root(&["cat"]), b"next");
    outcome.assert_success();
    assert_eq!(outcome.stdout, b"next");
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn options_reach_the_guest() {
    let library = Library::load(&build_dir().join(LIBRARY));
    let session = library.open(&json!({"memory_limit_mb": 64})).ok().unwrap();
    let script = r#"echo "$A|$PWD"; awk '/MemTotal/ { print ($2 < 65536) }' /proc/meminfo"#;
    let outcome = session.exec(
        &json!({"command": ["sh", "-c", script], "env": {"A": "b c"}, "cwd": "/tmp", "user": "0"}),
        b"",
    );
    outcome.assert_success();
    assert_eq!(outcome.stdout, b"b c|/tmp\n1\n");

    // 長さの上限の計算が、ワーカーと一致する
    let rest = 10 + (3 + 4) + 3 + (3 + 1) + (3 + 4) + 3;
    let echo = |len| session.exec(&root(&["echo", &"x".repeat(len)]), b"");
    let outcome = echo(65535 - rest);
    outcome.assert_success();
    assert_eq!(outcome.stdout.len(), 65535 - rest + 1);
    let outcome = echo(65536 - rest);
    assert_eq!(outcome.status(), "invalid_request");
    assert_eq!(outcome.meta["session_alive"], true);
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

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn a_vm_that_ended_while_idle_is_closed() {
    let session = open();
    kill(only_child());
    thread::sleep(Duration::from_millis(300));
    session
        .sh("true", b"")
        .assert_dead("session_closed", "シグナル 9");
    assert_eq!(children(), Vec::<i32>::new());

    let session = open();
    let script = "(sleep 0.3; echo c >/proc/sysrq-trigger) &";
    session.sh(script, b"").assert_success();
    thread::sleep(Duration::from_secs(1));
    session
        .sh("true", b"")
        .assert_dead("session_closed", "カーネルパニック");
    assert_eq!(children(), Vec::<i32>::new());
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn the_end_of_the_vm_during_a_command_is_an_engine_error() {
    let session = open();
    let outcome = session.sh("echo before; sleep 0.1; poweroff -f; sleep 1000", b"");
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

    let outcome = session.sh("yes", b"");
    outcome.assert_dead("output_limit", "8388608 バイト");
    assert!(outcome.stdout == b"y\n".repeat(half));
    assert_eq!(children(), Vec::<i32>::new());
}

#[test]
#[ignore = "カーネルが要る。ci/ffi.sh で動かす"]
fn sessions_in_threads_are_separate() {
    thread::scope(|scope| {
        for i in 0..4 {
            scope.spawn(move || {
                for _ in 0..3 {
                    let session = open();
                    let script = format!("test ! -e /tmp/f && echo {i} >/tmp/f && sleep 0.1");
                    session.sh(&script, b"").assert_success();
                    let outcome = session.sh("cat /tmp/f", b"");
                    assert_eq!(outcome.stdout, format!("{i}\n").as_bytes());
                    drop(session);
                    assert_eq!(children(), Vec::<i32>::new());
                }
            });
        }
    });
}
