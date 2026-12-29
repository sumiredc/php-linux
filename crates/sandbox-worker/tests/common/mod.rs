//! カーネルを別のスレッドで起動し、コンソール越しに操作する。

#![allow(dead_code, reason = "使わない物がテストごとに違う")]

use std::io::ErrorKind;
use std::os::fd::{AsFd, AsRawFd};
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use std::{fs, io, thread};

use sandbox_worker::session::{self, Command, Event, ExitStatus, Session};
use sandbox_worker::{Config, Exit, Handle, Vm, VsockStream};

/// 止まったときに、CI の期限を待たずに失敗させる
pub const TIMEOUT: Duration = Duration::from_secs(60);

pub const PROMPT: &str = "~ # ";

pub struct Machine {
    pub handle: Handle,
    /// 複数のスレッドから同じ VM に触れるように、Mutex に入れる
    result: Mutex<Receiver<(io::Result<Exit>, Duration)>>,
}

pub struct Finished {
    pub exit: Exit,
    pub console: String,
    /// VM のスレッドが使った CPU 時間
    pub cpu: Duration,
}

fn read(name: &str) -> Vec<u8> {
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../kernel/out");
    fs::read(out.join(name)).unwrap()
}

pub fn config(memory_mb: u32) -> Config {
    Config {
        memory_mb,
        cmdline: read("cmdline"),
        initrd: read("initrd"),
        image: None,
        jit: None,
    }
}

impl Machine {
    pub fn boot(config: Config) -> Self {
        let handle = Handle::new().unwrap();
        let (sender, result) = mpsc::channel();
        let shared = handle.clone();
        thread::spawn(move || {
            let exit = Vm::new(config, shared).and_then(Vm::run);
            let _ = sender.send((exit, thread_cpu_time()));
        });
        Self {
            handle,
            result: Mutex::new(result),
        }
    }

    pub fn console(&self) -> String {
        String::from_utf8_lossy(&self.handle.console_tail()).into_owned()
    }

    pub fn wait_for(&self, text: &str) {
        let start = Instant::now();
        while !self.console().contains(text) {
            assert!(
                start.elapsed() < TIMEOUT,
                "{text:?} が出ない:\n{}",
                self.console()
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// ゲストのサービスが待ち受けを始めるまで、繋ぎ直す。
    pub fn connect(&self, port: u32) -> VsockStream {
        let start = Instant::now();
        loop {
            let stream = self.handle.connect(port).unwrap();
            let error = loop {
                match stream.finish_connect() {
                    Ok(()) => return stream,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        assert!(start.elapsed() < TIMEOUT, "{}", self.console());
                        stream.wait(Some(TIMEOUT));
                    }
                    Err(error) => break error,
                }
            };
            assert_eq!(error.kind(), ErrorKind::ConnectionRefused, "{error}");
            assert!(start.elapsed() < TIMEOUT, "{}", self.console());
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// ゲストの root でコマンドを動かし、終わるまで待つ。
    pub fn run(&self, args: &[&str], stdin: &[u8]) -> Output {
        self.run_command(
            Command::new(args, [("LANG", "C")], "/", "root").unwrap(),
            stdin,
        )
    }

    pub fn run_command(&self, command: Command, stdin: &[u8]) -> Output {
        let mut session = Session::new(self.connect(session::PORT), command);
        drive(&mut session, stdin, Instant::now() + TIMEOUT)
            .unwrap_or_else(|| panic!("時間切れ:\n{}", self.console()))
    }

    pub fn finish(self) -> Finished {
        match self.result.lock().unwrap().recv_timeout(TIMEOUT) {
            Ok((exit, cpu)) => Finished {
                exit: exit.unwrap(),
                console: self.console(),
                cpu,
            },
            Err(RecvTimeoutError::Timeout) => {
                panic!("時間切れ ({TIMEOUT:?}):\n{}", self.console())
            }
            Err(RecvTimeoutError::Disconnected) => panic!("VM のスレッドが panic した"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum End {
    Exited(ExitStatus),
    StartFailed(String),
}

pub const SUCCESS: End = End::Exited(ExitStatus::Code(0));

pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub end: End,
}

impl Output {
    pub fn text(&self) -> (&str, &str, &End) {
        let text = |bytes| str::from_utf8(bytes).unwrap();
        (text(&self.stdout), text(&self.stderr), &self.end)
    }
}

/// `deadline` までに終われば、その結果を返す。
pub fn drive(session: &mut Session, mut stdin: &[u8], deadline: Instant) -> Option<Output> {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut ended = false;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        let mut blocked = false;
        let end = match session.poll().unwrap() {
            Some(Event::Stdout(data)) => {
                stdout.extend(data);
                None
            }
            Some(Event::Stderr(data)) => {
                stderr.extend(data);
                None
            }
            Some(Event::Exited(status)) => Some(End::Exited(status)),
            Some(Event::StartFailed(message)) => Some(End::StartFailed(message)),
            None => {
                blocked = true;
                None
            }
        };
        if let Some(end) = end {
            return Some(Output {
                stdout,
                stderr,
                end,
            });
        }
        if !stdin.is_empty() {
            let count = session.write_stdin(stdin);
            stdin = &stdin[count..];
            blocked &= count == 0;
        }
        if stdin.is_empty() && !ended {
            session.end_stdin();
            ended = true;
        }
        if blocked {
            wait(session, left);
        }
    }
}

/// #9 のワーカーと同じく、fd だけで待つ。
pub fn wait(session: &Session, timeout: Duration) {
    let mut fd = libc::pollfd {
        fd: session.as_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: fd は呼び出しの間有効
    unsafe { libc::poll(&mut fd, 1, timeout.as_millis() as i32 + 1) };
}

fn thread_cpu_time() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: time は書き込める
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) },
        0
    );
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}
