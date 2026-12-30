//! 決めた所で panic を起こし、どの公開関数からも外に出ないことを確かめる。テストのビルドだけに入る。
//!
//! 外に出ると、`extern "C"` の境界でプロセスごと落ちる。

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::panic::panic_any;
use std::path::PathBuf;
use std::process::{self, Command};
use std::{env, fs, ptr, slice};

use super::*;

thread_local! {
    /// panic を起こす所と、起こした回数
    static ARMED: Cell<Option<(&'static str, u32)>> = const { Cell::new(None) };
    static DIRECTORY: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// [`with`] が `name` を選んでいる間は、必ず panic する。
pub(crate) fn point(name: &str) {
    if let Some((armed, count)) = ARMED.get()
        && armed == name
    {
        ARMED.set(Some((armed, count + 1)));
        panic!("テスト: {name}");
    }
}

/// `.so` のあるディレクトリの代わり。
pub(crate) fn directory() -> Option<PathBuf> {
    DIRECTORY.with_borrow(Clone::clone)
}

/// `name` で panic を起こしながら、`f` を動かす。1 度も起きなければ失敗する。
#[track_caller]
fn with<T>(name: &'static str, f: impl FnOnce() -> T) -> T {
    ARMED.set(Some((name, 0)));
    let value = f();
    let (_, count) = ARMED.take().unwrap();
    assert_ne!(count, 0, "{name} を通らなかった");
    value
}

/// 開いた後は、切断されるまで何もしないワーカー。
struct Install(PathBuf);

impl Install {
    fn new() -> Self {
        // ワーカーが終わらなくなっても、CI の期限まで待たせずに失敗させる
        // SAFETY: 引数に条件はない
        unsafe { libc::alarm(120) };
        let dir = env::temp_dir().join(format!("php-linux-fault-{}", process::id()));
        // 別のプロセスで書く理由は、tests/common の write_worker と同じ
        let script = r#"mkdir "$1" && cd "$1" && : >image &&
            echo '{"default": "a", "images": {"a": "image"}}' >php-linux-images.json &&
            cat >php-linux-worker <<'END' && chmod 755 php-linux-worker
#!/bin/sh
printf 'phpl\004\000\000\000\201\000\000\000\000' >&3
exec cat <&3 >/dev/null
END"#;
        let status = Command::new("sh")
            .args(["-c", script, "sh"])
            .arg(&dir)
            .status()
            .unwrap();
        assert!(status.success());
        DIRECTORY.set(Some(dir.clone()));
        Self(dir)
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        DIRECTORY.set(None);
        // SAFETY: 引数に条件はない
        unsafe { libc::alarm(0) };
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// このスレッドが起動し、まだ回収されていないプロセス。
fn children() -> Vec<libc::pid_t> {
    fs::read_to_string("/proc/thread-self/children")
        .unwrap()
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect()
}

type Raw = *mut sandbox_session;
type Get = unsafe extern "C" fn(*const sandbox_result, *mut usize) -> *const c_char;

const OPEN: &str = r#"{"boot_timeout_ms": 60000}"#;

fn open(out: &mut Raw) -> *mut sandbox_result {
    // SAFETY: 渡すポインタは有効
    unsafe { sandbox_open(OPEN.as_ptr().cast(), OPEN.len(), out) }
}

fn opened() -> Raw {
    let mut session = ptr::null_mut();
    let meta = text(open(&mut session));
    assert!(meta.contains(r#""status":"ok""#), "{meta}");
    assert_eq!(children().len(), 1);
    session
}

fn exec(session: Raw) -> *mut sandbox_result {
    let json = r#"{"command": ["a"]}"#;
    // SAFETY: session は NULL か、閉じていない。他のポインタも有効
    unsafe { sandbox_exec(session, json.as_ptr().cast(), json.len(), ptr::null(), 0) }
}

fn write_file(session: Raw) -> *mut sandbox_result {
    // SAFETY: 同上
    unsafe { sandbox_write_file(session, c"/a".as_ptr(), 2, ptr::null(), 0) }
}

fn read_file(session: Raw) -> *mut sandbox_result {
    // SAFETY: 同上
    unsafe { sandbox_read_file(session, c"/a".as_ptr(), 2, 1) }
}

/// `*len` と、終端の NUL までを確かめてから写す。
fn read(result: *const sandbox_result, get: Get) -> Vec<u8> {
    let mut len = usize::MAX;
    // SAFETY: result は NULL か、解放していない結果
    unsafe {
        let data = get(result, &mut len);
        let bytes = slice::from_raw_parts(data.cast::<u8>(), len + 1);
        assert_eq!(bytes[len], 0);
        bytes[..len].to_vec()
    }
}

fn text(result: *mut sandbox_result) -> String {
    let meta = read(result, sandbox_result_meta);
    // SAFETY: 読み終えてから 1 度だけ解放する
    unsafe { sandbox_result_free(result) };
    String::from_utf8(meta).unwrap()
}

#[track_caller]
fn assert_internal_error(result: *mut sandbox_result) {
    assert_eq!(read(result, sandbox_result_stdout), b"");
    assert_eq!(read(result, sandbox_result_stderr), b"");
    assert_eq!(text(result), INTERNAL_ERROR.to_str().unwrap());
}

fn check_open() {
    // into_raw では、VM が起動した後に panic する
    for name in ["open", "into_raw"] {
        let mut session = ptr::dangling_mut();
        assert_internal_error(with(name, || open(&mut session)));
        assert!(session.is_null(), "{name}");
        assert_eq!(children().len(), 0, "{name}");
    }
}

fn check_call(call: fn(Raw) -> *mut sandbox_result) {
    // セッションに触る前
    assert_internal_error(with("into_raw", || call(ptr::null_mut())));

    // input では、引数の変換の途中で panic する
    for name in ["call", "input"] {
        let session = opened();
        assert_internal_error(with(name, || call(session)));
        assert_eq!(children().len(), 0, "{name}");
        let meta = text(call(session));
        assert!(meta.contains(r#""status":"session_closed""#), "{meta}");
        assert!(meta.contains("内部エラー"), "{meta}");
        // SAFETY: 1 度だけ閉じる
        unsafe { sandbox_close(session) };
    }
}

fn check_close() {
    let session = opened();
    // SAFETY: 1 度だけ閉じる
    with("close", || unsafe { sandbox_close(session) });
    assert_eq!(children().len(), 0);
}

fn check_get(get: Get) {
    let mut outcome = Outcome::ok();
    outcome.stdout = b"out".into();
    outcome.stderr = b"err".into();
    let result = sandbox_result::into_raw(outcome);
    assert_eq!(with("field", || read(result, get)), b"");
    // SAFETY: result は、まだ解放していない
    assert!(!with("field", || unsafe { get(result, ptr::null_mut()) }).is_null());
    // 結果は壊れず、もう一度読める
    assert_ne!(read(result, get), b"");
    text(result);
}

fn check_free() {
    let result = sandbox_result::into_raw(Outcome::ok());
    // SAFETY: 1 度だけ解放する
    with("free", || unsafe { sandbox_result_free(result) });
}

/// panic しうる公開関数の全て。
const CHECKS: [(&str, fn()); 9] = [
    ("sandbox_open", check_open),
    ("sandbox_exec", || check_call(exec)),
    ("sandbox_write_file", || check_call(write_file)),
    ("sandbox_read_file", || check_call(read_file)),
    ("sandbox_close", check_close),
    ("sandbox_result_meta", || check_get(sandbox_result_meta)),
    ("sandbox_result_stdout", || check_get(sandbox_result_stdout)),
    ("sandbox_result_stderr", || check_get(sandbox_result_stderr)),
    ("sandbox_result_free", check_free),
];
/// 定数を返すだけの公開関数
const CONSTANT: [&str; 2] = ["sandbox_version", "sandbox_abi_version"];

#[test]
fn no_public_function_lets_a_panic_out() {
    let _install = Install::new();
    for (name, check) in CHECKS {
        // プロセスごと落ちたときに、どの関数かが分かるようにする
        eprintln!("{name}");
        check();
    }
    a_panic_while_making_the_result_closes_the_session();
    destroying_a_worker_survives_a_panic();
}

/// 処理が終わり、結果を作るときの panic。結果は `session_alive` が `false` なので、VM も残さない。
fn a_panic_while_making_the_result_closes_the_session() {
    let session = opened();
    // 要求が正しくなければ、ワーカーの応答を待たずに結果を作る
    // SAFETY: session は、1 度だけ閉じる。長さは 0
    unsafe {
        let call = || sandbox_exec(session, ptr::null(), 0, ptr::null(), 0);
        assert_internal_error(with("into_raw", call));
        assert_eq!(children().len(), 0);
        sandbox_close(session);
    }
}

/// ワーカーを止める処理そのものの panic。SIGKILL も回収もできないが、通信路は閉じるため、ワーカーは自分で
/// 終わる。
fn destroying_a_worker_survives_a_panic() {
    let ends = |f: &dyn Fn(Raw)| {
        let session = opened();
        let [pid] = children()[..] else { panic!() };
        with("destroy", || f(session));
        // SAFETY: pid は、まだ回収していない自分の子
        assert_eq!(unsafe { libc::waitpid(pid, ptr::null_mut(), 0) }, pid);
    };
    // SAFETY: 1 度だけ閉じる
    ends(&|session| unsafe { sandbox_close(session) });
    // 処理の panic の後始末で、もう一度 panic する
    ends(&|session| {
        // SAFETY: 同上
        unsafe {
            let result = guard_result(|| guard_session(&mut (*session).0, |_| panic!("テスト")));
            assert_internal_error(result);
            sandbox_close(session);
        }
    });
}

/// 公開関数を足したら、[`CHECKS`] にも足させる。ヘッダーが `.so` の公開関数と一致することは、tests/abi.rs が
/// 確かめる。
#[test]
fn every_public_function_is_checked() {
    let declared: BTreeSet<_> = include_str!("../include/php_linux_sandbox.ffi.h")
        .lines()
        .filter_map(|line| line.split_once('(')?.0.rsplit([' ', '*']).next())
        .collect();
    let checked = CHECKS.iter().map(|(name, _)| *name).chain(CONSTANT);
    assert_eq!(declared, checked.collect());
}

#[test]
fn a_panic_payload_may_panic_when_dropped() {
    /// 破棄すると、残りの回数だけ、次の物を中身にして panic する
    struct Bomb(u32);
    impl Drop for Bomb {
        fn drop(&mut self) {
            if self.0 > 0 {
                panic_any(Bomb(self.0 - 1));
            }
        }
    }
    // guard から出た物を破棄すると、テストの仕組みの中で panic して止まる
    let escaped = catch_unwind(|| guard(|| panic_any(Bomb(2)))).map_err(mem::forget);
    assert_eq!(escaped, Ok(None::<()>));
}

#[test]
fn the_fixed_result_matches_the_format() {
    let outcome = Outcome::failure(Status::EngineError, ".so の内部エラー (panic)");
    assert_eq!(outcome.meta(), INTERNAL_ERROR.to_bytes());
}
