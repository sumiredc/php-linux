use std::io;
use std::ops::Range;

use corosensei::stack::StackPointer;
use corosensei::{Coroutine, CoroutineResult, Yielder};

use crate::mapping::Mapping;
use crate::memory::Memory;
use crate::trap::{self, Context, Runtime, Trap};

/// 溢れを検出する領域。C と Rust のコードは 4 KiB ごとにスタックへ触れるが、libc には保証がない
/// ため、libc のどのフレームよりも大きく取る。ページサイズの倍数でもある (最大 64 KiB)。
const GUARD_SIZE: usize = 64 * 1024;

/// ホスト関数のために残しておく大きさ。[`host_functions!`](crate::host_functions) が検査する。
pub(crate) const HOST_RESERVE: usize = 64 * 1024;

/// ガードページ付きのスタック。
pub struct Stack(Mapping);

impl Stack {
    /// `size` は変換後の C が使える大きさで、64 KiB 単位に切り上げる。
    /// この他に、ホスト関数用の 64 KiB とガードを確保する。
    pub fn new(size: usize) -> io::Result<Self> {
        if size > isize::MAX as usize - 3 * GUARD_SIZE {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let len = Self::mapped_len(size);
        let mapping = Mapping::reserve(len)?;
        mapping.allow(GUARD_SIZE, len - GUARD_SIZE)?;
        Ok(Self(mapping))
    }

    /// [`new`](Self::new) が確保する、ガードとホスト関数用の分も含めた大きさ
    pub(crate) const fn mapped_len(size: usize) -> usize {
        let size = if size == 0 { 1 } else { size };
        GUARD_SIZE + size.next_multiple_of(GUARD_SIZE) + HOST_RESERVE
    }

    pub(crate) fn guard(&self) -> Range<usize> {
        let start = self.0.range().start;
        start..start + GUARD_SIZE
    }

    /// ガードを除いた範囲
    pub(crate) fn usable(&self) -> Range<usize> {
        self.guard().end..self.0.range().end
    }
}

// SAFETY: base と limit はページ境界にあり (大きさは 64 KiB の倍数)、必要な 16 バイト境界を満たす。
// 下端にガードがあり、使える大きさは 64 KiB 以上
unsafe impl corosensei::stack::Stack for Stack {
    fn base(&self) -> StackPointer {
        StackPointer::new(self.0.range().end).unwrap()
    }

    fn limit(&self) -> StackPointer {
        StackPointer::new(self.0.range().start).unwrap()
    }
}

type RawYielder<Y> = Yielder<(), Result<Y, Trap>>;

/// 専用のスタックで動く処理。[`Runtime::resume`] で動かす。
pub struct Task<Y: 'static> {
    coroutine: Coroutine<(), Result<Y, Trap>, Result<(), Trap>, Stack>,
    context: Context,
}

/// [`Runtime::resume`] から戻った理由
#[derive(Debug, PartialEq, Eq)]
pub enum Step<Y> {
    /// 自分から中断した。もう一度 resume すると続きから動く
    Yield(Y),
    /// 最後まで動いた
    Done,
    /// trap した。スタックの中身は捨てられていて、再開できない
    Trap(Trap),
}

/// Task の中から呼び出し元へ制御を戻す。
pub struct Suspender<'a, Y: 'static>(&'a RawYielder<Y>);

impl<Y> Suspender<'_, Y> {
    /// resume の呼び出し元に `value` を渡して中断し、次に resume されたら戻る。
    /// この Suspender を受け取った Task の中でだけ呼べる。
    pub fn suspend(&self, value: Y) {
        self.0.suspend(Ok(value));
    }
}

impl<Y: 'static> Task<Y> {
    /// `body` の中の panic は、プロセスを abort させる。
    ///
    /// # Safety
    ///
    /// trap したときと、中断したまま Task を破棄したときは、スタックの中身をデストラクターを
    /// 動かさずに捨てる (longjmp と同じ)。そのため:
    /// - trap か中断が起こりうる所では、デストラクターが動くことを前提にする値 (ロック、借用など)
    ///   をスタックに置かず、malloc や stdio など libc の処理の途中でもないこと。
    /// - `body` から呼ぶ C が Rust を呼び返すときは、
    ///   [`host_functions!`](crate::host_functions) で定義した関数だけを呼ぶこと。
    /// - ホスト関数は、ゲストから来たポインタの範囲を、アクセス違反に頼らず自分で検査すること。
    pub unsafe fn new<F>(stack: Stack, body: F) -> Self
    where
        F: FnOnce(&Suspender<'_, Y>) + 'static,
    {
        let guard = stack.guard();
        let coroutine = Coroutine::with_stack(stack, |yielder: &RawYielder<Y>, ()| {
            trap::set_escape((&raw const *yielder).cast(), escape::<Y>);
            body(&Suspender(yielder));
            Ok(())
        });
        let context = Context::new(coroutine.trap_handler(), guard);
        Self { coroutine, context }
    }
}

/// `wasm_rt_trap` から、動いている Task を抜ける。
///
/// # Safety
///
/// `yielder` は、今動いている `Task<Y>` の物であること。
unsafe fn escape<Y: 'static>(yielder: *const (), trap: Trap) {
    // SAFETY: 呼び出し側の条件による
    unsafe { &*yielder.cast::<RawYielder<Y>>() }.suspend(Err(trap));
}

impl<Y: 'static> Drop for Task<Y> {
    fn drop(&mut self) {
        // corosensei に任せると、C のフレームを巻き戻そうとして panic する
        if self.coroutine.started() && !self.coroutine.done() {
            // SAFETY: Task::new の条件により、スタックの中身を捨ててよい
            unsafe { self.coroutine.force_reset() };
        }
    }
}

impl Runtime {
    /// `task` を、中断、終了、trap のどれかまで動かす。
    ///
    /// `memory` は、範囲外アクセスかどうかの判定に使う。`task` が使う物を渡す。違う物を渡すと、
    /// 範囲外アクセスはワーカーの不具合とみなされ、プロセスが異常終了する。
    ///
    /// # Panics
    ///
    /// 終了か trap した `task` を渡したとき。
    pub fn resume<Y: 'static>(&self, task: &mut Task<Y>, memory: &Memory) -> Step<Y> {
        assert!(!task.coroutine.done(), "終了した Task は再開できない");
        let (result, context) = task
            .context
            .enter(memory.reservation(), || task.coroutine.resume(()));
        task.context = context;
        match result {
            CoroutineResult::Yield(Ok(value)) => Step::Yield(value),
            CoroutineResult::Yield(Err(trap)) => {
                // SAFETY: Task::new の条件により、スタックの中身を捨ててよい
                unsafe { task.coroutine.force_reset() };
                Step::Trap(trap)
            }
            CoroutineResult::Return(Ok(())) => Step::Done,
            CoroutineResult::Return(Err(trap)) => Step::Trap(trap),
        }
    }
}
