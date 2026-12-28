//! カーネルなしで確かめられる、`.so` の振る舞い。ワーカーの代わりに、シェルスクリプトを動かす。

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use std::{env, fs, mem, thread};

use common::{Install, LIBRARY, Library, WORKER, build_dir, children, root, run_c_program};
use serde_json::json;

/// 版の挨拶と、`Open` への応答
const GREET: &str = r"printf 'phpl\001\000\000\000' >&3";
const DONE: &str = r"printf '\201\000\000\000\000' >&3";
/// 切断されるまで動き続ける
const STAY: &str = "exec cat <&3 >/dev/null";
/// 最初の要求が届いてから、出力を 1 つ送って終わる
const DIE: &str = r"head -c 60 <&3 >/dev/null; printf '\204\002\000\000\000ab' >&3; exit 7";

/// `open` は成功し、その後に `script` を動かすワーカー。
fn opened(script: &str) -> Install {
    Install::with_script(&format!("{GREET}\n{DONE}\n{script}"))
}

#[track_caller]
fn engine_error(script: &str, expected: &str) {
    let (status, message) = Install::with_script(script).load().open_error();
    assert_eq!(status, "engine_error", "{message}");
    assert!(message.contains(expected), "{message}");
}

#[test]
fn c_program_gets_errors_instead_of_crashes() {
    run_c_program(&Install::new().0, "errors");
}

#[test]
fn only_the_public_functions_are_exported() {
    let output = Command::new("nm")
        .args(["-D", "--defined-only", "--format=posix"])
        .arg(build_dir().join(LIBRARY))
        .output()
        .unwrap();
    assert!(output.status.success());
    let exported: BTreeSet<_> = str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| line.split(' ').next().unwrap())
        .collect();

    let include = Path::new(env!("CARGO_MANIFEST_DIR")).join("include");
    for name in ["php_linux_sandbox.h", "php_linux_sandbox.ffi.h"] {
        let header = fs::read_to_string(include.join(name)).unwrap();
        let declared: BTreeSet<_> = header
            .lines()
            .filter(|line| !line.starts_with("//"))
            .filter_map(|line| line.split_once('(')?.0.rsplit([' ', '*']).next())
            .collect();
        assert_eq!(declared.len(), 9, "{declared:?}");
        assert_eq!(declared, exported, "{name}");
    }
}

#[test]
fn a_worker_that_cannot_start_is_an_engine_error() {
    let refused = |install: &Install, expected: &str| {
        let (status, message) = install.load().open_error();
        assert_eq!(status, "engine_error");
        let path = install.path(WORKER);
        assert!(message.contains(path.to_str().unwrap()), "{message}");
        assert!(message.contains(expected), "{message}");
    };
    let install = Install::new();
    refused(&install, "No such file");
    install.write_worker("#!/bin/sh\n", "644");
    refused(&install, "Permission denied");
    install.write_worker("実行ファイルではない", "755");
    refused(&install, "Exec format error");
    fs::remove_file(install.path(WORKER)).unwrap();
    fs::create_dir(install.path(WORKER)).unwrap();
    refused(&install, "Permission denied");
}

#[test]
fn the_worker_is_found_next_to_the_real_library() {
    let real = Install::with_script(&format!("{GREET}\n{DONE}\n{STAY}"));
    let link = Install::new();
    fs::remove_file(link.path(LIBRARY)).unwrap();
    std::os::unix::fs::symlink(real.path(LIBRARY), link.path(LIBRARY)).unwrap();
    assert!(link.load().open(&json!({})).is_ok());

    // 読み込んだ後に作業ディレクトリが変わると、別の場所を指す
    let up = "../".repeat(env::current_dir().unwrap().components().count());
    let relative = PathBuf::from(up).join(real.path(LIBRARY).strip_prefix("/").unwrap());
    let other = Install::with_script(&format!("{GREET}\n{DONE}\n{STAY}"));
    let relative_other = relative
        .parent()
        .unwrap()
        .with_file_name(other.0.file_name().unwrap())
        .join(LIBRARY);
    let (status, message) = Library::load(&relative_other).open_error();
    assert_eq!(status, "engine_error");
    assert!(message.contains("絶対パス"), "{message}");
}

#[test]
fn an_incompatible_worker_is_an_engine_error() {
    let version_2 = format!(r"printf 'phpl\002\000\000\000' >&3; {STAY}");
    engine_error(&version_2, "版が違う (.so は 1、ワーカーは 2)");
    // 版の違いに気付いて、先に終わる
    engine_error(r"printf 'phpl\002\000\000\000' >&3; exit 2", "ワーカーは 2");
    let other = format!("echo 'HTTP/1.1 200 OK' >&3; {STAY}");
    engine_error(&other, "このプロトコルを話していない");
}

#[test]
fn a_worker_that_dies_during_open_is_an_engine_error() {
    engine_error("exit 0", "終了コード 0");
    engine_error("exit 3", "起動の準備に失敗した");
    engine_error("exit 101", "内部エラー");
    engine_error("kill -9 $$", "シグナル 9");
    engine_error(
        &format!("{GREET}; printf '\\201' >&3; exit 1"),
        "終了コード 1",
    );
    // 通信路の、ワーカーの側の fd を、他のプロセスが持ち続けている
    let start = Instant::now();
    engine_error("sleep 30 & kill -9 $$", "シグナル 9");
    assert!(start.elapsed() < Duration::from_secs(15));
    engine_error("exec 3>&-; exec sleep 60", "通信路を閉じた");
    let failed = r#"{"engine":{"message":"壊れた"}}"#;
    let header = format!(r"\203\{:03o}\000\000\000", failed.len());
    engine_error(
        &format!("{GREET}; printf '{header}{failed}' >&3; exit 1"),
        "壊れた",
    );
}

#[test]
fn a_worker_that_breaks_the_protocol_is_killed() {
    for (frame, expected) in [
        (r"\204\001\000\000\000x", "順序"),
        (r"\177\000\000\000\000", "unknown frame kind"),
        (r"\204\377\377\377\377", "too long"),
        (r"\202\001\000\000\000x", "invalid JSON"),
    ] {
        engine_error(&format!("{GREET}; printf '{frame}' >&3; {STAY}"), expected);
    }

    let install = opened(&format!("sleep 0.2; {DONE}; {STAY}"));
    let session = install.load().open(&json!({})).ok().unwrap();
    session
        .exec(&root(&["a"]), b"")
        .assert_dead("engine_error", "順序");
    assert_eq!(children(), Vec::<i32>::new());
    session
        .exec(&root(&["a"]), b"")
        .assert_dead("session_closed", "順序");
}

#[test]
fn closing_does_not_wait_for_the_worker_to_cooperate() {
    let install = opened("exec sleep 30");
    let session = install.load().open(&json!({})).ok().unwrap();
    let start = Instant::now();
    drop(session);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(children(), Vec::<i32>::new());
}

#[test]
fn a_worker_that_stops_reading_does_not_cause_a_busy_loop() {
    // Open (36 バイト) の後は読まないが、応答は送る
    let install = Install::new();
    let script = r#"#!/usr/bin/perl
        open(my $socket, '+<&=', 3) or die;
        sysread($socket, my $request, 36);
        shutdown($socket, 0) or die;
        syswrite($socket, "phpl\1\0\0\0\x81\0\0\0\0");
        sleep 1;
        syswrite($socket, "\x82\x0a\0\0\0{\"code\":0}");
        sleep 30;
    "#;
    install.write_worker(script, "755");
    let session = install.load().open(&json!({})).ok().unwrap();
    let before = thread_cpu_time();
    let outcome = session.exec(&root(&["a"]), &[0; 1000]);
    let used = thread_cpu_time() - before;
    // 結果は受け取れるが、次の要求は送れない
    assert_eq!(outcome.meta["exit_code"], 0, "{outcome:?}");
    assert_eq!(outcome.meta["session_alive"], false);
    assert!(used < Duration::from_millis(300), "{used:?}");
    assert_eq!(children(), Vec::<i32>::new());
}

fn thread_cpu_time() -> Duration {
    // SAFETY: time は書き込める
    unsafe {
        let mut time = mem::zeroed();
        assert_eq!(
            libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time),
            0
        );
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }
}

#[test]
fn a_worker_that_dies_during_exec_is_reported_once() {
    let install = opened(DIE);
    let session = install.load().open(&json!({})).ok().unwrap();
    // stdin が残っていても止まらない
    let outcome = session.exec(&root(&["a"]), &vec![0; 4 << 20]);
    outcome.assert_dead("engine_error", "終了コード 7");
    assert_eq!(outcome.stdout, b"ab");
    assert_eq!(children(), Vec::<i32>::new());
    let outcome = session.exec(&root(&["a"]), b"");
    outcome.assert_dead("session_closed", "終了コード 7");
    assert_eq!(outcome.meta["error"]["code"], "worker_died");

    // Rust のテストは SIGPIPE を無視するため、C で確かめる
    run_c_program(&opened(DIE).0, "dying-worker");
}

#[test]
fn the_worker_inherits_nothing_from_the_caller() {
    // dash は起動時に、引き継いだシグナルの遮断を解いてしまうため、bash を使う
    let install = Install::new();
    let script = format!(
        r#"#!/bin/bash
        {GREET}; {DONE}
        cd "${{0%/*}}"
        cat /proc/$$/environ >environ
        tr '\0' '\n' </proc/$$/cmdline >cmdline
        while read -r line; do
            case $line in Sig[BI]*) echo "$line" ;; esac
        done </proc/$$/status >signals
        for fd in 0 1 2 3; do fds="$fds$(readlink /proc/$$/fd/$fd) "; done
        echo "$fds" >fds
        >ready; {STAY}"#
    );
    install.write_worker(&script, "755");
    // SAFETY: このスレッドの設定だけを変え、最後に戻す
    let session = unsafe {
        let (mut all, mut old) = (mem::zeroed(), mem::zeroed());
        libc::sigfillset(&mut all);
        libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut old);
        let session = install.load().open(&json!({})).ok().unwrap();
        // 呼び出し元の設定は変わらない
        let mut current = mem::zeroed();
        libc::pthread_sigmask(libc::SIG_SETMASK, &old, &mut current);
        assert_eq!(libc::sigismember(&current, libc::SIGSEGV), 1);
        session
    };
    while !install.path("ready").exists() {
        thread::sleep(Duration::from_millis(1));
    }
    let read = |name| fs::read_to_string(install.path(name)).unwrap();
    // bash が自分で足す PWD などは、/proc の environ には出ない
    assert_eq!(read("environ"), "");
    let signals: Vec<_> = read("signals")
        .lines()
        .map(|line| u64::from_str_radix(line.split_once('\t').unwrap().1, 16).unwrap())
        .collect();
    assert_eq!(signals[0], 0, "{signals:x?}");
    // テストの実行環境は SIGPIPE を無視している。他は、glibc と bash が自分で無視にする物がある
    assert_eq!(signals[1] & (1 << (libc::SIGPIPE - 1)), 0, "{signals:x?}");
    let fds = read("fds");
    let fds: Vec<_> = fds.split_whitespace().collect();
    assert_eq!(fds[..3], ["/dev/null"; 3]);
    assert!(fds[3].starts_with("socket:"), "{fds:?}");
    // スクリプトなので、インタープリターとファイルのパスが並ぶ。それ以外の引数はない
    assert_eq!(read("cmdline").lines().count(), 2);
    drop(session);
}

#[test]
fn endless_output_is_cut_off() {
    // 要求が届いてから、64 KiB ちょうどの出力を送り続ける
    let install = opened(
        r"head -c 60 <&3 >/dev/null; while printf '\205\000\000\001\000' >&3 && head -c 65536 /dev/zero >&3; do :; done",
    );
    let session = install.load().open(&json!({})).ok().unwrap();
    let outcome = session.exec(&root(&["a"]), b"");
    outcome.assert_dead("output_limit", "8388608 バイト");
    assert_eq!((outcome.stdout.len(), outcome.stderr.len()), (0, 8 << 20));
    assert_eq!(children(), Vec::<i32>::new());
    session
        .exec(&root(&["a"]), b"")
        .assert_dead("session_closed", "8388608 バイト");
}
