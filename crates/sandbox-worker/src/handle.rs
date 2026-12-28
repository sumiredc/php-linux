use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::ptr;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const CONSOLE_TAIL: usize = 64 * 1024;

/// カーネルの割り込み番号 (`arch/wasm/include/asm/irq.h`)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Irq {
    Console = 1,
}

/// 動いている VM に、別のスレッドから触るための物。複製は同じ VM を指す。
///
/// 1 つの VM ごとに 1 つ作る。デバイスが別のスレッドと受け渡す状態も `Shared` に置き、
/// 渡した後に [`raise_irq`](Self::raise_irq) を呼ぶと、VM のスレッドが待機中でも取りに来る。
#[derive(Clone)]
pub struct Handle(Arc<Shared>);

struct Shared {
    /// まだカーネルに渡していない割り込み。カーネルは割り込みのワードをアトミックに
    /// 扱わないため、別のスレッドからは直接書かず、VM のスレッドが移す
    irqs: AtomicU32,
    /// 待機中の VM を起こす eventfd
    wake: File,
    console: Mutex<Console>,
    tasks: AtomicUsize,
    peak_tasks: AtomicUsize,
}

struct Console {
    input: VecDeque<u8>,
    output: Tail,
}

impl Handle {
    pub fn new() -> io::Result<Self> {
        // SAFETY: 引数に条件はない
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(Arc::new(Shared {
            irqs: AtomicU32::new(0),
            // SAFETY: 今作った fd で、他に持つ者はいない
            wake: unsafe { File::from_raw_fd(fd) },
            console: Mutex::new(Console {
                input: VecDeque::new(),
                output: Tail::new(CONSOLE_TAIL),
            }),
            tasks: AtomicUsize::new(0),
            peak_tasks: AtomicUsize::new(0),
        })))
    }

    /// カーネルに割り込みを知らせる。待機中なら起こす。
    ///
    /// 計算中のゲストには、次にカーネルが時計を読むとき (数ミリ秒ごと) に届く。
    pub fn raise_irq(&self, irq: Irq) {
        self.0.irqs.fetch_or(1 << irq as u32, Ordering::Release);
        // 失敗するのは、書いた回数が上限に達していて、既に起きる状態のときだけ
        let _ = (&self.0.wake).write(&1_u64.to_ne_bytes());
    }

    /// カーネルのコンソールに入力する。
    pub fn console_input(&self, bytes: &[u8]) {
        self.console().input.extend(bytes);
        self.raise_irq(Irq::Console);
    }

    /// カーネルのコンソール出力の末尾 (最大 64 KiB)。ゲストが自由に作れる、信頼できない値。
    pub fn console_tail(&self) -> Vec<u8> {
        self.console().output.to_vec()
    }

    /// 今あるカーネルのタスクの数。それぞれがホスト側のスタックを 1 本持つ。
    pub fn tasks(&self) -> usize {
        self.0.tasks.load(Ordering::Relaxed)
    }

    /// [`tasks`](Self::tasks) の、これまでの最大
    pub fn peak_tasks(&self) -> usize {
        self.0.peak_tasks.load(Ordering::Relaxed)
    }

    pub(crate) fn set_tasks(&self, count: usize) {
        self.0.tasks.store(count, Ordering::Relaxed);
        self.0.peak_tasks.fetch_max(count, Ordering::Relaxed);
    }

    /// まだ渡していない割り込みのビットを取り出す。
    pub(crate) fn take_irqs(&self) -> u32 {
        // カーネルが時計を読むたびに呼ばれるため、普段は書き込まない
        if self.0.irqs.load(Ordering::Relaxed) == 0 {
            return 0;
        }
        self.0.irqs.swap(0, Ordering::Acquire)
    }

    /// 割り込みが届くか、`timeout` が経つまで待つ。`None` なら期限はない。
    /// 何もなくても戻ることがある。戻ったら [`take_irqs`](Self::take_irqs) を呼び直す。
    pub(crate) fn wait(&self, timeout: Option<Duration>) {
        let timeout = timeout.map(|timeout| libc::timespec {
            tv_sec: timeout.as_secs().try_into().unwrap_or(libc::time_t::MAX),
            tv_nsec: timeout.subsec_nanos().into(),
        });
        let mut fd = libc::pollfd {
            fd: self.0.wake.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout = timeout.as_ref().map_or(ptr::null(), ptr::from_ref);
        // SAFETY: どのポインタも、呼び出しの間は有効。シグナルマスクは変えない
        if unsafe { libc::ppoll(&mut fd, 1, timeout, ptr::null()) } < 0 {
            let error = io::Error::last_os_error();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted, "ppoll: {error}");
        }
        // 割り込みを取り出す前に空にする。逆だと、その間に届いた知らせを消してしまう
        if fd.revents != 0 {
            let _ = (&self.0.wake).read(&mut [0; 8]);
        }
    }

    pub(crate) fn queued_input(&self) -> usize {
        self.console().input.len()
    }

    pub(crate) fn take_input(&self, max: usize) -> Vec<u8> {
        let input = &mut self.console().input;
        let count = input.len().min(max);
        input.drain(..count).collect()
    }

    pub(crate) fn push_output(&self, bytes: &[u8]) {
        self.console().output.push(bytes);
    }

    fn console(&self) -> MutexGuard<'_, Console> {
        self.0.console.lock().unwrap()
    }
}

/// 書かれた物の、末尾の一定量だけを残す。
pub(crate) struct Tail {
    bytes: VecDeque<u8>,
    limit: usize,
}

impl Tail {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            limit,
        }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        let bytes = &bytes[bytes.len().saturating_sub(self.limit)..];
        let excess = (self.bytes.len() + bytes.len()).saturating_sub(self.limit);
        self.bytes.drain(..excess);
        self.bytes.extend(bytes);
    }

    pub(crate) fn to_vec(&self) -> Vec<u8> {
        self.bytes.iter().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Instant;

    use super::*;

    #[test]
    fn tail_keeps_the_last_bytes() {
        let mut tail = Tail::new(4);
        tail.push(b"ab");
        assert_eq!(tail.to_vec(), b"ab");
        tail.push(b"cde");
        assert_eq!(tail.to_vec(), b"bcde");
        tail.push(b"0123456789");
        assert_eq!(tail.to_vec(), b"6789");
        tail.push(b"");
        assert_eq!(tail.to_vec(), b"6789");
    }

    #[test]
    fn wait_ends_by_time_or_irq() {
        let handle = Handle::new().unwrap();
        let start = Instant::now();
        handle.wait(Some(Duration::from_millis(20)));
        assert!(start.elapsed() >= Duration::from_millis(20));
        assert_eq!(handle.take_irqs(), 0);

        // 待つ前に届いた物も、待っている間に届いた物も逃さない
        handle.raise_irq(Irq::Console);
        handle.wait(None);
        assert_eq!(handle.take_irqs(), 1 << 1);
        let other = handle.clone();
        let thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            other.raise_irq(Irq::Console);
        });
        handle.wait(None);
        // 起きるのは割り込みを置いた後なので、必ず取り出せる
        assert_eq!(handle.take_irqs(), 1 << 1);
        thread.join().unwrap();

        // 知らせは 1 回で消える
        let start = Instant::now();
        handle.wait(Some(Duration::from_millis(20)));
        assert!(start.elapsed() >= Duration::from_millis(20));
    }
}
