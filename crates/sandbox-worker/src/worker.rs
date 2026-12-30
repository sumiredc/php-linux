//! `php-linux-worker` の本体。`.so` の要求を受けて、VM を 1 つ動かす。
//!
//! `.so` との決まりは [`sandbox_proto`] にある。
//!
//! # スレッド
//!
//! - メインスレッド: VM。`Open` を待ち、イメージを検査し、メモリを確保してからカーネルを動かす
//! - `control`: 通信路。切断、VM の停止、ゲストの出力を 1 つの `poll` で待つ。ゲストが何をして
//!   いても動き続け、切断されたらプロセスごと終了する
//!
//! - `deadline`: セッションの期限。他のスレッドが何をしていても、過ぎたらプロセスごと終了する
//!
//! どれもカーネルを動かす前に作り、後からは増やさない。rlimit をかけた後は増やせない。
//!
//! どのスレッドも、[`terminate`] でプロセス全体を直ちに終わらせられる。他のスレッドの終了は
//! 待たない。
//!
//! # 権限
//!
//! 起動した側を信頼せず、引き継いだ fd などは [`prepare`] で手放す。メモリの確保、rlimit、seccomp の
//! 順番は [`run_vm`] で決める。どれかに失敗したら、VM を動かさない。
//!
//! # ファイル
//!
//! ワーカーが開くファイルは `/dev/null` だけ。イメージは、`.so` が読み取り専用で開いた fd を受け取り、検査だけを
//! ここで行う。使えないイメージは [`Failure::Engine`](sandbox_proto::Failure::Engine) で伝える。
//!
//! # 出力
//!
//! ワーカーの stdout と stderr には、ゲストが決められる物を書かない。コンソールとパニックの
//! 文言は、[`Failure::Engine`](sandbox_proto::Failure::Engine) にだけ入れる。

mod control;
mod deadline;
mod files;
pub(crate) mod isolation;
pub(crate) mod seccomp;
mod setup;

use std::fs::File;
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};
use std::{io, mem, panic, ptr, thread};

use sandbox_proto::{IMAGE_FD, Open, WORKER_FD, exit_status};

use crate::block::Image;
use crate::event::Event;
use crate::handle::Handle;
use crate::jit::JitSettings;
use crate::log::log;
use crate::vm::{Config, Exit, Halt, Vm};
use control::Control;
use deadline::{UNOPENED, Watchdog};
use isolation::MemoryBudget;

/// VM が止まったことを、`control` に伝える。
struct VmEnd {
    /// 止まった理由。ゲストが作れる文字列を含む
    reason: OnceLock<String>,
    event: Event,
}

/// 通信路が切れるか、VM が止まるまで動かし、プロセスを終了する。
pub fn run(cmdline: &[u8], initrd: &[u8]) -> ! {
    run_with(cmdline, initrd, UNOPENED)
}

/// `unopened` は、`Open` が届くまでの期限。テストだけが、短い値を渡す
fn run_with(cmdline: &[u8], initrd: &[u8], unopened: Duration) -> ! {
    let started = Instant::now();
    exit_on_panic();
    unblock_signals();
    let (socket, image, handle, end) = match prepare() {
        Ok(prepared) => prepared,
        Err(error) => {
            log(&format!("php-linux-worker を起動できない: {error}\n"));
            terminate(exit_status::SETUP);
        }
    };

    let socket = Arc::new(socket);
    let watchdog = Watchdog::start(socket.clone(), started, unopened).expect("スレッドを作れない");
    let (start, open) = mpsc::channel();
    let mut control = Control::new(socket, watchdog, handle.clone(), end.clone(), start);
    thread::Builder::new()
        .name("control".into())
        .spawn(move || terminate(control.run()))
        .expect("スレッドを作れない");

    // 分解して受け取り、渡し忘れた設定を未使用の警告で見つける
    let Open {
        memory_limit_mb: memory_mb,
        jit,
        session_timeout_ms,
        idle_timeout_ms: _,
    } = open.recv().expect("control はプロセスの終了まで残る");
    let reason = match Image::new(image) {
        Ok(image) => {
            let config = Config {
                memory_mb,
                cmdline: cmdline.to_vec(),
                initrd: initrd.to_vec(),
                image: Some(image),
                jit: jit.then(JitSettings::default),
            };
            match run_vm(config, handle, Duration::from_millis(session_timeout_ms)) {
                Ok(exit) => describe(exit),
                Err(error) => format!("VM を動かせない: {error}"),
            }
        }
        Err(error) => error.to_string(),
    };
    let _ = end.reason.set(reason); // 書くのはここだけ
    end.event.set();
    // 理由を伝えて終了するのは control に任せる
    loop {
        thread::park();
    }
}

/// VM を作り、このプロセスの権限を絞ってから動かす。順番を変えない。
fn run_vm(config: Config, handle: Handle, session: Duration) -> io::Result<Exit> {
    let budget = MemoryBudget::new(config.memory_mb, config.jit.is_some());
    // 1. メモリを確保する。タスクのスタックと、JIT のコード領域 (PRD §5.4) もここに入る。rlimit の後では memfd の
    //    大きさを決められず、seccomp の後では、メモリの権限を変えられない
    let vm = Vm::new(config, handle)?;
    // 2. rlimit。seccomp の後では、prlimit を呼べない
    isolation::limit_resources(&budget, session)?;
    // 3. seccomp を全スレッドに適用する。スレッドは、作り終えるだけでなく、動き始めていること。control は、
    //    ここまでに要求を受け取っている。deadline は、作ったときに確かめてある
    seccomp::apply().map_err(|error| {
        io::Error::new(error.kind(), format!("seccomp を適用できない: {error}"))
    })?;
    vm.run()
}

/// 起動した側から引き継いだシグナルマスクを空にする。SIGSEGV が止められていると、ゲストの trap を
/// 処理できずに異常終了する。スレッドはマスクを引き継ぐため、作る前に呼ぶ。
fn unblock_signals() {
    // SAFETY: mask は sigemptyset が初期化する。引数が正しいため、どちらも失敗しない
    unsafe {
        let mut mask = mem::zeroed();
        libc::sigemptyset(&mut mask);
        libc::pthread_sigmask(libc::SIG_SETMASK, &mask, ptr::null_mut());
    }
}

fn prepare() -> io::Result<(OwnedFd, File, Handle, Arc<VmEnd>)> {
    isolation::share_heap()?;
    isolation::detach(IMAGE_FD)?;
    // 渡されていない番号を自分で使ってしまわないように、他の fd を開く前に引き取る
    let socket = inherited_socket(WORKER_FD)?;
    let image = inherited_image(IMAGE_FD)?;
    // ここまでの失敗は、呼び出し側が stderr に書ける
    isolation::discard_standard_streams()?;
    let end = VmEnd {
        reason: OnceLock::new(),
        event: Event::new()?,
    };
    Ok((socket, image, Handle::new()?, Arc::new(end)))
}

const _: () = assert!(WORKER_FD < IMAGE_FD);

/// 起動時に渡された fd を引き取る。
fn inherited_socket(fd: i32) -> io::Result<OwnedFd> {
    let option = |name| {
        let mut value = 0;
        let mut len = mem::size_of_val(&value) as libc::socklen_t;
        // SAFETY: value と len は書き込める。fd が開いていなければエラーになるだけ
        let result = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                name,
                (&raw mut value).cast(),
                &mut len,
            )
        };
        if result == 0 {
            Ok(value)
        } else {
            Err(io::Error::last_os_error())
        }
    };
    let kind = option(libc::SO_DOMAIN).and_then(|domain| Ok((domain, option(libc::SO_TYPE)?)));
    match kind {
        // SAFETY: 開いていることを確かめた。このプロセスで他に使う者はいない
        Ok((libc::AF_UNIX, libc::SOCK_STREAM)) => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
        Ok(_) => Err(io::Error::other(format!(
            "fd {fd} が Unix ストリームソケットではない"
        ))),
        Err(error) => Err(io::Error::other(format!(
            "fd {fd} をソケットとして使えない: {error}"
        ))),
    }
}

/// 起動時に渡されたイメージを引き取る。中身は [`Image::new`] で検査する。
fn inherited_image(fd: i32) -> io::Result<File> {
    // SAFETY: fd が開いていなければエラーになるだけ
    match unsafe { libc::fcntl(fd, libc::F_GETFL) } {
        -1 => Err(io::Error::other(format!(
            "fd {fd} をイメージとして使えない: {}",
            io::Error::last_os_error()
        ))),
        // SAFETY: 開いていることを確かめた。このプロセスで他に使う者はいない
        flags if flags & libc::O_ACCMODE == libc::O_RDONLY => {
            Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
        }
        _ => Err(io::Error::other(format!(
            "fd {fd} のイメージが、読み取り専用で開かれていない"
        ))),
    }
}

fn describe(exit: Exit) -> String {
    match exit {
        Exit::Halt(Halt::PowerOff) => "ゲストが電源を切った".into(),
        Exit::Halt(Halt::Halt) => "ゲストが停止した".into(),
        Exit::Halt(Halt::Restart) => "ゲストが再起動しようとした".into(),
        Exit::Panic(text) => format!("カーネルパニック: {text}"),
        Exit::Trap(trap) => format!("カーネルのコードが trap した: {trap:?}"),
        Exit::TooManyTasks => "ゲストのプロセスとスレッドの数が、上限を超えた".into(),
        Exit::Violation(text) => format!("カーネルがホストとの決まりを破った: {text}"),
    }
}

/// panic したら、巻き戻さずにプロセスを終了する。1 つのスレッドだけが消えて、残りが動き続ける
/// ことを防ぐ。
///
/// 文言はゲストの値を含みうるため、場所だけを書く。
fn exit_on_panic() {
    panic::set_hook(Box::new(|info| {
        if let Some(location) = info.location() {
            log(&format!("php-linux-worker が panic した: {location}\n"));
        }
        terminate(exit_status::PANIC);
    }));
}

/// プロセス全体を直ちに終わらせる。後始末の処理は動かさない。
fn terminate(status: i32) -> ! {
    // SAFETY: 引数に条件はない
    unsafe { libc::_exit(status) }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, ExitStatus, Stdio};
    use std::time::{Duration, Instant};
    use std::{env, io, thread};

    use sandbox_proto::{IMAGE_FD, Message, Open, Request, WORKER_FD, exit_status, preamble};

    use super::seccomp::tests::alone;

    const CHILD: &str = "PHP_LINUX_TEST_PANIC_CHILD";

    /// 自分をもう一度起動し、メインではないスレッドで panic させる。
    #[test]
    fn panic_ends_the_whole_process() {
        if env::var_os(CHILD).is_some() {
            super::exit_on_panic();
            thread::spawn(|| panic!("from the guest"));
            thread::sleep(Duration::from_secs(60));
            return;
        }
        let run = |stderr| {
            let mut command = Command::new(env::current_exe().unwrap());
            command
                .args(["--exact", "--nocapture"])
                .arg("worker::tests::panic_ends_the_whole_process")
                .env(CHILD, "1")
                .stdout(Stdio::null())
                .stderr(stderr)
                .output()
                .unwrap()
        };
        let output = run(Stdio::piped());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(exit_status::PANIC), "{stderr}");
        assert!(stderr.contains("worker.rs:"), "{stderr}");
        assert!(!stderr.contains("guest"), "{stderr}");

        // stderr が詰まっていても終わる。reader は閉じずに、読まない
        let (_reader, mut writer) = io::pipe().unwrap();
        fill(&mut writer);
        let output = run(writer.into());
        assert_eq!(output.status.code(), Some(exit_status::PANIC));
    }

    fn fill(pipe: &mut io::PipeWriter) {
        // SAFETY: pipe は開いている
        let size = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETPIPE_SZ) };
        pipe.write_all(&vec![0; size as usize]).unwrap();
    }

    /// 通信路がつながったまま `Open` が届かなければ、起動からの期限で終わる。途中まで届いても延びない。
    #[test]
    fn a_worker_that_is_never_opened_ends() {
        const LIMIT: Duration = Duration::from_millis(300);
        if !alone("worker::tests::a_worker_that_is_never_opened_ends") {
            return;
        }
        let mut opening = preamble().to_vec();
        let greeting = opening.len();
        Request::Open(Open {
            memory_limit_mb: 128,
            session_timeout_ms: 600_000,
            idle_timeout_ms: 600_000,
            jit: false,
        })
        .encode(&mut opening)
        .unwrap();
        for sent in [0, 1, greeting, opening.len() - 1] {
            let (mut socket, theirs) = UnixStream::pair().unwrap();
            socket.write_all(&opening[..sent]).unwrap();
            let start = Instant::now();
            let status = run_worker(&theirs, LIMIT);
            let elapsed = start.elapsed();
            let expected = Some(exit_status::SESSION_TIMEOUT);
            assert_eq!(status.code(), expected, "{sent}: {status}");
            assert!(elapsed >= LIMIT, "{sent}: {elapsed:?}");
        }
    }

    /// fork した子を、`socket` につないだワーカーにする。[`alone`] の中で呼ぶ。
    ///
    /// `unopened` を過ぎても終わらなければ、SIGALRM で止まる。
    fn run_worker(socket: &UnixStream, unopened: Duration) -> ExitStatus {
        let image = File::open("/dev/null").unwrap();
        // SAFETY: 子は戻らず、親のテストの続きを動かさない。環境変数を変えるとき、子には他のスレッドがない。
        // wstatus は書き込める
        unsafe {
            let pid = libc::fork();
            assert!(pid >= 0, "{}", io::Error::last_os_error());
            if pid == 0 {
                libc::alarm(10);
                // 並べ替えるときに上書きしないように、先に大きい番号に移す
                let fds = [
                    (socket.as_raw_fd(), WORKER_FD),
                    (image.as_raw_fd(), IMAGE_FD),
                ]
                .map(|(fd, target)| (libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10), target));
                for (fd, target) in fds {
                    if libc::dup2(fd, target) != target {
                        libc::_exit(exit_status::SETUP);
                    }
                }
                libc::clearenv();
                super::run_with(b"", b"", unopened);
            }
            let mut wstatus = 0;
            assert_eq!(libc::waitpid(pid, &mut wstatus, 0), pid);
            ExitStatus::from_raw(wstatus)
        }
    }
}
