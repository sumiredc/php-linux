//! 本物のワーカーで VM を動かす。`ci/ffi.sh` で動かす。

mod common;

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;
use std::{fs, thread};

use common::{Install, Session, alpine, children, command, only_child, run_c_program};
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
    for name in ["php-linux-worke", "control"] {
        let session = open();
        let worker = only_child();
        let tasks = fs::read_dir(format!("/proc/{worker}/task")).unwrap();
        let tasks: Vec<_> = tasks.map(|task| task.unwrap().path()).collect();
        assert_eq!(tasks.len(), 2);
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
    kill(only_child());
    thread::sleep(Duration::from_millis(300));
    session
        .sh("true", b"")
        .assert_dead("session_closed", "シグナル 9");
    assert_eq!(children(), Vec::<i32>::new());

    let session = open();
    let script = "(sleep 0.3; echo c >/proc/sysrq-trigger) &";
    session.root_sh(script).assert_success();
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

    let outcome = session.sh("yes", b"");
    outcome.assert_dead("output_limit", "8388608 バイト");
    assert!(outcome.stdout == b"y\n".repeat(half));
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
