use std::cell::Cell;
use std::ffi::{c_int, c_void};
use std::marker::PhantomData;
use std::ops::Range;
use std::sync::atomic::{Ordering, compiler_fence};
use std::{io, mem, process, ptr};

use corosensei::trap::{CoroutineTrapHandler, TrapHandlerRegs};

use crate::log::log;
use crate::task::{HOST_RESERVE, Stack};

/// VM を続行できなくなった理由。値は `wasm_rt_trap_t` と同じ。
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trap {
    OutOfBounds = 1,
    IntegerOverflow = 2,
    DivideByZero = 3,
    InvalidConversion = 4,
    Unreachable = 5,
    CallIndirect = 6,
    StackExhausted = 7,
}

impl Trap {
    fn from_code(code: u32) -> Option<Self> {
        Some(match code {
            1 => Self::OutOfBounds,
            2 => Self::IntegerOverflow,
            3 => Self::DivideByZero,
            4 => Self::InvalidConversion,
            5 => Self::Unreachable,
            6 => Self::CallIndirect,
            7 => Self::StackExhausted,
            _ => return None,
        })
    }
}

/// `wasm_rt_trap` から Task を抜ける方法。Task の本体が動き始めるときに決まる
#[derive(Clone, Copy)]
struct Escape {
    yielder: *const (),
    function: unsafe fn(*const (), Trap),
}

/// 範囲。`Range` は Copy ではないため
#[derive(Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
}

impl Span {
    fn contains(self, address: usize) -> bool {
        (self.start..self.end).contains(&address)
    }
}

impl From<Range<usize>> for Span {
    fn from(Range { start, end }: Range<usize>) -> Self {
        Self { start, end }
    }
}

/// 動いている Task について、trap の処理に必要な情報
#[derive(Clone, Copy)]
pub(crate) struct Context {
    handler: CoroutineTrapHandler<Result<(), Trap>>,
    guard: Span,
    memory: Span,
    escape: Option<Escape>,
    /// ホスト関数の中にいる。この間の trap はワーカーの不具合とみなす
    in_host: bool,
}

thread_local! {
    // シグナルハンドラーから読む。実行ファイルの中の、const で初期化してデストラクターのない
    // TLS なので、確保も初回の処理も起きない
    static CURRENT: Cell<Option<Context>> = const { Cell::new(None) };
    static INITIALIZED: Cell<bool> = const { Cell::new(false) };
}

impl Context {
    pub(crate) fn new(
        handler: CoroutineTrapHandler<Result<(), Trap>>,
        guard: Range<usize>,
    ) -> Self {
        Self {
            handler,
            guard: guard.into(),
            memory: (0..0).into(),
            escape: None,
            in_host: false,
        }
    }

    /// 自分を「動いている Task」にして `run` を呼ぶ。`run` の間に更新された自分も返す。
    pub(crate) fn enter<R>(mut self, memory: Range<usize>, run: impl FnOnce() -> R) -> (R, Self) {
        self.memory = memory.into();
        let outer = CURRENT.replace(Some(self));
        let result = run();
        let context = CURRENT.replace(outer).expect("入れ子は内側から順に戻る");
        (result, context)
    }
}

/// 動いている Task の本体が、最初に 1 回呼ぶ。
pub(crate) fn set_escape(yielder: *const (), function: unsafe fn(*const (), Trap)) {
    let mut context = CURRENT.get().expect("Task の中で呼ばれる");
    context.escape = Some(Escape { yielder, function });
    CURRENT.set(Some(context));
}

/// ホスト関数に入る。スタックの残りが足りなければ trap する。入る前の状態を返す。
#[inline(always)]
pub(crate) fn enter_host() -> bool {
    let marker = 0_u8;
    let position = &raw const marker as usize;
    match CURRENT.get() {
        Some(context) if position.saturating_sub(context.guard.end) < HOST_RESERVE => {
            raise(Trap::StackExhausted)
        }
        Some(context) => {
            set_in_host(true);
            context.in_host
        }
        None => false,
    }
}

/// `outer` は [`enter_host`] が返した値
pub(crate) fn leave_host(outer: bool) {
    set_in_host(outer);
}

/// ホスト関数から C に入る。入る前の状態を返す。
pub(crate) fn enter_c() -> bool {
    let outer = CURRENT.get().is_some_and(|context| context.in_host);
    set_in_host(false);
    outer
}

/// `outer` は [`enter_c`] が返した値
pub(crate) fn leave_c(outer: bool) {
    set_in_host(outer);
}

fn set_in_host(in_host: bool) {
    // シグナルハンドラーが読むため、前後のメモリアクセスと順番を入れ替えさせない
    compiler_fence(Ordering::SeqCst);
    if let Some(context) = CURRENT.get() {
        CURRENT.set(Some(Context { in_host, ..context }));
    }
    compiler_fence(Ordering::SeqCst);
}

/// trap を処理する準備。Task を動かすスレッドごとに 1 つ作る。
///
/// SIGSEGV のハンドラーはプロセス全体に設定し、破棄しても外さない。
pub struct Runtime {
    /// 溢れたスタックの上ではハンドラーを動かせないため、専用のスタックを使う
    _signal_stack: Stack,
    previous: libc::stack_t,
    /// sigaltstack はスレッドごとの設定なので、別のスレッドへ移せないようにする
    _not_send: PhantomData<*mut ()>,
}

impl Runtime {
    pub fn new() -> io::Result<Self> {
        if INITIALIZED.get() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "このスレッドの Runtime は既にある",
            ));
        }
        // カーネルが積むレジスターの退避領域 (AVX-512、AMX、SVE で 10 KiB 前後) より十分に大きい
        let signal_stack = Stack::new(64 * 1024)?;
        let usable = signal_stack.usable();
        let stack = libc::stack_t {
            ss_sp: usable.start as *mut c_void,
            ss_flags: 0,
            ss_size: usable.len(),
        };
        // SAFETY: stack_t は整数とポインタだけで、全て 0 でも正しい
        let mut previous: libc::stack_t = unsafe { mem::zeroed() };
        // SAFETY: signal_stack は、Drop で元の設定に戻すまで生きている
        if unsafe { libc::sigaltstack(&stack, &mut previous) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // 以後の失敗では、Drop が sigaltstack を元に戻す
        INITIALIZED.set(true);
        let runtime = Self {
            _signal_stack: signal_stack,
            previous,
            _not_send: PhantomData,
        };

        // SAFETY: sigaction は、全て 0 でも正しい (sa_mask は空になる)
        let mut action: libc::sigaction = unsafe { mem::zeroed() };
        action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        action.sa_sigaction = on_segv as *const () as usize;
        // SAFETY: on_segv は SA_SIGINFO の形の関数で、非同期シグナル安全な処理だけを行う
        if unsafe { libc::sigaction(libc::SIGSEGV, &action, ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(runtime)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: new で得た元の設定。!Send なので、同じスレッドで動く
        unsafe { libc::sigaltstack(&self.previous, ptr::null_mut()) };
        INITIALIZED.set(false);
    }
}

#[unsafe(no_mangle)]
extern "C" fn wasm_rt_is_initialized() -> bool {
    INITIALIZED.get()
}

/// 変換後の C が呼ぶ。Rust からは、代わりに `host_functions!` の本体で `Err` を返す。
#[unsafe(no_mangle)]
extern "C" fn wasm_rt_trap(code: u32) -> ! {
    match Trap::from_code(code) {
        Some(trap) => raise(trap),
        None => {
            log(&format!("trap の値が不正: {code}\n"));
            process::abort()
        }
    }
}

/// 動いている Task を捨てて、resume の呼び出し元に戻る。
///
/// Task の外では戻る先がなく、ホスト関数の本体では捨ててよい状態と限らないため、
/// プロセスを終了する。
pub(crate) fn raise(trap: Trap) -> ! {
    if let Some(context) = CURRENT.get()
        && !context.in_host
        && let Some(escape) = context.escape
    {
        // SAFETY: CURRENT は今動いている Task の物なので、yielder も生きている
        unsafe { (escape.function)(escape.yielder, trap) };
    }
    log(&format!(
        "Task の外か、ホスト関数の中で trap した: {trap:?}\n"
    ));
    process::abort()
}

/// 変換後の C の範囲外アクセスとスタック溢れを trap にする。
///
/// ここではスタックを切り替えず、割り込まれた側のレジスターを書き換えて戻る。
/// シグナルマスクと sigaltstack の状態は、カーネルが元に戻す。
unsafe extern "C" fn on_segv(
    signal: c_int,
    info: *mut libc::siginfo_t,
    context: *mut libc::c_void,
) {
    // SAFETY: SA_SIGINFO で登録したため、カーネルが正しいポインタを渡す
    let (info, context) = unsafe { (&*info, &mut *context.cast::<libc::ucontext_t>()) };
    // 0 以下は kill などで送られた物で、si_addr に意味がない
    let is_fault = info.si_code > 0;
    if is_fault
        && let Some(current) = CURRENT.get()
        && !current.in_host
    {
        // SAFETY: カーネルが送る SIGSEGV には si_addr がある
        let address = unsafe { info.si_addr() } as usize;
        let trap = if current.memory.contains(address) {
            Some(Trap::OutOfBounds)
        } else if current.guard.contains(address) {
            Some(Trap::StackExhausted)
        } else {
            None
        };
        if let Some(trap) = trap
            && current.handler.stack_ptr_in_bounds(stack_pointer(context))
        {
            // SAFETY: Task のスタックの上で起きたことを確かめた。その中身は捨ててよく
            // (Task::new の条件)、返るレジスターは必ず書き戻す
            let regs = unsafe { current.handler.setup_trap_handler(move || Err(trap)) };
            set_registers(context, regs);
            return;
        }
    }

    // ワーカーの不具合。既定の動作に戻すと、違反した命令がもう一度動いて異常終了する。
    // 送られたシグナルは繰り返されないため、自分で送り直す (戻った時点で届く)
    // SAFETY: どちらも非同期シグナル安全
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        if !is_fault {
            libc::raise(signal);
        }
    }
}

// レジスターの並びは CPU ごとに違い、libc に共通の操作がない

#[cfg(target_arch = "x86_64")]
fn stack_pointer(context: &libc::ucontext_t) -> usize {
    context.uc_mcontext.gregs[libc::REG_RSP as usize] as usize
}

#[cfg(target_arch = "x86_64")]
fn set_registers(context: &mut libc::ucontext_t, regs: TrapHandlerRegs) {
    let TrapHandlerRegs {
        rip,
        rsp,
        rbp,
        rdi,
        rsi,
    } = regs;
    let gregs = &mut context.uc_mcontext.gregs;
    gregs[libc::REG_RIP as usize] = rip as i64;
    gregs[libc::REG_RSP as usize] = rsp as i64;
    gregs[libc::REG_RBP as usize] = rbp as i64;
    gregs[libc::REG_RDI as usize] = rdi as i64;
    gregs[libc::REG_RSI as usize] = rsi as i64;
}

#[cfg(target_arch = "aarch64")]
fn stack_pointer(context: &libc::ucontext_t) -> usize {
    context.uc_mcontext.sp as usize
}

#[cfg(target_arch = "aarch64")]
fn set_registers(context: &mut libc::ucontext_t, regs: TrapHandlerRegs) {
    let TrapHandlerRegs {
        pc,
        sp,
        x0,
        x1,
        x29,
        lr,
    } = regs;
    let machine = &mut context.uc_mcontext;
    machine.pc = pc;
    machine.sp = sp;
    machine.regs[0] = x0;
    machine.regs[1] = x1;
    machine.regs[29] = x29;
    machine.regs[30] = lr;
}
