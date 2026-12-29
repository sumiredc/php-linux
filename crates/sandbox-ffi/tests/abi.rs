//! カーネルなしで確かめられる、`.so` の振る舞い。ワーカーの代わりに、シェルスクリプトを動かす。

mod common;

use std::collections::BTreeSet;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use std::{env, fs, mem, thread};

use common::{
    IMAGES, Install, LIBRARY, Library, Outcome, WORKER, build_dir, children, command,
    leak_descriptors, run_c_program, within,
};
use serde_json::{Value, json};

/// 版の挨拶と、`Open` への応答
const GREET: &str = r"printf 'phpl\004\000\000\000' >&3";
const DONE: &str = r"printf '\201\000\000\000\000' >&3";
/// 切断されるまで動き続ける
const STAY: &str = "exec cat <&3 >/dev/null";
/// 最初の要求が届いてから (挨拶と `Open` は 89 バイト)、出力を 1 つ送って終わる
const DIE: &str = r"head -c 110 <&3 >/dev/null; printf '\204\002\000\000\000ab' >&3; exit 7";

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
        assert_eq!(declared.len(), 11, "{declared:?}");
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
fn images_are_chosen_by_registered_names() {
    // 開いたイメージの中身を、理由として返すワーカー
    let install = Install::with_script(&format!(
        r#"{GREET}
        message="{{\"engine\":{{\"message\":\"got $(cat <&4)\"}}}}"
        printf "\\203\\$(printf %03o ${{#message}})\\000\\000\\000%s" "$message" >&3"#
    ));
    fs::create_dir(install.path("sub")).unwrap();
    fs::write(install.path("sub/relative"), "relative").unwrap();
    fs::write(install.path("absolute"), "absolute").unwrap();
    install.write_images(&json!({
        "default": "a",
        "images": {
            "a": "sub/relative",
            "b-1.0": install.path("absolute"),
            "missing": "sub/missing",
            "directory": "sub",
        },
    }));
    let library = install.load();
    let open = |image| library.open_error_with(&json!({"image": image}));
    let engine_error = |image, expected: &str| {
        let (status, message) = open(image);
        assert_eq!(status, "engine_error", "{message}");
        assert!(message.contains(expected), "{message}");
    };
    engine_error(json!(null), "got relative");
    engine_error(json!("a"), "got relative");
    engine_error(json!("b-1.0"), "got absolute");
    engine_error(json!("missing"), "sub/missing を開けない: No such file");
    engine_error(json!("directory"), "通常のファイルではない");
    let fifo = install.path("sub/missing");
    assert!(Command::new("mkfifo").arg(fifo).status().unwrap().success());
    engine_error(json!("missing"), "通常のファイルではない");

    // 登録名の代わりに、実在するファイルのパスは使えない
    let path = install.path("absolute");
    for image in [
        "",
        "sub/relative",
        "absolute",
        "c",
        "../a",
        "A",
        path.to_str().unwrap(),
    ] {
        let (status, message) = open(json!(image));
        assert_eq!(status, "invalid_request", "{image:?}: {message}");
    }
}

#[test]
fn a_broken_image_registry_is_an_engine_error() {
    let install = Install::with_script(STAY);
    let library = install.load();
    let refused = |expected: &str| {
        let (status, message) = library.open_error_with(&json!({"image": "a"}));
        assert_eq!(status, "engine_error", "{message}");
        let path = install.path(IMAGES);
        assert!(message.contains(path.to_str().unwrap()), "{message}");
        assert!(message.contains(expected), "{message}");
    };
    for (registry, expected) in [
        ("", "EOF"),
        ("[]", "invalid"),
        (r#"{"images": {"a": "image"}}"#, "missing field `default`"),
        (r#"{"default": "a"}"#, "missing field `images`"),
        (r#"{"default": "a", "images": {"a": 1}}"#, "invalid type"),
        (
            r#"{"default": "a", "images": {"a": "image"}, "x": 1}"#,
            "unknown field",
        ),
        (r#"{"default": "b", "images": {"a": "image"}}"#, "default"),
        (
            r#"{"default": "a", "images": {"a": "image", "/b": "image"}}"#,
            "/b",
        ),
    ] {
        fs::write(install.path(IMAGES), registry).unwrap();
        refused(expected);
    }
    fs::write(install.path(IMAGES), " ".repeat((1 << 20) + 1)).unwrap();
    refused("超える");
    fs::remove_file(install.path(IMAGES)).unwrap();
    refused("No such file");
}

#[test]
fn an_incompatible_worker_is_an_engine_error() {
    let version_5 = format!(r"printf 'phpl\005\000\000\000' >&3; {STAY}");
    engine_error(&version_5, "版が違う (.so は 4、ワーカーは 5)");
    // 版の違いに気付いて、先に終わる
    engine_error(r"printf 'phpl\005\000\000\000' >&3; exit 2", "ワーカーは 5");
    let other = format!("echo 'HTTP/1.1 200 OK' >&3; {STAY}");
    engine_error(&other, "このプロトコルを話していない");
}

#[test]
fn a_worker_that_dies_during_open_is_an_engine_error() {
    engine_error("exit 0", "終了コード 0");
    engine_error("exit 3", "起動の準備に失敗した");
    engine_error("exit 101", "内部エラー");
    engine_error("kill -9 $$", "シグナル 9");
    engine_error("kill -SYS $$", "シグナル 31 で終了した (許可されていない");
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
        .exec(&command(&["a"]), b"")
        .assert_dead("engine_error", "順序");
    assert_eq!(children(), Vec::<i32>::new());
    session
        .exec(&command(&["a"]), b"")
        .assert_dead("session_closed", "順序");
}

/// 要求ごとに、あり得ない応答を返す。どれも切断では終わらないため、SIGKILL で止める。
#[test]
fn replies_that_do_not_fit_the_request_kill_the_worker() {
    type Call = fn(&common::Session) -> Outcome;
    let exec: Call = |session| session.exec(&command(&["a"]), b"");
    let write: Call = |session| session.write_file(b"/a", b"x");
    let read: Call = |session| session.read_file(b"/a", 10);
    let json = |kind: &str, json: &str| {
        format!(r#"put("\x{kind}" . pack('V', {}) . '{json}');"#, json.len())
    };
    let done = r#"put($done);"#;
    let stdout = r#"put("\x84\1\0\0\0x");"#;
    let exited = json("82", r#"{"code":0}"#);
    let start = json("83", r#"{"start":{"message":""}}"#);
    let file = json("83", r#"{"file":{"code":"not_found","message":""}}"#);
    let cases = [
        (exec, done, "順序"),
        (exec, &file, "順序"),
        (write, stdout, "順序"),
        (write, &exited, "順序"),
        (write, &start, "順序"),
        (read, &exited, "順序"),
        (read, &start, "順序"),
        (exec, &json("82", r#"{"signal":0}"#), "シグナルで終了"),
        (exec, &json("82", r#"{"signal":65}"#), "シグナルで終了"),
        (exec, &json("82", r#"{"signal":256}"#), "invalid JSON"),
    ];
    for (call, reply, expected) in cases {
        let install = perl(&format!(
            "opened();
            sysread($s, my $request, 10); {reply} sleep 60;"
        ));
        let session = install.load().open(&json!({})).ok().unwrap();
        let outcome = within(0, || call(&session));
        outcome.assert_dead("engine_error", expected);
        assert_eq!(outcome.stdout, b"", "{reply}");
        assert_eq!(children(), Vec::<i32>::new(), "{reply}");
    }
}

/// 応答を待っていない間に届いたフレームも、見逃さずに止める。
#[test]
fn unexpected_frames_kill_the_worker_without_waiting() {
    let open = |script: &str| {
        let install = perl(&format!("opened(); {script} sleep 60;"));
        install.load().open(&json!({})).ok().unwrap()
    };
    let extra = r#"put("\x84\1\0\0\0x");"#;

    // 次の要求を送る前
    let session = open(extra);
    thread::sleep(Duration::from_millis(300));
    let outcome = within(0, || session.exec(&command(&["a"]), b""));
    outcome.assert_dead("session_closed", "順序");
    assert_eq!(children(), Vec::<i32>::new());

    // 終了を伝えた後、残りの stdin を送っている間。結果は返し、VM だけを破棄する
    let exited = r#"sysread($s, my $exec, 10); put("\x82\x0a\0\0\0{\"code\":3}");"#;
    let session = open(&format!("{exited} {extra}"));
    let input = vec![0; 4 << 20];
    let outcome = within(0, || session.exec(&command(&["a"]), &input));
    assert_eq!(outcome.status(), "exited");
    assert_eq!(outcome.meta["session_alive"], false);
    assert_eq!(children(), Vec::<i32>::new());
}

#[test]
fn messages_from_the_worker_are_bounded() {
    const MAX: usize = 64 * 1024;
    let open = |len: usize| {
        let text = len - r#"{"engine":{"message":""}}"#.len();
        let script = format!(
            r#"put($greet . "\x83" . pack('V', {len}));
            put('{{"engine":{{"message":"' . 'x' x {text} . '"}}}}'); sleep 60;"#
        );
        perl(&script).load().open_error()
    };
    let (status, message) = open(MAX);
    assert_eq!(status, "engine_error");
    assert!(message.starts_with("xxx") && message.len() < MAX);
    let (status, message) = open(MAX + 1);
    assert_eq!(status, "engine_error");
    assert!(message.contains("too long"), "{message:.200}");
}

#[test]
fn closing_does_not_wait_for_the_worker_to_cooperate() {
    // SIGSTOP で止まっていても、SIGKILL は効く
    for script in ["exec sleep 30", "trap '' TERM; kill -STOP $$; sleep 30"] {
        let session = opened(script).load().open(&json!({})).ok().unwrap();
        thread::sleep(Duration::from_millis(50));
        within(0, || drop(session));
        assert_eq!(children(), Vec::<i32>::new());
    }
}

#[test]
fn a_worker_that_stops_reading_does_not_cause_a_busy_loop() {
    // Open の後は読まないが、応答は送る
    let install = Install::new();
    let script = r#"#!/usr/bin/perl
        open(my $socket, '+<&=', 3) or die;
        sysread($socket, my $head, 13);
        sysread($socket, my $request, unpack('V', substr($head, 9)));
        shutdown($socket, 0) or die;
        syswrite($socket, "phpl\4\0\0\0\x81\0\0\0\0");
        sleep 1;
        syswrite($socket, "\x82\x0a\0\0\0{\"code\":0}");
        sleep 30;
    "#;
    install.write_worker(script, "755");
    let session = install.load().open(&json!({})).ok().unwrap();
    let before = thread_cpu_time();
    let outcome = session.exec(&command(&["a"]), &[0; 1000]);
    let used = thread_cpu_time() - before;
    // 結果は受け取れるが、次の要求は送れない
    assert_eq!(outcome.meta["exit_code"], 0, "{outcome:?}");
    assert_eq!(outcome.meta["session_alive"], false);
    assert!(used < Duration::from_millis(300), "{used:?}");
    assert_eq!(children(), Vec::<i32>::new());
}

/// `ReadFile` を受け取ってから、`replies` を送るワーカー。
fn reading(replies: &str) -> Install {
    let end = r#"{"file":{"code":"too_large","message":"大きい"}}"#;
    let failed = format!(r"\203\{:03o}\000\000\000{end}", end.len());
    let replies = replies.replace("FAILED", &failed);
    opened(&format!(
        "head -c 110 <&3 >/dev/null; printf '{replies}' >&3; {STAY}"
    ))
}

#[test]
fn file_contents_are_bounded_even_if_the_worker_lies() {
    let read = |replies: &str, max_bytes| {
        let session = reading(replies).load().open(&json!({})).ok().unwrap();
        let outcome = session.read_file(b"/a", max_bytes);
        assert_eq!(
            children().len(),
            usize::from(outcome.meta["session_alive"] == true)
        );
        outcome
    };
    let two = r"\204\002\000\000\000ab";
    let done = r"\201\000\000\000\000";
    let outcome = read(&format!("{two}{two}{done}"), 4);
    assert_eq!(
        (outcome.status(), &outcome.stdout[..]),
        ("ok", &b"abab"[..])
    );

    for max_bytes in [0, 1, 3] {
        let outcome = read(&format!("{two}{two}{done}"), max_bytes);
        outcome.assert_dead("engine_error", "max_bytes");
        assert_eq!(outcome.stdout, b"");
    }
    // 途中までの内容は返さない
    let outcome = read(&format!("{two}FAILED"), 4);
    outcome.assert_file_error("too_large");
    assert_eq!(outcome.stdout, b"");
    let stderr = r"\205\001\000\000\000x";
    let exited = r#"\202\012\000\000\000{"code":0}"#;
    for reply in [stderr, exited] {
        let outcome = read(&format!("{two}{reply}"), 4);
        outcome.assert_dead("engine_error", "順序");
        assert_eq!(outcome.stdout, b"");
    }
}

#[test]
fn invalid_paths_do_not_reach_the_worker() {
    let session = opened(STAY).load().open(&json!({})).ok().unwrap();
    for path in [&b""[..], b"a", b"/a\0", b"/\xff", b"/a/"] {
        for outcome in [session.write_file(path, b"x"), session.read_file(path, 1)] {
            assert_eq!(outcome.status(), "invalid_request", "{path:?}");
            assert_eq!(outcome.meta["session_alive"], true);
        }
    }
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
    let outcome = session.exec(&command(&["a"]), &vec![0; 4 << 20]);
    outcome.assert_dead("engine_error", "終了コード 7");
    assert_eq!(outcome.stdout, b"ab");
    assert_eq!(children(), Vec::<i32>::new());
    let outcome = session.exec(&command(&["a"]), b"");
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
        for fd in 0 1 2 3 4; do fds="$fds$(readlink /proc/$$/fd/$fd) "; done
        echo "$fds" >fds
        for fd in /proc/$$/fd/*; do readlink "$fd"; done >all-fds
        cat /proc/$$/stat >stat
        grep flags /proc/$$/fdinfo/4 >image-flags
        >ready; {STAY}"#
    );
    install.write_worker(&script, "755");
    let leaked = leak_descriptors(&install.path("leaked"));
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
    let image = fs::canonicalize(install.path("image")).unwrap();
    assert_eq!(Path::new(fds[4]), image);
    let flags = read("image-flags");
    let flags = i32::from_str_radix(flags.split_whitespace().nth(1).unwrap(), 8).unwrap();
    assert_eq!(flags & libc::O_ACCMODE, libc::O_RDONLY, "{flags:o}");
    // close-on-exec のない fd も渡らない。本物のワーカーは自分でも閉じるため、.so だけの動作をここで見る
    let all = read("all-fds");
    for fd in &leaked {
        let target = fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd())).unwrap();
        assert!(
            !all.lines().any(|line| Path::new(line) == target),
            "{target:?}: {all}"
        );
    }
    // 端末と、呼び出し元のプロセスグループから離れている
    let stat = read("stat");
    let fields: Vec<_> = stat.split(' ').collect();
    assert_eq!([fields[4], fields[5]], [fields[0]; 2], "{stat}");
    // スクリプトなので、インタープリターとファイルのパスが並ぶ。それ以外の引数はない
    assert_eq!(read("cmdline").lines().count(), 2);
    drop(session);
}

#[test]
fn endless_output_is_cut_off() {
    // 要求が届いてから、64 KiB ちょうどの出力を送り続ける
    let install = opened(
        r"head -c 110 <&3 >/dev/null; while printf '\205\000\000\001\000' >&3 && head -c 65536 /dev/zero >&3; do :; done",
    );
    let session = install.load().open(&json!({})).ok().unwrap();
    let outcome = session.exec(&command(&["a"]), b"");
    outcome.assert_dead("output_limit", "8388608 バイト");
    assert_eq!((outcome.stdout.len(), outcome.stderr.len()), (0, 8 << 20));
    assert_eq!(children(), Vec::<i32>::new());
    session
        .exec(&command(&["a"]), b"")
        .assert_dead("session_closed", "8388608 バイト");
}

/// `$s` が通信路の、perl のワーカー。`put` は全てを送り、`nap` は 1 ミリ秒休む。
fn perl(script: &str) -> Install {
    let install = Install::new();
    let head = r#"#!/usr/bin/perl
        open(our $s, '+<&=', 3) or die;
        sub put {
            my $data = shift;
            while (length $data) { my $n = syswrite($s, $data) or exit; substr($data, 0, $n) = ''; }
        }
        sub nap { select(undef, undef, undef, 0.001) }
        my $greet = "phpl\4\0\0\0";
        my $done = "\x81\0\0\0\0";
        # 挨拶と Open を読み、答える
        sub opened {
            sysread($s, my $head, 13);
            sysread($s, my $body, unpack('V', substr($head, 9)));
            put($greet . $done);
        }
    "#;
    install.write_worker(&format!("{head}{script}"), "755");
    install
}

const LIMIT_MS: u64 = 300;

#[test]
fn opening_ends_at_the_deadline() {
    let scripts = [
        "sleep 60;",
        "put($greet); sleep 60;",
        // 長いフレームを、少しずつ送り続ける
        r#"put("$greet\x83\0\0\1\0"); while (1) { put(' '); nap(); }"#,
        r#"put($greet); put("\x83\0\0\1\0"); kill 'STOP', $$; sleep 60;"#,
    ];
    thread::scope(|scope| {
        for script in scripts {
            scope.spawn(move || {
                let install = perl(script);
                let library = install.load();
                let config = json!({"boot_timeout_ms": LIMIT_MS});
                let (status, message) = within(LIMIT_MS, || library.open_error_with(&config));
                assert_eq!(status, "timeout", "{script}: {message}");
                assert!(message.contains("boot_timeout_ms の 300"), "{message}");
            });
        }
    });
}

/// `Open` に答えた後で `script` を動かし、`call` を期限まで待つ。
fn timed_out(script: &str, call: impl FnOnce(&common::Session) -> Outcome) -> Outcome {
    let install = perl(&format!("opened(); {script}"));
    let config = json!({"io_timeout_ms": LIMIT_MS});
    let session = install.load().open(&config).ok().unwrap();
    let outcome = within(LIMIT_MS, || call(&session));
    assert_eq!(children(), Vec::<i32>::new(), "{script}");
    session
        .exec(&command(&["a"]), b"")
        .assert_dead("session_closed", "");
    outcome
}

#[test]
fn commands_end_at_the_deadline_whatever_the_worker_does() {
    let request = json!({"command": ["a"], "timeout_ms": LIMIT_MS});
    let input = vec![0; 4 << 20];
    let ab = r#"sysread($s, my $exec, 10); put("\x84\2\0\0\0ab");"#;
    let request = &request;
    let cases = [
        // 何も読まず、何も答えない
        ("sleep 60;".into(), &input[..], &b""[..]),
        (format!("{ab} sleep 60;"), &input, b"ab"),
        // 空の出力は、上限に数えられないまま、いくらでも届く
        (
            format!(r#"{ab} my $e = "\x84\0\0\0\0" x 10000; put($e) while 1;"#),
            b"",
            b"ab",
        ),
        (
            format!(r#"{ab} while (1) {{ put("\x85\0\0\0\0"); nap(); }}"#),
            &input,
            b"ab",
        ),
        // 出力のフレームを、1 バイトずつ送る
        (
            format!(r#"{ab} put("\x84\0\0\1\0"); while (1) {{ put('x'); nap(); }}"#),
            b"",
            b"ab",
        ),
        // stdin を少しずつ読む
        (
            format!("{ab} while (1) {{ sysread($s, my $in, 100); nap(); }}"),
            &input,
            b"ab",
        ),
    ];
    thread::scope(|scope| {
        for (script, stdin, stdout) in cases {
            scope.spawn(move || {
                let outcome = timed_out(&script, |session| session.exec(request, stdin));
                outcome.assert_dead("timeout", "timeout_ms の 300 ミリ秒");
                assert_eq!(outcome.meta["error"]["code"], "timeout");
                assert_eq!(outcome.stdout, stdout, "{script}");
                assert!(outcome.meta["duration_ms"].as_u64().unwrap() >= LIMIT_MS);
            });
        }
    });
}

#[test]
fn file_operations_end_at_the_deadline_without_partial_content() {
    let outcome = timed_out("sleep 60;", |s| s.write_file(b"/a", &vec![0; 4 << 20]));
    outcome.assert_dead("timeout", "io_timeout_ms の 300 ミリ秒");
    let script = r#"sysread($s, my $read, 10); put("\x84\2\0\0\0ab"); sleep 60;"#;
    let outcome = timed_out(script, |s| s.read_file(b"/a", 10));
    outcome.assert_dead("timeout", "io_timeout_ms");
    assert_eq!(outcome.stdout, b"");
}

#[test]
fn waiting_after_the_reply_also_ends_at_the_deadline() {
    // 結果は届いたが、残りの stdin を読まない。結果は返し、VM は破棄する
    let script = r#"sysread($s, my $exec, 10); put("\x82\x0a\0\0\0{\"code\":3}"); sleep 60;"#;
    let request = json!({"command": ["a"], "timeout_ms": LIMIT_MS});
    let outcome = timed_out(script, |s| s.exec(&request, &vec![0; 4 << 20]));
    assert_eq!(outcome.meta["exit_code"], 3, "{outcome:?}");
    assert_eq!(outcome.meta["session_alive"], false);

    // 通信路を閉じたまま終わらない。終わり方を 1 秒待たずに、期限で戻る
    let outcome = timed_out("sysread($s, my $exec, 10); close($s); sleep 60;", |s| {
        s.exec(&request, b"")
    });
    outcome.assert_dead("engine_error", "通信路を閉じた");
    assert!(outcome.meta["duration_ms"].as_u64().unwrap() < 1000);
}

/// セッション全体の期限。perl の起動が遅れても、途中の呼び出しまでは間に合う長さにする。
const SESSION_MS: u64 = 2000;

/// `open` から数えて、`SESSION_MS` で終わることを確かめる。
fn session_timed_out(script: &str, call: impl FnOnce(&common::Session) -> Outcome) {
    let install = perl(&format!("opened(); {script}"));
    let config = json!({"session_timeout_ms": SESSION_MS});
    let library = install.load();
    let mut opened = None;
    // 呼び出しごとの期限は、どれも 60 秒
    let outcome = within(SESSION_MS, || {
        call(opened.insert(library.open(&config).ok().unwrap()))
    });
    outcome.assert_dead("timeout", "session_timeout_ms の 2000 ミリ秒");
    assert_eq!(outcome.meta["error"]["code"], "session_timeout");
    assert_eq!(children(), Vec::<i32>::new());
    let outcome = opened.unwrap().exec(&command(&["a"]), b"");
    outcome.assert_dead("session_closed", "session_timeout_ms の 2000");
    assert_eq!(outcome.meta["error"]["code"], "session_timeout");
}

#[test]
fn the_rest_of_the_session_limits_every_call() {
    thread::scope(|scope| {
        scope.spawn(|| session_timed_out("sleep 60;", |s| s.exec(&command(&["a"]), b"")));
        scope.spawn(|| session_timed_out("sleep 60;", |s| s.write_file(b"/a", b"x")));
        // 前の呼び出しで使った時間も数える
        let script = r#"sysread($s, my $exec, 60); select(undef, undef, undef, 0.2);
            put("\x82\x0a\0\0\0{\"code\":0}"); sleep 60;"#;
        scope.spawn(|| {
            session_timed_out(script, |s| {
                s.exec(&command(&["a"]), b"").assert_success();
                s.exec(&command(&["a"]), b"")
            });
        });
    });

    // open も含む
    let install = perl("sleep 60;");
    let library = install.load();
    let config = json!({"session_timeout_ms": LIMIT_MS});
    let outcome = within(LIMIT_MS, || library.open(&config).err().unwrap());
    outcome.assert_dead("timeout", "session_timeout_ms の 300");
    assert_eq!(outcome.meta["error"]["code"], "session_timeout");

    // 呼び出しの期限の方が短ければ、そちらになる
    let config = json!({"session_timeout_ms": 60_000});
    let session = perl("opened(); sleep 60;").load().open(&config);
    let request = json!({"command": ["a"], "timeout_ms": LIMIT_MS});
    let outcome = session.ok().unwrap().exec(&request, b"");
    outcome.assert_dead("timeout", "timeout_ms の 300 ミリ秒");
    assert_eq!(outcome.meta["error"]["code"], "timeout");
}

/// 呼び出しのない間に終わったワーカーを、次の呼び出しが回収し、理由を返す。
#[test]
fn a_worker_that_expired_is_reaped_and_explained() {
    let expired = |timeout: &str| {
        let body = format!(r#"{{"expired":{{"timeout":"{timeout}"}}}}"#);
        format!(r#"put(pack('CV', 0x83, {}) . '{body}');"#, body.len())
    };
    let config = json!({"session_timeout_ms": SESSION_MS});
    let default = json!({});
    let cases = [
        ("exit 5;", &default, "idle_timeout"),
        ("exit 4;", &default, "session_timeout"),
        ("exit 1;", &default, "worker_died"),
        // 終了コードが分からなくても、フレームで分かる
        (
            &format!("{} exit 1;", expired("idle")),
            &default,
            "idle_timeout",
        ),
        (
            &format!("{} exit 1;", expired("session")),
            &default,
            "session_timeout",
        ),
        // セッションの期限も過ぎていれば、先に起きた方
        ("exit 5;", &config, "idle_timeout"),
        // ワーカーが期限を守らなくても、使わせない
        ("sleep 60;", &config, "session_timeout"),
    ];
    let check = |script: &str, config: &Value, code: &str| {
        let install = perl(&format!("opened(); {script}"));
        let session = install.load().open(config).ok().unwrap();
        // 期限の指定があれば、それも過ぎるまで待つ
        let wait = config["session_timeout_ms"].as_u64().unwrap_or(LIMIT_MS);
        thread::sleep(Duration::from_millis(wait));
        assert_eq!(children().len(), 1, "回収されていない");
        let outcome = within(0, || session.exec(&command(&["a"]), b""));
        outcome.assert_dead("session_closed", "");
        assert_eq!(outcome.meta["error"]["code"], code, "{script}");
        assert_eq!(children(), Vec::<i32>::new());
        // 2 回目も同じ
        let outcome = session.read_file(b"/a", 1);
        outcome.assert_dead("session_closed", "");
        assert_eq!(outcome.meta["error"]["code"], code, "{script}");
    };
    thread::scope(|scope| {
        for (script, config, code) in cases {
            scope.spawn(move || check(script, config, code));
        }
    });
}

/// 要求を送ったのと同時に、ワーカーが待つのをやめた。要求は始まっていない。
#[test]
fn a_worker_that_expires_as_a_command_arrives_is_closed() {
    let install = perl("opened(); sysread($s, my $exec, 10); exit 5;");
    let session = install.load().open(&json!({})).ok().unwrap();
    let outcome = session.exec(&command(&["a"]), b"");
    outcome.assert_dead("session_closed", "idle_timeout_ms");
    assert_eq!(outcome.meta["error"]["code"], "idle_timeout");
}

#[test]
fn signals_and_unkillable_workers_do_not_block_the_caller() {
    run_c_program(&opened("exec sleep 30").0, "stuck-worker");
}

#[test]
fn the_output_limit_can_be_chosen() {
    // stdout と stderr に 3 バイトずつ送って終わる
    let script = r#"while (sysread($s, my $exec, 60)) {
        put("\x84\3\0\0\0abc\x85\3\0\0\0def\x84\0\0\0\0\x82\x0a\0\0\0{\"code\":0}");
        sleep 60;
    }"#;
    let exec = |limit: usize| {
        let install = perl(&format!("opened(); {script}"));
        let session = install.load().open(&json!({})).ok().unwrap();
        session.exec(&json!({"command": ["a"], "output_limit_bytes": limit}), b"")
    };
    let outcome = exec(6);
    assert_eq!(outcome.meta["exit_code"], 0, "{outcome:?}");
    for (limit, stdout, stderr) in [(5, "abc", "de"), (3, "abc", ""), (1, "a", "")] {
        let outcome = exec(limit);
        outcome.assert_dead("output_limit", &format!("の {limit} バイト"));
        assert_eq!(outcome.stdout, stdout.as_bytes());
        assert_eq!(outcome.stderr, stderr.as_bytes());
    }
}
