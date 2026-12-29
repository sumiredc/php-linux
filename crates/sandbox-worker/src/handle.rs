use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::event::Event;
use crate::jit::{JitCalls, JitStats};
use crate::vsock::Vsock;

const CONSOLE_TAIL: usize = 64 * 1024;

/// カーネルの割り込み番号 (`arch/wasm/include/asm/irq.h`)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Irq {
    Console = 1,
    Vsock = 6,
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
    /// 待機中の VM を起こす
    wake: Event,
    console: Mutex<Console>,
    vsock: Mutex<Vsock>,
    tasks: AtomicUsize,
    peak_tasks: AtomicUsize,
    jit_calls: JitCounters,
    jit_stats: Mutex<JitStats>,
}

/// [`JitCalls`] の各項目
#[derive(Default)]
pub(crate) struct JitCounters {
    pub(crate) run: AtomicU64,
    pub(crate) set_pgd: AtomicU64,
    pub(crate) flush_all: AtomicU64,
    pub(crate) flush_range: AtomicU64,
}

struct Console {
    input: VecDeque<u8>,
    output: Tail,
}

impl Handle {
    pub fn new() -> io::Result<Self> {
        Ok(Self(Arc::new(Shared {
            irqs: AtomicU32::new(0),
            wake: Event::new()?,
            console: Mutex::new(Console {
                input: VecDeque::new(),
                output: Tail::new(CONSOLE_TAIL),
            }),
            vsock: Mutex::new(Vsock::new()),
            tasks: AtomicUsize::new(0),
            peak_tasks: AtomicUsize::new(0),
            jit_calls: JitCounters::default(),
            jit_stats: Mutex::default(),
        })))
    }

    /// カーネルに割り込みを知らせる。待機中なら起こす。
    ///
    /// 計算中のゲストには、次にカーネルが時計を読むとき (数ミリ秒ごと) に届く。
    pub fn raise_irq(&self, irq: Irq) {
        self.0.irqs.fetch_or(1 << irq as u32, Ordering::Release);
        self.0.wake.set();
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

    /// JIT を使う VM が、差し替えた関数を通った回数。使わない VM では増えない。
    pub fn jit_calls(&self) -> JitCalls {
        let calls = &self.0.jit_calls;
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        JitCalls {
            run: load(&calls.run),
            set_pgd: load(&calls.set_pgd),
            flush_all: load(&calls.flush_all),
            flush_range: load(&calls.flush_range),
        }
    }

    pub(crate) fn count_jit(&self, counter: impl FnOnce(&JitCounters) -> &AtomicU64) {
        counter(&self.0.jit_calls).fetch_add(1, Ordering::Relaxed);
    }

    /// JIT を使う VM の、命令の数など。kwemu が動いている間の分は、まだ入っていない。使わない VM では増えない。
    pub fn jit_stats(&self) -> JitStats {
        *self.0.jit_stats.lock().unwrap()
    }

    pub(crate) fn set_jit_stats(&self, stats: JitStats) {
        *self.0.jit_stats.lock().unwrap() = stats;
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
        // 割り込みを取り出す前に下ろす。逆だと、その間に届いた知らせを消してしまう
        if self.0.wake.wait(timeout) {
            self.0.wake.clear();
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

    pub(crate) fn vsock(&self) -> MutexGuard<'_, Vsock> {
        self.0.vsock.lock().unwrap()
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
