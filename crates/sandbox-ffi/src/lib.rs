//! PHP から FFI で使う C ABI。仕様は `PRD.md` §5.1。
//!
//! 呼び出し元 (PHP) のプロセスの中で動くため、次を守る。
//!
//! - プロセス全体で共有する状態を持たない。シグナルの設定も変えない
//! - panic を外に出さない。公開関数の処理は、全て [`guard`] の中で行う
//! - 開く fd には全て close-on-exec を付ける
//!
//! `include/` のヘッダーは、このファイルから `cargo run -p sandbox-headers` で生成する。`///` のコメントも
//! ヘッダーに入る。

mod images;
mod request;
mod result;
mod session;
mod worker;

use std::ffi::{CStr, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::{ptr, slice};

use result::{Outcome, Status};
use session::Session;

#[cfg(panic = "abort")]
compile_error!("panic = \"abort\" では、panic が PHP のプロセスごと落とす");

/// この ABI の版。関数、設定、結果のどれかの互換性がなくなる変更で上げる。
pub const SANDBOX_ABI_VERSION: u32 = 1;

/// 1 つの VM。
///
/// 複数のスレッドから同時に使ってはならない。別々のセッションは、同時に使える。
///
/// fork した子プロセスでは使えない。`sandbox_exec` は `invalid_request` を返し、`sandbox_close` は
/// 子プロセスの側の後始末だけをする。どちらも、親プロセスの VM には影響しない。
#[allow(non_camel_case_types)]
pub struct sandbox_session(Session);

/// 1 回の呼び出しの結果。
#[allow(non_camel_case_types)]
pub struct sandbox_result {
    meta: Vec<u8>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl sandbox_result {
    fn into_raw(outcome: Outcome) -> *mut Self {
        let mut result = Self {
            meta: outcome.meta(),
            stdout: outcome.stdout,
            stderr: outcome.stderr,
        };
        // 長さを見ずに文字列として読まれても、確保した範囲を越えさせない
        for bytes in [&mut result.meta, &mut result.stdout, &mut result.stderr] {
            bytes.push(0);
        }
        Box::into_raw(Box::new(result))
    }
}

/// panic を `None` にする。
fn guard<T>(f: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(f)).ok()
}

/// 結果を返す処理を動かす。panic は `engine_error` にする。
fn guard_result(f: impl FnOnce() -> Outcome) -> *mut sandbox_result {
    guard(|| sandbox_result::into_raw(f()))
        .unwrap_or_else(|| sandbox_result::into_raw(internal_error()))
}

/// VM を使う処理を動かす。途中で panic したら、VM との同期が分からないため破棄する。
fn guard_session(session: &mut Session, f: impl FnOnce(&mut Session) -> Outcome) -> Outcome {
    guard(|| f(session)).unwrap_or_else(|| {
        session.abandon("前の呼び出しで、.so の内部エラーが起きた");
        internal_error()
    })
}

fn internal_error() -> Outcome {
    Outcome::failure(Status::EngineError, ".so の内部エラー (panic)")
}

/// 呼び出し元のバイト列。長さが 0 なら、`data` は NULL でもよい。
///
/// # Safety
///
/// `data` が NULL でなければ、`len` バイトを `'a` の間読めること。
unsafe fn bytes<'a>(data: *const c_char, len: usize, name: &str) -> Result<&'a [u8], Outcome> {
    let invalid = |what| {
        Err(Outcome::failure(
            Status::InvalidRequest,
            format!("{name} {what}"),
        ))
    };
    match (data.is_null(), len) {
        (_, 0) => Ok(&[]),
        (true, _) => invalid("が NULL なのに、長さが 0 ではない"),
        (_, len) if len > isize::MAX as usize => invalid("の長さが正しくない"),
        // SAFETY: 呼び出し側が保証する。長さは上で確かめた
        _ => Ok(unsafe { slice::from_raw_parts(data.cast(), len) }),
    }
}

/// この `.so` の版。静的領域にあり、解放しない。
#[unsafe(no_mangle)]
pub extern "C" fn sandbox_version() -> *const c_char {
    const VERSION: &CStr =
        match CStr::from_bytes_with_nul(concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes()) {
            Ok(version) => version,
            Err(_) => panic!(),
        };
    VERSION.as_ptr()
}

/// この `.so` の `SANDBOX_ABI_VERSION`。呼び出し側が想定する値と違えば、他の関数を使わない。
#[unsafe(no_mangle)]
pub extern "C" fn sandbox_abi_version() -> u32 {
    SANDBOX_ABI_VERSION
}

/// ワーカーを起動し、VM が使えるようになるまで待つ。
///
/// `config_json` は JSON のオブジェクト。既定値だけなら `{}` を渡す。成功すると `status` は `ok` で、
/// `*out` にセッションが入る。失敗すると `*out` は NULL になる。`out` が NULL なら `invalid_request`。
///
/// | フィールド | 型 | 既定値 | 内容 |
/// | --- | --- | --- | --- |
/// | `memory_limit_mb` | 整数 | 128 | ゲストの RAM。64 から 2048 |
/// | `image` | 文字列か null | null | イメージの登録名。null なら既定のイメージ |
/// | `jit` | 真偽値 | false | `true` には、まだ対応していない |
///
/// 未知のフィールド、まだ対応していないフィールド (期限など)、範囲外の値は、無視せずに
/// `invalid_request` にする。同じ名前のフィールドが複数あれば、最後の物を使う。
///
/// イメージは、`.so` と同じディレクトリの `php-linux-images.json` に登録する。
///
/// ```json
/// {"default": "alpine", "images": {"alpine": "alpine.erofs", "python": "/srv/images/python.erofs"}}
/// ```
///
/// - `images` は、登録名とファイルのパス。相対パスは、設定ファイルのあるディレクトリから数える。`default` は、
///   `image` が null のときに使う登録名。どちらも必須で、他の項目は書けない
/// - 登録名は、英小文字、数字、`.`、`_`、`-` だけの 1 から 64 文字で、先頭は英小文字か数字
/// - 登録名の形でない `image` (パスや空の文字列) と、登録されていない名前は `invalid_request`
/// - 設定ファイルがないか正しくない、イメージを開けない、イメージが要件を満たさないときは `engine_error`
///
/// 成功したときは、指定したイメージで起動したことを確かめてあり、`user` が書き込める `/work` がある。
///
/// 戻り値は NULL にならない。`sandbox_result_free` で解放する。
///
/// # Safety
///
/// `config_json` は `config_len` バイトを読めること。`out` は NULL か、書き込めること。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sandbox_open(
    config_json: *const c_char,
    config_len: usize,
    out: *mut *mut sandbox_session,
) -> *mut sandbox_result {
    guard_result(|| {
        if out.is_null() {
            return Outcome::failure(Status::InvalidRequest, "out が NULL");
        }
        // SAFETY: 呼び出し側が保証する
        unsafe { out.write(ptr::null_mut()) };
        // SAFETY: 同上
        let config = unsafe { bytes(config_json, config_len, "config_json") }.and_then(|json| {
            request::open(json).map_err(|e| Outcome::failure(Status::InvalidRequest, e))
        });
        match config.and_then(|config| Session::open(&config)) {
            Ok((session, outcome)) => {
                let session = Box::into_raw(Box::new(sandbox_session(session)));
                // SAFETY: 同上
                unsafe { out.write(session) };
                outcome
            }
            Err(outcome) => outcome,
        }
    })
}

/// コマンドを実行し、終わるまで待つ。
///
/// `request_json` は JSON のオブジェクト。`stdin_data` は、`stdin_len` が 0 なら NULL でもよい。
/// `session` が NULL なら `invalid_request`。
///
/// | フィールド | 型 | 既定値 | 内容 |
/// | --- | --- | --- | --- |
/// | `command` | 文字列の配列 | 必須 | プログラムと引数。シェルは介さない。プログラムは空にできない |
/// | `env` | オブジェクト | `{}` | 値は文字列。名前は空にできず、`=` を含められない |
/// | `cwd` | 文字列 | `/work` | 空にできない |
/// | `user` | 文字列 | `user` | 名前か uid。1 から 64 バイト。既定の `user` は uid 1000 |
///
/// - `env` が空のときは、省略するか `{}` にする。`[]` は `invalid_request` になる
/// - 文字列は NUL を含められない。全体で 64 KiB 未満 (引数、`名前=値`、`cwd`、`user` の長さと、
///   それぞれの 3 バイト、固定の 13 バイトの合計が 65535 以下)
/// - 未知のフィールド、まだ対応していないフィールド (`timeout_ms` など)、範囲外の値は、無視せずに
///   `invalid_request` にする。同じ名前のフィールドが複数あれば、最後の物を使う
///
/// stdout と stderr の合計が 8 MiB を超えると、VM を破棄して `output_limit` を返す。時間の期限はまだない。
///
/// 戻り値は NULL にならない。`sandbox_result_free` で解放する。結果の `session_alive` が `false` なら
/// もう使えないため、`sandbox_close` を呼ぶ。
///
/// # Safety
///
/// `session` は NULL か、閉じていないセッションであること。`request_json` は `request_len` バイト、
/// `stdin_data` は `stdin_len` バイトを、この関数が戻るまで読めること。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sandbox_exec(
    session: *mut sandbox_session,
    request_json: *const c_char,
    request_len: usize,
    stdin_data: *const c_char,
    stdin_len: usize,
) -> *mut sandbox_result {
    // SAFETY: 呼び出し側が保証する
    let Some(sandbox_session(session)) = (unsafe { session.as_mut() }) else {
        return guard_result(|| Outcome::failure(Status::InvalidRequest, "session が NULL"));
    };
    guard_result(|| {
        // SAFETY: 同上
        let input = unsafe {
            bytes(request_json, request_len, "request_json")
                .and_then(|json| Ok((json, bytes(stdin_data, stdin_len, "stdin_data")?)))
        };
        let request = input.and_then(|(json, stdin)| match request::exec(json) {
            Ok(request) => Ok((request, stdin)),
            Err(message) => Err(Outcome::failure(Status::InvalidRequest, message)),
        });
        match request {
            Ok((request, stdin)) => guard_session(session, |session| session.exec(request, stdin)),
            Err(outcome) => outcome.alive(session.is_alive()),
        }
    })
}

/// VM を破棄する。ワーカーを終了させ、回収してから戻る。NULL なら何もしない。
///
/// 使えなくなったセッション (`session_alive` が `false`) にも必ず呼ぶ。戻った後の `session` は
/// 解放済みで、もう一度閉じることを含め、使ったときの動作は未定義。
///
/// # Safety
///
/// `session` は NULL か、閉じていないセッションであること。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sandbox_close(session: *mut sandbox_session) {
    if !session.is_null() {
        // SAFETY: sandbox_open が作った物で、二重には閉じないことを呼び出し側が保証する
        guard(|| drop(unsafe { Box::from_raw(session) }));
    }
}

/// `field` が指すバイト列を返す。`result` が NULL なら、空にする。
///
/// # Safety
///
/// `result` は NULL か、解放していない結果であること。`len` は NULL か、書き込めること。
unsafe fn field(
    result: *const sandbox_result,
    len: *mut usize,
    field: fn(&sandbox_result) -> &[u8],
) -> *const c_char {
    // SAFETY: 呼び出し側が保証する
    let bytes = unsafe { result.as_ref() }.map_or(&[0][..], field);
    if !len.is_null() {
        // SAFETY: 同上
        unsafe { len.write(bytes.len() - 1) }; // 終端の NUL を除く
    }
    bytes.as_ptr().cast()
}

/// 結果のメタデータ。UTF-8 の JSON で、長さを `*len` に書く。
///
/// ```json
/// {"status": "exited", "exit_code": 0, "signal": null, "duration_ms": 180, "session_alive": true, "error": null}
/// ```
///
/// `status` は `ok`、`exited`、`signaled`、`start_failed`、`file_error`、`timeout`、`output_limit`、
/// `session_closed`、`invalid_request`、`engine_error` のどれか。最初の 3 つ以外では、`error` が
/// `{"code": "...", "message": "..."}` になる。`code` は、細かい分類がなければ `status` と同じ値。
///
/// `error.message`、終了コード、シグナル、stdout、stderr は、ゲストが自由に決められる。信頼せず、表示や
/// ログの前にエスケープする。`error.message` は、約 512 KiB まで長くなりうる。
///
/// 返すポインタは NULL にならず、`sandbox_result_free` まで有効。`len` は NULL でもよい。
///
/// # Safety
///
/// `result` は NULL か、解放していない結果であること。`len` は NULL か、書き込めること。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sandbox_result_meta(
    result: *const sandbox_result,
    len: *mut usize,
) -> *const c_char {
    // SAFETY: 呼び出し側が保証する
    unsafe { field(result, len, |result| &result.meta) }
}

/// stdout のバイト列。途中に NUL を含みうるため、必ず `*len` を使う。
///
/// 返すポインタは NULL にならず、`sandbox_result_free` まで有効。`len` は NULL でもよい。
///
/// # Safety
///
/// `sandbox_result_meta` と同じ。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sandbox_result_stdout(
    result: *const sandbox_result,
    len: *mut usize,
) -> *const c_char {
    // SAFETY: 呼び出し側が保証する
    unsafe { field(result, len, |result| &result.stdout) }
}

/// stderr のバイト列。使い方は `sandbox_result_stdout` と同じ。
///
/// # Safety
///
/// `sandbox_result_meta` と同じ。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sandbox_result_stderr(
    result: *const sandbox_result,
    len: *mut usize,
) -> *const c_char {
    // SAFETY: 呼び出し側が保証する
    unsafe { field(result, len, |result| &result.stderr) }
}

/// 結果を解放する。NULL なら何もしない。
///
/// # Safety
///
/// `result` は NULL か、解放していない結果であること。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sandbox_result_free(result: *mut sandbox_result) {
    if !result.is_null() {
        // SAFETY: into_raw が作った物で、二重には解放しないことを呼び出し側が保証する
        guard(|| drop(unsafe { Box::from_raw(result) }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(result: *mut sandbox_result) -> String {
        let mut len = 0;
        // SAFETY: result は有効で、読み終えてから 1 度だけ解放する
        unsafe {
            let data = sandbox_result_meta(result, &mut len);
            let meta = slice::from_raw_parts(data.cast(), len).to_vec();
            sandbox_result_free(result);
            String::from_utf8(meta).unwrap()
        }
    }

    #[test]
    fn a_panic_becomes_an_engine_error() {
        let meta = text(guard_result(|| panic!("テスト")));
        assert!(meta.contains(r#""status":"engine_error""#), "{meta}");
        assert!(meta.contains(r#""session_alive":false"#), "{meta}");
    }

    #[test]
    fn a_panic_during_exec_closes_the_session() {
        let mut session = Session::closed("前の理由");
        let outcome = guard_session(&mut session, |_| panic!("テスト"));
        assert!(text(sandbox_result::into_raw(outcome)).contains(r#""status":"engine_error""#));
        let request = request::exec(br#"{"command": ["a"]}"#).unwrap();
        let meta = text(sandbox_result::into_raw(session.exec(request, b"")));
        assert!(meta.contains(r#""status":"session_closed""#), "{meta}");
        assert!(meta.contains("内部エラー"), "{meta}");
    }

    #[test]
    fn null_arguments_are_harmless() {
        let null = ptr::null_mut();
        // SAFETY: NULL と、有効な変数だけを渡す
        unsafe {
            sandbox_close(ptr::null_mut());
            sandbox_result_free(null);
            for get in [
                sandbox_result_meta,
                sandbox_result_stdout,
                sandbox_result_stderr,
            ] {
                let mut len = 1;
                assert_eq!(*get(null, &mut len), 0);
                assert_eq!(len, 0);
                assert!(!get(null, ptr::null_mut()).is_null());
            }
        }
    }
}
