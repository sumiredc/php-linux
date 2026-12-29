//! カーネルを別のスレッドで起動し、コンソール越しに操作する。

#![allow(dead_code, reason = "使わない物がテストごとに違う")]

use std::io::ErrorKind;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use std::{fs, io, thread};

use sandbox_worker::{Config, Exit, Handle, Vm, VsockStream};

/// 止まったときに、CI の期限を待たずに失敗させる
pub const TIMEOUT: Duration = Duration::from_secs(60);

pub const PROMPT: &str = "~ # ";

pub struct Machine {
    pub handle: Handle,
    result: Receiver<(io::Result<Exit>, Duration)>,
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
        jit: false,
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
        Self { handle, result }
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

    pub fn finish(self) -> Finished {
        match self.result.recv_timeout(TIMEOUT) {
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
