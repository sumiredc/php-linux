//! `php-linux-worker` の本体。`.so` の要求を受けて、VM を 1 つ動かす。
//!
//! `.so` との決まりは [`sandbox_proto`] にある。
//!
//! # スレッド
//!
//! - メインスレッド: VM。`Open` を待ち、メモリを確保してからカーネルを動かす
//! - `control`: 通信路。切断、VM の停止、ゲストの出力を 1 つの `poll` で待つ。ゲストが何をして
//!   いても動き続け、切断されたらプロセスごと終了する
//!
//! どちらもカーネルを動かす前に作り、後からは増やさない。期限の監視 (#23) もここに足す。
//! rlimit と seccomp (#19、#20) は、`Vm::new` と `Vm::run` の間で適用する。
//!
//! どのスレッドも、[`terminate`] でプロセス全体を直ちに終わらせられる。他のスレッドの終了は
//! 待たない。
//!
//! # 出力
//!
//! ワーカーの stdout と stderr には、ゲストが決められる物を書かない。コンソールとパニックの
//! 文言は、[`Failure::Engine`](sandbox_proto::Failure::Engine) にだけ入れる。

mod control;

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, OnceLock, mpsc};
use std::{io, mem, panic, thread};

use sandbox_proto::{WORKER_FD, exit_status};

use crate::event::Event;
use crate::handle::Handle;
use crate::vm::{Config, Exit, Halt, Vm};
use control::Control;

/// VM が止まったことを、`control` に伝える。
struct VmEnd {
    /// 止まった理由。ゲストが作れる文字列を含む
    reason: OnceLock<String>,
    event: Event,
}

/// 通信路が切れるか、VM が止まるまで動かし、プロセスを終了する。
pub fn run(cmdline: &[u8], initrd: &[u8]) -> ! {
    exit_on_panic();
    let (socket, handle, end) = match prepare() {
        Ok(prepared) => prepared,
        Err(error) => {
            log(&format!("php-linux-worker を起動できない: {error}\n"));
            terminate(exit_status::SETUP);
        }
    };

    let (start, memory_mb) = mpsc::channel();
    let mut control = Control::new(socket, handle.clone(), end.clone(), start);
    thread::Builder::new()
        .name("control".into())
        .spawn(move || terminate(control.run()))
        .expect("スレッドを作れない");

    let config = Config {
        memory_mb: memory_mb.recv().expect("control はプロセスの終了まで残る"),
        cmdline: cmdline.to_vec(),
        initrd: initrd.to_vec(),
        // イメージは #14 で受け取る。それまでは root の基本シェルで動く
        image: None,
    };
    let reason = match Vm::new(config, handle).and_then(Vm::run) {
        Ok(exit) => describe(exit),
        Err(error) => format!("VM を動かせない: {error}"),
    };
    let _ = end.reason.set(reason); // 書くのはここだけ
    end.event.set();
    // 理由を伝えて終了するのは control に任せる
    loop {
        thread::park();
    }
}

fn prepare() -> io::Result<(OwnedFd, Handle, Arc<VmEnd>)> {
    let socket = inherited_socket(WORKER_FD)?;
    let end = VmEnd {
        reason: OnceLock::new(),
        event: Event::new()?,
    };
    Ok((socket, Handle::new()?, Arc::new(end)))
}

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

fn describe(exit: Exit) -> String {
    match exit {
        Exit::Halt(Halt::PowerOff) => "ゲストが電源を切った".into(),
        Exit::Halt(Halt::Halt) => "ゲストが停止した".into(),
        Exit::Halt(Halt::Restart) => "ゲストが再起動しようとした".into(),
        Exit::Panic(text) => format!("カーネルパニック: {text}"),
        Exit::Trap(trap) => format!("カーネルのコードが trap した: {trap:?}"),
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

/// stderr に短い文を書く。読まれないパイプなどで、すぐに書けなければ諦める。
fn log(text: &str) {
    let mut fd = libc::pollfd {
        fd: io::stderr().as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: fd と text は、呼び出しの間は有効。書ける状態のパイプは、PIPE_BUF (4096) 以下の
    // 書き込みを待たせない
    unsafe {
        if libc::poll(&mut fd, 1, 0) == 1 && fd.revents & libc::POLLOUT != 0 {
            libc::write(fd.fd, text.as_ptr().cast(), text.len().min(libc::PIPE_BUF));
        }
    }
}

/// プロセス全体を直ちに終わらせる。後始末の処理は動かさない。
fn terminate(status: i32) -> ! {
    // SAFETY: 引数に条件はない
    unsafe { libc::_exit(status) }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};
    use std::time::Duration;
    use std::{env, io, thread};

    use sandbox_proto::exit_status;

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
        use std::io::Write;
        use std::os::fd::AsRawFd;
        // SAFETY: pipe は開いている
        let size = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETPIPE_SZ) };
        pipe.write_all(&vec![0; size as usize]).unwrap();
    }
}
