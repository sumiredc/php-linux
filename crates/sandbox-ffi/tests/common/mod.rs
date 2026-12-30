//! ビルドした `.so` を、PHP と同じように読み込んで使う。
//!
//! 先に `cargo build -p sandbox-ffi` を実行しておく (`cargo test` は `.so` を所定の場所に置かない)。

// 使う物が、テストのファイルごとに違う
#![allow(dead_code)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use std::{fs, io, process, ptr, slice};

use serde_json::{Value, json};

pub const LIBRARY: &str = "libphp_linux_sandbox.so";
pub const WORKER: &str = "php-linux-worker";
pub const IMAGES: &str = "php-linux-images.json";

/// 取得した基本イメージ。
pub fn alpine() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../images/out/alpine.erofs")
}

/// ビルドした `.so` と、ワーカーがあるディレクトリ。
pub fn build_dir() -> PathBuf {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).with_file_name(profile);
    assert!(
        dir.join(LIBRARY).exists(),
        "{LIBRARY} がない。先に cargo build -p sandbox-ffi を実行する"
    );
    dir
}

type Open = unsafe extern "C" fn(*const c_char, usize, *mut *mut c_void) -> *mut c_void;
type Exec =
    unsafe extern "C" fn(*mut c_void, *const c_char, usize, *const c_char, usize) -> *mut c_void;
type WriteFile = Exec;
type ReadFile = unsafe extern "C" fn(*mut c_void, *const c_char, usize, usize) -> *mut c_void;
type Field = unsafe extern "C" fn(*const c_void, *mut usize) -> *const c_char;
type Free = unsafe extern "C" fn(*mut c_void);

#[derive(Clone, Copy)]
pub struct Library {
    open: Open,
    exec: Exec,
    write_file: WriteFile,
    read_file: ReadFile,
    close: Free,
    fields: [Field; 3],
    free: Free,
}

pub struct Session {
    library: Library,
    raw: *mut c_void,
}

#[derive(Debug)]
pub struct Outcome {
    pub meta: Value,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Library {
    pub fn load(path: &Path) -> Self {
        let path = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: 読み込んだ物は閉じない。型は php_linux_sandbox.h に合わせてある
        unsafe {
            let handle = libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            assert!(!handle.is_null(), "{:?}", CStr::from_ptr(libc::dlerror()));
            let symbol = |name: &CStr| {
                let symbol = libc::dlsym(handle, name.as_ptr());
                assert!(!symbol.is_null(), "{name:?}");
                symbol
            };
            let field = |name| std::mem::transmute::<*mut c_void, Field>(symbol(name));
            Self {
                open: std::mem::transmute::<*mut c_void, Open>(symbol(c"sandbox_open")),
                exec: std::mem::transmute::<*mut c_void, Exec>(symbol(c"sandbox_exec")),
                write_file: std::mem::transmute::<*mut c_void, WriteFile>(symbol(
                    c"sandbox_write_file",
                )),
                read_file: std::mem::transmute::<*mut c_void, ReadFile>(symbol(
                    c"sandbox_read_file",
                )),
                close: std::mem::transmute::<*mut c_void, Free>(symbol(c"sandbox_close")),
                fields: [
                    field(c"sandbox_result_meta"),
                    field(c"sandbox_result_stdout"),
                    field(c"sandbox_result_stderr"),
                ],
                free: std::mem::transmute::<*mut c_void, Free>(symbol(c"sandbox_result_free")),
            }
        }
    }

    /// 期限は、指定しなければ [`patient`] で延ばす。
    pub fn open(self, config: &Value) -> Result<Session, Outcome> {
        let config = patient(config, &["boot_timeout_ms", "io_timeout_ms"]);
        // 失敗したら NULL に書き換えられることも確かめる
        let mut raw = ptr::dangling_mut();
        // SAFETY: 渡すポインタは有効
        let outcome = unsafe {
            let result = (self.open)(config.as_ptr().cast(), config.len(), &mut raw);
            self.take(result)
        };
        let ok = outcome.meta["status"] == "ok";
        assert_eq!(ok, !raw.is_null(), "{outcome:?}");
        assert_eq!(ok, outcome.meta["session_alive"], "{outcome:?}");
        if ok {
            Ok(Session { library: self, raw })
        } else {
            Err(outcome)
        }
    }

    /// 失敗するはずの `open` の、`status` と文言を返す。
    pub fn open_error(self) -> (String, String) {
        self.open_error_with(&json!({}))
    }

    /// ワーカーが残っていないことも確かめる。
    pub fn open_error_with(self, config: &Value) -> (String, String) {
        let outcome = self.open(config).err().expect("open が成功した");
        assert_eq!(children(), Vec::<i32>::new());
        outcome.error()
    }

    unsafe fn take(self, result: *mut c_void) -> Outcome {
        assert!(!result.is_null());
        // SAFETY: result は有効で、写し終えてから 1 度だけ解放する
        unsafe {
            let [meta, stdout, stderr] = self.fields.map(|field| {
                let mut len = 0;
                let data = field(result, &mut len);
                slice::from_raw_parts(data.cast(), len).to_vec()
            });
            (self.free)(result);
            Outcome {
                meta: serde_json::from_slice(&meta).unwrap(),
                stdout,
                stderr,
            }
        }
    }
}

impl Session {
    /// 期限は、指定しなければ [`patient`] で延ばす。
    pub fn exec(&self, request: &Value, stdin: &[u8]) -> Outcome {
        let request = patient(request, &["timeout_ms"]);
        // SAFETY: 渡すポインタは有効
        unsafe {
            let result = (self.library.exec)(
                self.raw,
                request.as_ptr().cast(),
                request.len(),
                stdin.as_ptr().cast(),
                stdin.len(),
            );
            self.library.take(result)
        }
    }

    pub fn write_file(&self, path: &[u8], data: &[u8]) -> Outcome {
        // SAFETY: 渡すポインタは有効
        unsafe {
            let result = (self.library.write_file)(
                self.raw,
                path.as_ptr().cast(),
                path.len(),
                data.as_ptr().cast(),
                data.len(),
            );
            self.library.take(result)
        }
    }

    pub fn read_file(&self, path: &[u8], max_bytes: usize) -> Outcome {
        // SAFETY: 渡すポインタは有効
        unsafe {
            let result =
                (self.library.read_file)(self.raw, path.as_ptr().cast(), path.len(), max_bytes);
            self.library.take(result)
        }
    }

    /// 既定のユーザーと作業ディレクトリで、シェルのスクリプトを実行する。
    pub fn sh(&self, script: &str, stdin: &[u8]) -> Outcome {
        self.exec(&command(&["sh", "-c", script]), stdin)
    }

    pub fn root_sh(&self, script: &str) -> Outcome {
        self.exec(
            &json!({"command": ["sh", "-c", script], "user": "root"}),
            b"",
        )
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: 1 度だけ閉じる
        unsafe { (self.library.close)(self.raw) }
    }
}

impl Outcome {
    pub fn status(&self) -> &str {
        self.meta["status"].as_str().unwrap()
    }

    pub fn error(&self) -> (String, String) {
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        (
            text(&self.meta["status"]),
            text(&self.meta["error"]["message"]),
        )
    }

    #[track_caller]
    pub fn assert_success(&self) {
        assert_eq!(self.meta["exit_code"], 0, "{self:?}");
        assert_eq!(self.meta["session_alive"], true, "{self:?}");
    }

    #[track_caller]
    pub fn assert_ok(&self) {
        assert_eq!(self.status(), "ok", "{}", self.meta);
        assert_eq!(self.meta["session_alive"], true);
    }

    #[track_caller]
    pub fn assert_file_error(&self, code: &str) {
        assert_eq!(self.status(), "file_error", "{}", self.meta);
        assert_eq!(self.meta["error"]["code"], code, "{}", self.meta);
        assert_eq!(self.meta["session_alive"], true);
        assert!(self.stdout.is_empty() && self.stderr.is_empty());
    }

    #[track_caller]
    pub fn assert_dead(&self, status: &str, expected: &str) {
        let (actual, message) = self.error();
        assert_eq!(actual, status, "{message}");
        assert!(message.contains(expected), "{message}");
        assert_eq!(self.meta["session_alive"], false);
    }
}

/// 期限の `names` のうち、指定されていない物を 60 秒にする。期限を調べないテストが、遅いランナーで失敗しない
/// ようにするため。既定値は、`request.rs` のテストと `program.c` が使う。
fn patient(fields: &Value, names: &[&str]) -> String {
    let mut fields = fields.clone();
    for name in names {
        let fields = fields.as_object_mut().unwrap();
        fields.entry(*name).or_insert(json!(60_000));
    }
    fields.to_string()
}

pub fn command(command: &[&str]) -> Value {
    json!({"command": command})
}

/// 期限の `limit_ms` より前に戻らず、過ぎたらすぐに戻ることを確かめる。2 秒は、`.so` がワーカーの終了を
/// 待つ時間の上限でもある。
#[track_caller]
pub fn within<T>(limit_ms: u64, f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let value = f();
    let took = start.elapsed();
    let limit = Duration::from_millis(limit_ms);
    assert!(
        (limit..limit + Duration::from_secs(2)).contains(&took),
        "期限 {limit:?} に対して {took:?}"
    );
    eprintln!("期限 {limit:?} の {:?} 後に戻った", took - limit);
    value
}

/// このスレッドが起動し、まだ回収されていないプロセス。テストごとにスレッドが違うため、
/// 同時に動く他のテストの物は入らない。
pub fn children() -> Vec<i32> {
    fs::read_to_string("/proc/thread-self/children")
        .unwrap()
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect()
}

/// ワーカーが 1 つだけ動いていることを確かめ、その PID を返す。
pub fn only_child() -> i32 {
    match children()[..] {
        [pid] => pid,
        ref pids => panic!("{pids:?}"),
    }
}

/// PHP や拡張が開いた物の代わりに、close-on-exec のない、ファイルとソケットの fd を開く。
/// 大きい番号も使う。
pub fn leak_descriptors(file: &Path) -> Vec<OwnedFd> {
    fs::write(file, "").unwrap();
    let file = fs::File::open(file).unwrap();
    let socket = UnixStream::pair().unwrap().0;
    [
        (file.as_raw_fd(), 5),
        (socket.as_raw_fd(), 100),
        (file.as_raw_fd(), 900),
    ]
    .map(|(fd, least)| {
        // SAFETY: fd は開いている。できた fd は、他に持つ者がいない
        unsafe {
            let copy = libc::fcntl(fd, libc::F_DUPFD, least);
            assert!(copy >= least, "{}", io::Error::last_os_error());
            OwnedFd::from_raw_fd(copy)
        }
    })
    .into()
}

/// `.so` の写しを置いたディレクトリ。ワーカーとイメージは、テストが置く。
pub struct Install(pub PathBuf);

impl Install {
    pub fn new() -> Self {
        // open などが戻らなくなっても、CI の期限まで待たせずに失敗させる
        // SAFETY: 引数に条件はない
        unsafe { libc::alarm(120) };
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("{}-{}", process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        fs::create_dir(&dir).unwrap();
        // 写さずにリンクすると、同じファイルとみなされ、先に読み込んだ場所が使われる
        fs::copy(build_dir().join(LIBRARY), dir.join(LIBRARY)).unwrap();
        fs::write(dir.join("image"), "偽のイメージ").unwrap();
        let install = Self(dir);
        install.write_images(&json!({"default": "alpine", "images": {"alpine": "image"}}));
        install
    }

    /// 本物のワーカーと、`alpine` という名前の基本イメージを置く。
    pub fn real() -> Self {
        let install = Self::new();
        // このプロセスで書くと、write_worker と同じ理由で、実行に失敗することがある
        fs::hard_link(build_dir().join(WORKER), install.path(WORKER)).unwrap();
        install.write_images(&json!({"default": "alpine", "images": {"alpine": alpine()}}));
        install
    }

    pub fn write_images(&self, registry: &Value) {
        fs::write(self.path(IMAGES), registry.to_string()).unwrap();
    }

    /// シェルスクリプトをワーカーにする。
    pub fn with_script(script: &str) -> Self {
        let install = Self::new();
        install.write_worker(&format!("#!/bin/sh\n{script}\n"), "755");
        install
    }

    /// 別のプロセスで書く。このプロセスで書くと、同時に fork した他のテストの子が書き込み用の fd を
    /// 引き継ぎ、実行が ETXTBSY で失敗することがある。
    pub fn write_worker(&self, text: &str, mode: &str) {
        let script = r#"printf %s "$1" >"$2" && chmod "$3" "$2""#;
        let status = Command::new("sh")
            .args(["-c", script, "sh", text])
            .arg(self.path(WORKER))
            .arg(mode)
            .status()
            .unwrap();
        assert!(status.success());
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub fn load(&self) -> Library {
        Library::load(&self.path(LIBRARY))
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `program.c` を、公開するヘッダーでコンパイルし、`dir` の `.so` を使って動かす。
///
/// `SANDBOX_TEST_CC_ARGS` (空白区切り) は、`cc` に足す引数。ASan で作った `.so` は、実行ファイルの側に
/// ASan のランタイムがないと読み込めない (`ci/memory.sh`)。
pub fn run_c_program(dir: &Path, mode: &str) -> String {
    let source = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/program.c");
    let program = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{}-{mode}", process::id()));
    let cc_args = std::env::var("SANDBOX_TEST_CC_ARGS").unwrap_or_default();
    let status = Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Wpedantic", "-Werror"])
        .args(["-I", concat!(env!("CARGO_MANIFEST_DIR"), "/include")])
        .arg(source)
        .arg(dir.join(LIBRARY))
        .arg(format!("-Wl,-rpath,{}", dir.display()))
        .arg("-pthread")
        .args(cc_args.split_whitespace())
        .arg("-o")
        .arg(&program)
        .status()
        .unwrap();
    assert!(status.success());
    let output = Command::new(&program).arg(mode).output().unwrap();
    fs::remove_file(&program).unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}
