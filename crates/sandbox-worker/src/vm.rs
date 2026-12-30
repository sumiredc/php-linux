//! カーネルの起動と、タスクの切り替え。
//!
//! go-linux の `internal/kernel/tasks.go` を手本にした (`LICENSE-go-linux`)。

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::io;
use std::mem;
use std::ptr::NonNull;

use crate::block::Image;
use crate::handle::Handle;
use crate::host_functions;
use crate::jit::{self, Jit, JitSettings};
use crate::memory::{Memory, RawMemory, WASM_PAGE_SIZE};
use crate::table::RawFuncRefTable;
use crate::task::{Stack, Stacks, Step, Suspender, Task};
use crate::trap::{Runtime, Trap};
use crate::wasi::{EXIT_PANIC, Wasi};

/// カーネルのタスク 1 つが使う、ホスト側のスタックの大きさ。実際に触れた分だけメモリを使う
const TASK_STACK: usize = 512 * 1024;

/// タスク 1 つのためにホストで確保する大きさ
pub(crate) const TASK_BYTES: usize = Stack::mapped_len(TASK_STACK);

/// 要求されたコマンドのプロセスとスレッドの数の上限。超えたら VM を止める。
///
/// ゲストのカーネルに数えさせる (`worker/setup.rs`)。ホストから見えるのはスタックを持つタスクだけで、終わって回収を
/// 待つ物と、まだ 1 度も動いていない物が見えない。
///
/// カーネルには、ユーザーごとの上限も RAM 1 MiB につき約 4 つある。先にそちらへ届くと、VM が残ったまま
/// fork だけが失敗し続けるため、その半分にする。
pub(crate) fn max_processes(memory_mb: u32) -> usize {
    (memory_mb as usize * 2).min(512)
}

/// カーネルのタスクの数の上限。ゲストの root は [`max_processes`] を外せるため、スタックを使う所でも数える。
///
/// 余分は、カーネル自身のスレッドと、セッションサービスなどの分。起動した直後で 34。
pub(crate) fn max_tasks(memory_mb: u32) -> usize {
    max_processes(memory_mb) + 64
}

const PAGE_SIZE: usize = 4096;

pub struct Config {
    /// ゲストの RAM。カーネル自身もこの中に入る
    pub memory_mb: u32,
    /// カーネルの起動引数
    pub cmdline: Vec<u8>,
    /// initramfs
    pub initrd: Vec<u8>,
    /// ルートにするイメージ。None なら、initramfs の基本シェルで起動する
    pub image: Option<Image>,
    /// ゲストの計算に JIT を使う。結果は変わらない。None なら使わない
    pub jit: Option<JitSettings>,
}

/// カーネルが止まった理由
#[derive(Debug, PartialEq, Eq)]
pub enum Exit {
    /// ゲストが自分で止めた
    Halt(Halt),
    /// カーネルパニック。中身はその文言で、ゲストが作れる信頼できない値
    Panic(String),
    /// 変換後のコードが trap した
    Trap(Trap),
    /// ゲストのプロセスとスレッドが、上限より増えようとした
    TooManyTasks,
    /// カーネルがホストとの決まりを破った
    Violation(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Halt {
    PowerOff,
    Halt,
    Restart,
}

/// 起動前の VM。作ったスレッドで動かす。
///
/// 期限の監視などは別のスレッドで行い、[`Handle`] を通して触る。外から止める機能はなく、
/// プロセスごと終了する。
pub struct Vm {
    kernel: Kernel,
    // Kernel と Task が指すため、場所を変えない
    host: Box<Host>,
    runtime: Runtime,
    /// `max_tasks` 個のタスクの分
    stacks: Stacks,
    max_tasks: usize,
}

/// ホスト関数が使う状態。変換後の C が、ホスト関数の第 1 引数として渡す。
pub(crate) struct Host {
    pub(crate) memory: Memory,
    pub(crate) handle: Handle,
    pub(crate) wasi: Wasi,
    pub(crate) image: Option<Image>,
    /// JIT を使わなければ None
    pub(crate) jit: Option<Jit>,
    /// カーネルの割り込みのワード (`wasm_host_irqs`) のアドレス。起動するまでは None
    irq_word: Cell<Option<u64>>,
    /// 動いているタスクの物
    suspender: Cell<Option<NonNull<Suspender<'static, Event>>>>,
    /// 最後に CPU を手放したタスク
    previous: Cell<u64>,
}

/// タスクが、スケジューラーに制御を戻す理由。タスクは task_struct のアドレスで表す
pub(crate) enum Event {
    Switch(Switch),
    /// `proc_exit` の値
    Exit(u32),
    /// カーネルが、上限を超える fork を断った
    ForkRejected,
    /// カーネルがホストとの決まりを破った
    Violation(&'static str),
}

pub(crate) struct Switch {
    previous: u64,
    next: u64,
    /// `next` を新しいスタックで始める
    is_new: bool,
    /// `previous` は二度と動かない
    previous_is_dead: bool,
}

impl Vm {
    /// メモリを確保する。カーネルはまだ動かさない。
    ///
    /// `handle` は、この VM のためだけに作った物を渡す。
    pub fn new(config: Config, handle: Handle) -> io::Result<Self> {
        let shared = handle.clone();
        Self::create(config, handle).inspect_err(|_| shared.vsock().close())
    }

    fn create(config: Config, handle: Handle) -> io::Result<Self> {
        // SAFETY: 引数に条件はない
        check_page_size(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })?;
        let pages = u64::from(config.memory_mb) * (1024 * 1024 / WASM_PAGE_SIZE);
        // SAFETY: 書き換えられない定数
        let (min, max) = unsafe { (wasm2c_kernel_min_env_memory, wasm2c_kernel_max_env_memory) };
        if pages < min || pages > max {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("ゲストのメモリ量が不正: {} MiB", config.memory_mb),
            ));
        }
        let mut host = Host::new(
            Memory::new(pages, pages)?,
            handle,
            Wasi::new(config.cmdline, config.initrd),
        );
        host.image = config.image;
        host.jit = config.jit.map(Jit::new).transpose()?;
        let max_tasks = max_tasks(config.memory_mb);
        Ok(Self {
            kernel: Kernel::new(),
            host: Box::new(host),
            runtime: Runtime::new()?,
            stacks: Stacks::new(max_tasks, TASK_STACK)?,
            max_tasks,
        })
    }

    /// カーネルを起動し、止まるまで動かす。
    ///
    /// エラーになるのは、タスクのスタックが足りないとき。上限の数だけあるため、起きない。
    pub fn run(self) -> io::Result<Exit> {
        self.run_from(w2c_kernel_0x5Fstart)
    }

    pub(crate) fn run_from(self, entry: unsafe extern "C" fn(*mut RawKernel)) -> io::Result<Exit> {
        let kernel = self.kernel.0.as_ptr();
        let host = &raw const *self.host;
        let first = self.task(move || {
            // SAFETY: self は、タスクを全て捨てるまで生きている
            unsafe {
                let instance = host.cast();
                wasm2c_kernel_instantiate(kernel, instance, instance, instance);
                (*host).set_irq_word(*w2c_kernel_wasm_host_irqs(kernel));
                if (*host).jit.is_some()
                    && let Err(text) = jit::check_version(kernel)
                {
                    return (*host).suspend(Event::Violation(text));
                }
                entry(kernel);
            }
        })?;
        let exit = self.schedule(first, |previous, next| {
            // SAFETY: self は、タスクを全て捨てるまで生きている。2 つの値はカーネルが
            // メモリのアドレスとして使うだけで、範囲外なら trap になる
            self.task(move || unsafe { w2c_kernel_ret_from_fork(kernel, previous, next) })
        });
        self.host.handle.set_tasks(0);
        exit
    }

    /// タスクを 1 つずつ、カーネルが指定した順に動かす。`fork` は、新しいタスクを作る。
    fn schedule(
        &self,
        first: Task<Event>,
        fork: impl Fn(u64, u64) -> io::Result<Task<Event>>,
    ) -> io::Result<Exit> {
        let mut parked = HashMap::new();
        let mut current = first;
        loop {
            self.host.handle.set_tasks(parked.len() + 1);
            let switch = match self.runtime.resume(&mut current, &self.host.memory) {
                Step::Yield(Event::Switch(switch)) => switch,
                Step::Yield(Event::Exit(code)) => return Ok(self.exit(code)),
                Step::Yield(Event::ForkRejected) => return Ok(Exit::TooManyTasks),
                Step::Yield(Event::Violation(text)) => return Ok(Exit::Violation(text)),
                Step::Done => return Ok(Exit::Violation("タスクの入口の関数が戻った")),
                Step::Trap(trap) => return Ok(Exit::Trap(trap)),
            };
            // 終わったタスクのスタックは、次のスタックを取り出す前に返す
            if switch.previous_is_dead {
                drop(current);
            } else {
                parked.insert(switch.previous, current);
            }
            // is_new のときに残っている物は、もう使われない古いスタック
            let next = parked.remove(&switch.next);
            current = if switch.is_new {
                drop(next);
                if parked.len() >= self.max_tasks {
                    return Ok(Exit::TooManyTasks);
                }
                fork(switch.previous, switch.next)?
            } else if let Some(next) = next {
                next
            } else {
                return Ok(Exit::Violation("存在しないタスクへの切り替え"));
            };
            self.host.previous.set(switch.previous);
        }
    }

    fn task(&self, entry: impl FnOnce() + 'static) -> io::Result<Task<Event>> {
        let host = &raw const *self.host;
        let stack = self
            .stacks
            .take()
            .ok_or_else(|| io::Error::other("タスクのスタックが足りない"))?;
        // SAFETY: entry が呼ぶ C から戻ってくる関数は、全て host_functions! で定義していて、
        // 中断するとき (Host::suspend) にロックも借用も持たない。host は self が持つ
        Ok(unsafe {
            Task::new(stack, move |suspender| {
                let suspender = NonNull::from(suspender).cast();
                (*host).suspender.set(Some(suspender));
                entry();
            })
        })
    }

    fn exit(&self, code: u32) -> Exit {
        match code {
            0 => Exit::Halt(Halt::PowerOff),
            1 => Exit::Halt(Halt::Halt),
            2 => Exit::Halt(Halt::Restart),
            EXIT_PANIC => Exit::Panic(self.host.wasi.panic_text()),
            _ => Exit::Violation("proc_exit の値が不正"),
        }
    }
}

impl Host {
    pub(crate) fn new(memory: Memory, handle: Handle, wasi: Wasi) -> Self {
        Self {
            memory,
            handle,
            wasi,
            image: None,
            jit: None,
            irq_word: Cell::new(None),
            suspender: Cell::new(None),
            previous: Cell::new(0),
        }
    }

    /// スケジューラーに制御を戻す。もう一度このタスクが選ばれたら戻る。
    ///
    /// 呼ぶ側は、ロックと `RefCell` の借用を持たないこと。
    pub(crate) fn suspend(&self, event: Event) {
        let suspender = self.suspender.get().expect("タスクの中で呼ばれる");
        // SAFETY: 動いているタスクの物なので、そのスタックの上で生きている
        unsafe { suspender.as_ref() }.suspend(event);
        self.suspender.set(Some(suspender));
    }

    pub(crate) fn set_irq_word(&self, address: u64) {
        self.irq_word.set(Some(address));
    }

    pub(crate) fn irq_word(&self) -> Option<u64> {
        self.irq_word.get()
    }

    /// 別のスレッドから届いた割り込みを、カーネルのワードに移す。カーネルが処理していない
    /// 割り込みがあれば true を返す。
    pub(crate) fn deliver_irqs(&self) -> bool {
        let Some(address) = self.irq_word.get() else {
            return false;
        };
        let irqs = self.handle.take_irqs();
        // アドレスは変換後の C の定数で、必ずメモリの中にある
        let pending = self.memory.read_u32(address).unwrap() | irqs;
        if irqs != 0 {
            self.memory.write_u32(address, pending).unwrap();
        }
        pending != 0
    }
}

/// VM がどのように終わっても、vsock で待っているスレッドを起こす。
impl Drop for Host {
    fn drop(&mut self) {
        self.handle.vsock().close();
    }
}

fn check_page_size(size: libc::c_long) -> io::Result<()> {
    if usize::try_from(size) == Ok(PAGE_SIZE) {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "ホストのページサイズが {size} バイトのため動かない (対応するのは {PAGE_SIZE} だけ)"
        ),
    ))
}

/// 変換後の C の `w2c_kernel`
#[repr(C)]
pub(crate) struct RawKernel {
    pub(crate) unkernel: *mut c_void,
    wasi: *mut c_void,
    memory: *mut RawMemory,
    /// `__stack_pointer` などの変数
    globals: [u64; 6],
    table: RawFuncRefTable,
}

/// 変換後の C の状態。C が書き換えるため、参照は作らず生ポインタで触る。
struct Kernel(NonNull<RawKernel>);

impl Kernel {
    fn new() -> Self {
        // SAFETY: 整数とポインタだけで、全て 0 でも正しい
        let raw: Box<RawKernel> = Box::new(unsafe { mem::zeroed() });
        Self(NonNull::from(Box::leak(raw)))
    }
}

impl Drop for Kernel {
    fn drop(&mut self) {
        // SAFETY: new で Box から作ったポインタで、タスクはもうない。instantiate の前なら
        // 全て 0 で、そのまま渡してよい
        unsafe {
            wasm2c_kernel_free(self.0.as_ptr());
            drop(Box::from_raw(self.0.as_ptr()));
        }
    }
}

unsafe extern "C" {
    static wasm2c_kernel_min_env_memory: u64;
    static wasm2c_kernel_max_env_memory: u64;
    /// 後ろの 3 つには `Host` を渡す。それぞれのモジュールのホスト関数に、第 1 引数として渡る
    fn wasm2c_kernel_instantiate(
        kernel: *mut RawKernel,
        env: *const c_void,
        unkernel: *const c_void,
        wasi: *const c_void,
    );
    fn wasm2c_kernel_free(kernel: *mut RawKernel);
    fn w2c_kernel_wasm_host_irqs(kernel: *mut RawKernel) -> *mut u64;
    fn w2c_kernel_0x5Fstart(kernel: *mut RawKernel);
    fn w2c_kernel_ret_from_fork(kernel: *mut RawKernel, previous: u64, next: u64);
}

host_functions! {
    fn w2c_env_memory(host: &Host) -> *mut RawMemory {
        Ok(host.memory.as_ptr())
    }

    /// `previous` を止めて `next` を動かす。`previous` がもう一度選ばれたら、その直前まで
    /// 動いていたタスクを返す。
    fn w2c_unkernel_wasm_switch_to(
        host: &Host,
        previous: u64,
        next: u64,
        is_new: u32,
        previous_is_dead: u32,
    ) -> u64 {
        host.suspend(Event::Switch(Switch {
            previous,
            next,
            is_new: is_new != 0,
            previous_is_dead: previous_is_dead != 0,
        }));
        Ok(host.previous.get())
    }
}

#[cfg(any(all(test, kernel_linked), feature = "fuzzing"))]
pub(crate) mod hostile;

#[cfg(all(test, kernel_linked))]
pub(crate) mod tests {
    use std::mem::offset_of;
    use std::ptr;

    use super::*;
    use crate::worker::seccomp::tests::{alone, confined};

    fn vm() -> Vm {
        vm_with(false, Handle::new().unwrap())
    }

    fn vm_with(jit: bool, handle: Handle) -> Vm {
        let config = Config {
            memory_mb: 64,
            cmdline: Vec::new(),
            initrd: Vec::new(),
            image: None,
            jit: jit.then(JitSettings::default),
        };
        Vm::new(config, handle).unwrap()
    }

    /// カーネルを起動する代わりに `entry` を動かす。
    pub(crate) fn run_entry(
        jit: bool,
        handle: Handle,
        entry: unsafe extern "C" fn(*mut RawKernel),
    ) -> Exit {
        vm_with(jit, handle).run_from(entry).unwrap()
    }

    /// `entry` から VM を止める。
    pub(crate) unsafe fn halt(kernel: *mut RawKernel) {
        // SAFETY: タスクの中で呼ばれる
        unsafe { host(kernel) }.suspend(Event::Exit(1));
    }

    #[test]
    fn only_4_kib_pages_are_supported() {
        assert!(check_page_size(4096).is_ok());
        for size in [-1, 0, 16384, 65536] {
            let error = check_page_size(size).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        }
    }

    #[test]
    fn layout_matches_the_generated_code() {
        unsafe extern "C" {
            fn w2c_kernel_0x5F_indirect_function_table(
                kernel: *mut RawKernel,
            ) -> *mut RawFuncRefTable;
            fn w2c_kernel_0x5Fend(kernel: *mut RawKernel) -> *mut u64;
        }
        let kernel = Kernel::new();
        let start = kernel.0.as_ptr();
        // SAFETY: どちらも、渡した構造体の中のアドレスを計算するだけ
        let (table, end) = unsafe {
            (
                w2c_kernel_0x5F_indirect_function_table(start),
                w2c_kernel_0x5Fend(start),
            )
        };
        assert_eq!(
            table as usize - start as usize,
            offset_of!(RawKernel, table)
        );
        // 表の直前の変数
        assert_eq!(end as usize + 8, table as usize);
    }

    #[test]
    fn trap_ends_the_vm() {
        // 変換された本物の load / store に、アクセスできないアドレスを使わせる
        unsafe extern "C" fn entry(kernel: *mut RawKernel) {
            // SAFETY: 範囲外アクセスは trap になる
            unsafe { w2c_kernel_ret_from_fork(kernel, 0xfff0_0000, 0xfff0_0000) };
        }
        let run = |vm: Vm| {
            let exit = vm.run_from(entry).unwrap();
            assert_eq!(exit, Exit::Trap(Trap::OutOfBounds));
        };
        run(vm());
        // ワーカーと同じく、seccomp をかけても、シグナルから戻って理由を伝えられる
        if alone("vm::tests::trap_ends_the_vm") {
            let status = confined(vm, run);
            assert!(status.success(), "{status}");
        }
    }

    /// `RawKernel` の先頭は `Host` を指す
    unsafe fn host<'a>(kernel: *mut RawKernel) -> &'a Host {
        // SAFETY: instantiate の後に呼ばれる
        unsafe { &*(*kernel).unkernel.cast::<Host>() }
    }

    #[test]
    fn broken_kernel_is_reported() {
        unsafe extern "C" fn returns(_: *mut RawKernel) {}
        unsafe extern "C" fn unknown_task(kernel: *mut RawKernel) {
            // SAFETY: タスクの中で呼ばれる
            unsafe { w2c_unkernel_wasm_switch_to(host(kernel), 1, 2, 0, 0) };
        }
        unsafe extern "C" fn unknown_code(kernel: *mut RawKernel) {
            // SAFETY: タスクの中で呼ばれる
            unsafe { host(kernel) }.suspend(Event::Exit(99));
        }
        for entry in [returns, unknown_task, unknown_code] {
            let exit = vm().run_from(entry).unwrap();
            assert!(matches!(exit, Exit::Violation(_)), "{exit:?}");
        }
    }

    #[test]
    fn any_task_address_is_safe() {
        /// 今のタスクを 1 として、`next` に切り替える
        unsafe fn switch(kernel: *mut RawKernel, next: u64, is_new: u32, is_dead: u32) {
            // SAFETY: タスクの中で呼ばれる
            unsafe { w2c_unkernel_wasm_switch_to(host(kernel), 1, next, is_new, is_dead) };
        }
        unsafe extern "C" fn dead(kernel: *mut RawKernel) {
            // SAFETY: 同上
            unsafe { switch(kernel, 1, 0, 1) };
        }
        // 自分のスタックを捨てて、始め直す
        unsafe extern "C" fn replaced(kernel: *mut RawKernel) {
            // SAFETY: 同上
            unsafe { switch(kernel, 1, 1, 0) };
        }
        unsafe extern "C" fn outside(kernel: *mut RawKernel) {
            // SAFETY: 同上
            unsafe { switch(kernel, 0xfff0_0000, u32::MAX, u32::MAX) };
        }
        unsafe extern "C" fn largest(kernel: *mut RawKernel) {
            // SAFETY: 同上
            unsafe { switch(kernel, u64::MAX, 1, 0) };
        }
        unsafe extern "C" fn itself(kernel: *mut RawKernel) {
            // SAFETY: 同上
            unsafe {
                switch(kernel, 1, 0, 0);
                host(kernel).suspend(Event::Exit(1));
            }
        }
        let run = |entry| vm().run_from(entry).unwrap();
        assert!(matches!(run(dead), Exit::Violation(_)));
        for entry in [replaced, outside, largest] {
            let exit = run(entry);
            assert!(matches!(exit, Exit::Trap(_)), "{exit:?}");
        }
        assert_eq!(run(itself), Exit::Halt(Halt::Halt));
    }

    /// カーネルが数を守らなくても、スタックは上限の数までしか使わない。
    #[test]
    fn the_number_of_tasks_is_bounded() {
        let mut vm = vm();
        vm.max_tasks = 3;
        let host = &raw const *vm.host;
        let made = Cell::new(0);
        // どのタスクも、止まったまま次のタスクを作らせる
        let task = |number: u64| {
            made.set(made.get() + 1);
            assert!(made.get() < 10, "上限が働かない");
            vm.task(move || {
                // SAFETY: vm は、タスクを捨てるまで生きている
                unsafe { w2c_unkernel_wasm_switch_to(&*host, number, number + 1, 1, 0) };
            })
        };
        let exit = vm.schedule(task(1).unwrap(), |_, next| task(next)).unwrap();
        assert_eq!((exit, made.get()), (Exit::TooManyTasks, 3));
    }

    #[test]
    fn unknown_exit_codes_are_violations() {
        let vm = vm();
        for code in [3, 252, 254, 256, u32::MAX] {
            assert!(matches!(vm.exit(code), Exit::Violation(_)), "{code}");
        }
        assert_eq!(vm.exit(EXIT_PANIC), Exit::Panic(String::new()));
    }

    #[test]
    fn unused_kernel_can_be_dropped() {
        let vm = vm();
        assert!(ptr::eq(vm.host.memory.as_ptr(), unsafe {
            w2c_env_memory(&vm.host)
        }));
    }
}
