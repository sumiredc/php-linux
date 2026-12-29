//! ランタイムの単体テスト。`fixture.c` の関数を、変換後の C と同じように Task の中で呼ぶ。

use std::cell::Cell;
use std::ffi::c_void;
use std::io::Write;
use std::mem::{self, offset_of};
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitStatus};
use std::rc::Rc;
use std::sync::Mutex;
use std::{env, ptr};

use sandbox_worker::{
    Memory, RawFuncRef, RawFuncRefTable, RawMemory, Runtime, Stack, Step, Suspender, Task, Trap,
    WASM_PAGE_SIZE, call_c, host_functions,
};

unsafe extern "C" {
    static fx_memory_layout: [usize; 5];
    static fx_funcref_layout: [usize; 5];
    static fx_table_layout: [usize; 4];
    static fx_reserve_bytes: u64;

    fn fx_load8(memory: *const RawMemory, address: u32, offset: u32) -> u64;
    fn fx_load64(memory: *const RawMemory, address: u32, offset: u32) -> u64;
    fn fx_store8(memory: *const RawMemory, address: u32, offset: u32, value: u64);
    fn fx_store64(memory: *const RawMemory, address: u32, offset: u32, value: u64);
    fn fx_fill(memory: *const RawMemory, dest: u32, value: u32, n: u32);
    fn fx_copy(memory: *const RawMemory, dest: u32, src: u32, n: u32);

    fn fx_table_init(table: *mut RawFuncRefTable, elements: u32, instance: *mut u32);
    fn fx_call_indirect(table: *const RawFuncRefTable, index: u32, value: u32) -> u32;
    fn wasm_rt_free_funcref_table(table: *mut RawFuncRefTable);

    fn fx_div(a: i32, b: i32) -> i32;
    fn fx_trunc(value: f64) -> i32;
    fn fx_unreachable();

    fn fx_recurse(depth: u32) -> u32;
    fn fx_huge_frame() -> u32;
    fn fx_consume(size: u32, callback: unsafe extern "C" fn());
    fn fx_callback(callback: unsafe extern "C" fn(*mut c_void), argument: *mut c_void);

    fn wasm_rt_grow_memory(memory: *mut RawMemory, delta_pages: u64) -> u64;
    fn wasm_rt_is_initialized() -> bool;
    fn wasm_rt_trap(code: u32) -> !;
}

const STACK_SIZE: usize = 256 * 1024;
/// ホスト関数用に、`STACK_SIZE` とは別に確保される大きさ
const HOST_RESERVE: usize = 64 * 1024;
const PAGES: u64 = 3;
const SIZE: u32 = (PAGES * WASM_PAGE_SIZE) as u32;

struct Vm {
    runtime: Runtime,
    memory: Memory,
}

impl Vm {
    fn new() -> Self {
        Self {
            runtime: Runtime::new().unwrap(),
            memory: Memory::new(PAGES, PAGES).unwrap(),
        }
    }

    /// Task の中で `body` を動かす。中断はしない。
    fn run<R: 'static>(&self, body: impl FnOnce(*mut RawMemory) -> R + 'static) -> Result<R, Trap> {
        let raw = self.memory.as_ptr();
        let result = Rc::new(Cell::new(None));
        let output = Rc::clone(&result);
        let mut task = task(move |_| output.set(Some(body(raw))));
        match self.runtime.resume(&mut task, &self.memory) {
            Step::Done => Ok(result.take().unwrap()),
            Step::Trap(trap) => Err(trap),
            Step::Yield(()) => unreachable!(),
        }
    }
}

fn task(body: impl FnOnce(&Suspender<'_, ()>) + 'static) -> Task<()> {
    // SAFETY: テストの body は、捨てられて困る値をスタックに置かない (Rc の漏れは無害)
    unsafe { Task::new(Stack::new(STACK_SIZE).unwrap(), body) }
}

macro_rules! run {
    ($vm:expr, |$memory:pat_param| $body:expr) => {
        // SAFETY: Task の中で fixture を呼ぶ。渡すポインタは全て有効
        $vm.run(move |$memory| unsafe { $body })
    };
}

const OOB: Trap = Trap::OutOfBounds;

// ---- C との一致 ----

#[test]
fn layouts_match_the_header() {
    // SAFETY: 書き換えない定数
    unsafe {
        assert_eq!(
            fx_memory_layout,
            [
                size_of::<RawMemory>(),
                offset_of!(RawMemory, data),
                offset_of!(RawMemory, size),
                offset_of!(RawMemory, pages),
                offset_of!(RawMemory, max_pages),
            ]
        );
        assert_eq!(
            fx_funcref_layout,
            [
                size_of::<RawFuncRef>(),
                offset_of!(RawFuncRef, func_type),
                offset_of!(RawFuncRef, func),
                offset_of!(RawFuncRef, func_tailcallee),
                offset_of!(RawFuncRef, module_instance),
            ]
        );
        assert_eq!(
            fx_table_layout,
            [
                size_of::<RawFuncRefTable>(),
                offset_of!(RawFuncRefTable, data),
                offset_of!(RawFuncRefTable, size),
                offset_of!(RawFuncRefTable, max_size),
            ]
        );
    }
}

// ---- 線形メモリ ----

#[test]
fn accesses_inside_the_memory() {
    let vm = Vm::new();
    assert_eq!(vm.memory.size(), u64::from(SIZE));
    assert_eq!(run!(vm, |m| fx_load64(m, SIZE - 8, 0)), Ok(0));
    assert_eq!(run!(vm, |m| fx_store64(m, SIZE - 16, 8, 0x1234)), Ok(()));
    assert_eq!(run!(vm, |m| fx_load64(m, 0, SIZE - 8)), Ok(0x1234));
    assert_eq!(run!(vm, |m| fx_store8(m, SIZE - 1, 0, 0xff)), Ok(()));
    assert_eq!(run!(vm, |m| fx_load8(m, SIZE - 1, 0)), Ok(0xff));
}

#[test]
fn reads_out_of_bounds_trap() {
    let vm = Vm::new();
    // 終端の直後
    assert_eq!(run!(vm, |m| fx_load8(m, SIZE, 0)), Err(OOB));
    assert_eq!(run!(vm, |m| fx_load64(m, SIZE, 0)), Err(OOB));
    // 終端をまたぐ
    assert_eq!(run!(vm, |m| fx_load64(m, SIZE - 1, 0)), Err(OOB));
    assert_eq!(run!(vm, |m| fx_load64(m, SIZE - 7, 0)), Err(OOB));
    // アドレスとオフセットの最大値
    assert_eq!(run!(vm, |m| fx_load8(m, u32::MAX, u32::MAX)), Err(OOB));
    assert_eq!(run!(vm, |m| fx_load64(m, u32::MAX, u32::MAX)), Err(OOB));
}

#[test]
fn writes_out_of_bounds_trap() {
    let vm = Vm::new();
    assert_eq!(run!(vm, |m| fx_store8(m, SIZE, 0, 1)), Err(OOB));
    assert_eq!(run!(vm, |m| fx_store64(m, SIZE - 1, 0, 1)), Err(OOB));
    assert_eq!(run!(vm, |m| fx_store8(m, u32::MAX, u32::MAX, 1)), Err(OOB));
    assert_eq!(run!(vm, |m| fx_store64(m, u32::MAX, u32::MAX, 1)), Err(OOB));
}

#[test]
fn an_empty_memory_has_no_accessible_byte() {
    let runtime = Runtime::new().unwrap();
    let memory = Memory::new(0, 0).unwrap();
    let vm = Vm { runtime, memory };
    assert_eq!(run!(vm, |m| fx_load8(m, 0, 0)), Err(OOB));
}

/// 予約がヘッダーの求める大きさで、最後のバイトまでアクセスできないことを確かめる。
#[test]
fn the_whole_reservation_is_protected() {
    let vm = Vm::new();
    // SAFETY: 書き換えない定数
    let last = unsafe { fx_reserve_bytes } as usize - 1;
    assert!(last as u64 >= 2 * u64::from(u32::MAX) + 7);
    // SAFETY: アクセスできないアドレスを読み、trap することを確かめる
    let result = run!(vm, |m| (*m).data.add(last).read_volatile());
    assert_eq!(result, Err(OOB));
}

#[test]
fn bulk_operations() {
    let vm = Vm::new();
    assert_eq!(run!(vm, |m| fx_fill(m, SIZE - 2, 7, 2)), Ok(()));
    assert_eq!(run!(vm, |m| fx_copy(m, 0, SIZE - 2, 2)), Ok(()));
    assert_eq!(run!(vm, |m| fx_load8(m, 1, 0)), Ok(7));
    // 長さ 0 なら終端でもよい
    assert_eq!(run!(vm, |m| fx_fill(m, SIZE, 0, 0)), Ok(()));
    assert_eq!(run!(vm, |m| fx_copy(m, SIZE, SIZE, 0)), Ok(()));

    assert_eq!(run!(vm, |m| fx_fill(m, SIZE - 1, 0, 2)), Err(OOB));
    assert_eq!(run!(vm, |m| fx_fill(m, u32::MAX, 0, u32::MAX)), Err(OOB));
    assert_eq!(run!(vm, |m| fx_copy(m, 0, SIZE - 1, 2)), Err(OOB));
    assert_eq!(run!(vm, |m| fx_copy(m, SIZE - 1, 0, 2)), Err(OOB));
}

#[test]
fn memory_grow() {
    let runtime = Runtime::new().unwrap();
    let memory = Memory::new(1, 3).unwrap();
    let vm = Vm { runtime, memory };
    let page = WASM_PAGE_SIZE as u32;
    let failed = u64::from(u32::MAX);
    // SAFETY: as_ptr は memory が生きている間有効
    let state = || unsafe {
        let raw = &*vm.memory.as_ptr();
        (raw.size, raw.pages, raw.max_pages)
    };

    assert_eq!(run!(vm, |m| fx_store8(m, page - 1, 0, 9)), Ok(()));
    assert_eq!(run!(vm, |m| wasm_rt_grow_memory(m, 0)), Ok(1));
    assert_eq!(run!(vm, |m| fx_load8(m, page, 0)), Err(OOB));

    assert_eq!(run!(vm, |m| wasm_rt_grow_memory(m, 1)), Ok(1));
    assert_eq!(state(), (2 * WASM_PAGE_SIZE, 2, 3));
    assert_eq!(run!(vm, |m| fx_load8(m, page - 1, 0)), Ok(9));
    assert_eq!(run!(vm, |m| fx_load64(m, 2 * page - 8, 0)), Ok(0));
    assert_eq!(run!(vm, |m| fx_load8(m, 2 * page, 0)), Err(OOB));

    // 失敗したら何も変わらない
    for delta in [2, u64::from(u32::MAX), u64::MAX] {
        assert_eq!(run!(vm, |m| wasm_rt_grow_memory(m, delta)), Ok(failed));
        assert_eq!(state(), (2 * WASM_PAGE_SIZE, 2, 3));
    }
    assert_eq!(run!(vm, |m| fx_load8(m, 2 * page, 0)), Err(OOB));

    assert_eq!(run!(vm, |m| wasm_rt_grow_memory(m, 1)), Ok(2));
    assert_eq!(run!(vm, |m| wasm_rt_grow_memory(m, 1)), Ok(failed));
}

#[test]
fn memory_can_cover_the_whole_address_space() {
    let runtime = Runtime::new().unwrap();
    let memory = Memory::new(1, 65536).unwrap();
    let vm = Vm { runtime, memory };
    assert_eq!(run!(vm, |m| wasm_rt_grow_memory(m, 65535)), Ok(1));
    assert_eq!(run!(vm, |m| fx_store8(m, u32::MAX, 0, 5)), Ok(()));
    assert_eq!(run!(vm, |m| fx_load8(m, u32::MAX, 0)), Ok(5));
    assert_eq!(run!(vm, |m| fx_load8(m, u32::MAX, 1)), Err(OOB));
}

#[test]
fn invalid_memory_sizes_are_rejected() {
    assert!(Memory::new(2, 1).is_err());
    assert!(Memory::new(1, 65537).is_err());
    assert!(Stack::new(usize::MAX).is_err());
}

// ---- テーブル ----

#[test]
fn indirect_calls() {
    let vm = Vm::new();
    let mut instance = 40;
    // SAFETY: 全て 0 の表は空として正しい
    let mut table: RawFuncRefTable = unsafe { mem::zeroed() };
    let table = &raw mut table;
    // SAFETY: table と instance は、このテストの終わりまで生きている
    unsafe { fx_table_init(table, 4, &mut instance) };

    assert_eq!(run!(vm, |_| fx_call_indirect(table, 0, 1)), Ok(42));
    let invalid = [
        (1, "型の不一致"),
        (2, "空の要素"),
        (4, "範囲の直後"),
        (u32::MAX, "最大の番号"),
    ];
    for (index, name) in invalid {
        let result = run!(vm, |_| fx_call_indirect(table, index, 1));
        assert_eq!(result, Err(Trap::CallIndirect), "{name}");
    }

    // SAFETY: 確保した表を解放する。2 回目は空の表になる
    unsafe {
        assert_eq!(((*table).size, (*table).max_size), (4, u32::MAX));
        wasm_rt_free_funcref_table(table);
        assert!((*table).data.is_null());
        wasm_rt_free_funcref_table(table);
    }
}

// ---- 命令の trap ----

#[test]
fn instruction_traps() {
    let vm = Vm::new();
    assert_eq!(run!(vm, |_| fx_div(7, 2)), Ok(3));
    assert_eq!(run!(vm, |_| fx_div(1, 0)), Err(Trap::DivideByZero));
    assert_eq!(
        run!(vm, |_| fx_div(i32::MIN, -1)),
        Err(Trap::IntegerOverflow)
    );
    assert_eq!(
        run!(vm, |_| fx_trunc(f64::NAN)),
        Err(Trap::InvalidConversion)
    );
    assert_eq!(run!(vm, |_| fx_unreachable()), Err(Trap::Unreachable));
}

// ---- スタックと Task ----

#[test]
fn stack_exhaustion_traps() {
    let vm = Vm::new();
    assert!(run!(vm, |_| fx_recurse(100)).is_ok());
    let exhausted = Err(Trap::StackExhausted);
    assert_eq!(run!(vm, |_| fx_recurse(u32::MAX)), exhausted);
    assert_eq!(run!(vm, |_| fx_huge_frame()), exhausted);
    // 溢れた後も、同じスレッドで続けて検出できる
    assert_eq!(run!(vm, |_| fx_recurse(u32::MAX)), exhausted);
}

static SHARED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// ロック、malloc、stdout を使う、ありがちなホスト関数の処理
fn use_locks_and_libc() {
    let mut shared = SHARED.try_lock().expect("ロックが残っている");
    shared.push(format!("{:?} {:.3}", std::time::Instant::now(), 1.5));
    let mut stdout = std::io::stdout().lock();
    write!(stdout, "").unwrap();
    print!("{}", shared.len()); // テスト中は、標準ライブラリが別のロックの中に溜める
    // 大きさごとに malloc の経路が違う
    for size in [16, 2000, 40_000, 300_000] {
        shared.push(String::with_capacity(size));
    }
    shared.clear();
    shared.shrink_to_fit();
}

host_functions! {
    fn locking() {
        use_locks_and_libc();
        Ok(())
    }

    fn failing_with_a_lock() {
        let _guard = SHARED_BY_FAILING.lock().unwrap();
        Err(Trap::Unreachable)
    }
}

static SHARED_BY_FAILING: Mutex<()> = Mutex::new(());

/// ゲストがどの深さからホスト関数を呼んでも、ロックや malloc の途中で捨てられないこと。
#[test]
fn host_functions_never_run_out_of_stack() {
    let vm = Vm::new();
    let total = (STACK_SIZE + HOST_RESERVE) as u32;
    let (mut done, mut exhausted) = (0, 0);
    for left in (0..HOST_RESERVE as u32 + 8192).step_by(16) {
        match run!(vm, |_| fx_consume(total - left, locking)) {
            Ok(()) => done += 1,
            Err(trap) => {
                assert_eq!(trap, Trap::StackExhausted);
                exhausted += 1;
                use_locks_and_libc();
                // 別のスレッドから見ても、malloc が使える
                if exhausted % 256 == 0 {
                    std::thread::spawn(|| drop(vec![1_u8; 5000]))
                        .join()
                        .unwrap();
                }
            }
        }
    }
    assert!(
        done > 0 && exhausted > HOST_RESERVE / 16,
        "{done} {exhausted}"
    );
}

#[test]
fn a_host_function_drops_its_values_before_trapping() {
    let vm = Vm::new();
    let result = run!(vm, |_| fx_consume(0, failing_with_a_lock));
    assert_eq!(result, Err(Trap::Unreachable));
    assert!(SHARED_BY_FAILING.try_lock().is_ok());
}

host_functions! {
    /// JIT が差し替えた関数のように、ホスト関数の本体から C に戻る。`argument` は `Inner`
    fn reentering(argument: *mut c_void) {
        // SAFETY: 呼び出し側が、動いている間だけ有効な Inner を渡す。ロックも借用も持たない
        unsafe {
            let Inner { memory, call } = *argument.cast();
            call_c(|| match call {
                Call::OutOfBounds => drop(fx_load8(memory, SIZE, 0)),
                Call::DivideByZero => drop(fx_div(1, 0)),
                Call::Overflow => drop(fx_recurse(u32::MAX)),
                Call::Nested => fx_consume(0, nested),
                Call::Nothing | Call::NothingThenFault => {}
            });
            if matches!(call, Call::NothingThenFault) {
                fx_load8(memory, SIZE, 0);
            }
        }
        Ok(())
    }

    fn nested() {
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Inner {
    memory: *mut RawMemory,
    call: Call,
}

#[derive(Clone, Copy)]
enum Call {
    OutOfBounds,
    DivideByZero,
    Overflow,
    Nested,
    Nothing,
    NothingThenFault,
}

fn reenter(vm: &Vm, call: Call) -> Result<(), Trap> {
    run!(vm, |memory| {
        let mut inner = Inner { memory, call };
        fx_callback(reentering, (&raw mut inner).cast())
    })
}

#[test]
fn traps_in_c_called_by_a_host_function_end_the_task() {
    let vm = Vm::new();
    for _ in 0..3 {
        assert_eq!(reenter(&vm, Call::OutOfBounds), Err(OOB));
        assert_eq!(reenter(&vm, Call::DivideByZero), Err(Trap::DivideByZero));
        assert_eq!(reenter(&vm, Call::Overflow), Err(Trap::StackExhausted));
        assert_eq!(reenter(&vm, Call::Nested), Ok(()));
        assert_eq!(reenter(&vm, Call::Nothing), Ok(()));
    }
}

#[test]
fn traps_can_repeat() {
    let vm = Vm::new();
    for _ in 0..1000 {
        assert_eq!(run!(vm, |m| fx_load8(m, SIZE, 0)), Err(OOB));
        assert_eq!(run!(vm, |_| fx_unreachable()), Err(Trap::Unreachable));
    }
    assert_eq!(run!(vm, |m| fx_load8(m, 0, 0)), Ok(0));

    // SAFETY: sigset_t は全て 0 でも正しく、現在のマスクを読むだけ
    let blocked = unsafe {
        let mut mask: libc::sigset_t = mem::zeroed();
        libc::pthread_sigmask(libc::SIG_BLOCK, ptr::null(), &mut mask);
        libc::sigismember(&mask, libc::SIGSEGV)
    };
    assert_eq!(blocked, 0);
}

host_functions! {
    fn suspend(suspender: *mut c_void) {
        // SAFETY: suspend_in_c が、動いている Task の Suspender を渡す
        unsafe { &*suspender.cast::<Suspender<'_, ()>>() }.suspend(());
        Ok(())
    }
}

/// `wasm_switch_to` のように、C から呼ばれた関数の中で中断する。
unsafe fn suspend_in_c(suspender: &Suspender<'_, ()>) {
    // SAFETY: suspender は fx_callback から戻るまで生きている
    unsafe { fx_callback(suspend, (&raw const *suspender).cast_mut().cast()) };
}

#[test]
fn a_trap_does_not_disturb_suspended_tasks() {
    let vm = Vm::new();
    let memory = vm.memory.as_ptr();
    let resume = |task: &mut Task<()>| vm.runtime.resume(task, &vm.memory);

    // SAFETY: memory は vm が持つ
    let mut survivor = task(move |s| unsafe {
        fx_store8(memory, 0, 0, 1);
        suspend_in_c(s);
        fx_store8(memory, 0, 0, fx_load8(memory, 0, 0) + 1);
        suspend_in_c(s);
    });
    // SAFETY: 同上
    let mut faulting = task(move |s| unsafe {
        suspend_in_c(s);
        fx_load8(memory, SIZE, 0);
    });
    // SAFETY: 同上
    let mut trapping = task(move |s| unsafe {
        suspend_in_c(s);
        fx_unreachable();
    });

    for task in [&mut survivor, &mut faulting, &mut trapping] {
        assert_eq!(resume(task), Step::Yield(()));
    }
    assert_eq!(resume(&mut faulting), Step::Trap(OOB));
    assert_eq!(resume(&mut survivor), Step::Yield(()));
    assert_eq!(resume(&mut trapping), Step::Trap(Trap::Unreachable));
    assert_eq!(resume(&mut survivor), Step::Done);
    assert_eq!(run!(vm, |m| fx_load8(m, 0, 0)), Ok(2));
}

#[test]
fn tasks_can_be_dropped_at_any_point() {
    let vm = Vm::new();
    let captured = Rc::new(());

    let kept = Rc::clone(&captured);
    drop(task(move |_| drop(kept)));
    assert_eq!(Rc::strong_count(&captured), 1, "始める前に破棄");

    // SAFETY: 中断したまま破棄する。スタックには Copy の値しかない
    let mut suspended = task(|s| unsafe { suspend_in_c(s) });
    let step = vm.runtime.resume(&mut suspended, &vm.memory);
    assert_eq!(step, Step::Yield(()));
    drop(suspended);
}

#[test]
#[should_panic = "終了した Task は再開できない"]
fn a_trapped_task_cannot_resume() {
    let vm = Vm::new();
    // SAFETY: 引数のない関数で、trap する
    let mut task = task(|_| unsafe { fx_unreachable() });
    let step = vm.runtime.resume(&mut task, &vm.memory);
    assert_eq!(step, Step::Trap(Trap::Unreachable));
    vm.runtime.resume(&mut task, &vm.memory);
}

#[test]
fn runtime_belongs_to_one_thread() {
    // SAFETY: 引数のない関数
    let initialized = || unsafe { wasm_rt_is_initialized() };
    assert!(!initialized());
    let runtime = Runtime::new().unwrap();
    assert!(initialized());
    assert!(Runtime::new().is_err());
    assert!(!std::thread::spawn(initialized).join().unwrap());
    drop(runtime);
    assert!(!initialized());
    assert_eq!(run!(Vm::new(), |m| fx_load8(m, SIZE, 0)), Err(OOB));
}

// ---- ワーカーの不具合。trap にせず、プロセスが異常終了すること ----

/// このテストだけを子プロセスで動かし直し、そこで `body` を呼ぶ。
fn in_child(test: &str, body: impl FnOnce()) -> ExitStatus {
    const CHILD: &str = "SANDBOX_WORKER_CRASH_TEST";
    if env::var_os(CHILD).is_some() {
        let no_core = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: 自分のプロセスの上限を下げるだけ
        unsafe { libc::setrlimit(libc::RLIMIT_CORE, &no_core) };
        body();
        std::process::exit(0);
    }
    Command::new(env::current_exe().unwrap())
        .args(["--exact", test, "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap()
        .status
}

macro_rules! crash_test {
    ($name:ident, $signal:ident, $body:expr) => {
        #[test]
        fn $name() {
            let status = in_child(stringify!($name), $body);
            assert_eq!(status.signal(), Some(libc::$signal), "{status}");
        }
    };
}

fn read_null() {
    // SAFETY: わざと違反する。落ちることを確かめる子プロセスでだけ動く
    unsafe { ptr::without_provenance::<u8>(8).read_volatile() };
}

crash_test!(segfault_in_a_task, SIGSEGV, || {
    let vm = Vm::new();
    // 一度 trap した後でも、不具合を見逃さない
    assert_eq!(run!(vm, |m| fx_load8(m, SIZE, 0)), Err(OOB));
    let _ = vm.run(|_| read_null());
});

crash_test!(segfault_outside_tasks, SIGSEGV, || {
    let _vm = Vm::new();
    read_null();
});

crash_test!(out_of_bounds_outside_tasks, SIGSEGV, || {
    let vm = Vm::new();
    assert_eq!(run!(vm, |m| fx_load8(m, SIZE, 0)), Err(OOB));
    // SAFETY: Task の外で範囲外を読み、落ちることを確かめる
    unsafe { fx_load8(vm.memory.as_ptr(), SIZE, 0) };
});

crash_test!(guard_of_another_task, SIGSEGV, || {
    let vm = Vm::new();
    let address = Rc::new(Cell::new(0));
    let output = Rc::clone(&address);
    let mut other = task(move |s| {
        output.set(&raw const *s as usize);
        s.suspend(());
    });
    vm.runtime.resume(&mut other, &vm.memory);
    // スタックの上の方にある変数の位置から、使える範囲の下にあるガードの中を指す
    let guard = address.get() - STACK_SIZE - HOST_RESERVE;
    // SAFETY: わざと違反する
    let _ = vm.run(move |_| unsafe { ptr::with_exposed_provenance::<u8>(guard).read_volatile() });
});

crash_test!(segv_sent_by_kill, SIGSEGV, || {
    let vm = Vm::new();
    // SAFETY: 自分に送る
    let _ = run!(vm, |_| libc::raise(libc::SIGSEGV));
});

crash_test!(trap_outside_tasks, SIGABRT, || {
    let _vm = Vm::new();
    // SAFETY: 戻らない
    unsafe { wasm_rt_trap(1) }
});

crash_test!(unknown_trap_code, SIGABRT, || {
    let vm = Vm::new();
    let _: Result<(), _> = vm.run(|_| unsafe { wasm_rt_trap(99) });
});

host_functions! {
    fn panicking(_argument: *mut c_void) {
        panic!("ホスト関数の不具合");
    }

    fn overflowing(_argument: *mut c_void) {
        // SAFETY: ホスト関数用の分を自分で使い切り、落ちることを確かめる
        unsafe { fx_recurse(u32::MAX) };
        Ok(())
    }

    fn trusting_the_guest(memory: *mut c_void) {
        // SAFETY: 範囲を検査せずに読み、落ちることを確かめる
        unsafe { fx_load8(memory.cast(), SIZE, 0) };
        Ok(())
    }

    fn trapping_directly(_argument: *mut c_void) {
        // SAFETY: 戻らない
        unsafe { wasm_rt_trap(1) }
    }
}

crash_test!(stack_overflow_in_a_host_function, SIGSEGV, || {
    let vm = Vm::new();
    let _ = run!(vm, |_| fx_callback(overflowing, ptr::null_mut()));
});

crash_test!(out_of_bounds_in_a_host_function, SIGSEGV, || {
    let vm = Vm::new();
    let _ = run!(vm, |m| fx_callback(trusting_the_guest, m.cast()));
});

// C から戻った後は、またホスト関数として扱う
crash_test!(out_of_bounds_after_calling_c, SIGSEGV, || {
    let _ = reenter(&Vm::new(), Call::NothingThenFault);
});

crash_test!(wasm_rt_trap_in_a_host_function, SIGABRT, || {
    let vm = Vm::new();
    let _ = run!(vm, |_| fx_callback(trapping_directly, ptr::null_mut()));
});

crash_test!(panic_does_not_unwind_through_c, SIGABRT, || {
    let vm = Vm::new();
    let _ = run!(vm, |_| fx_callback(panicking, ptr::null_mut()));
});

crash_test!(panic_in_the_task_body, SIGABRT, || {
    let vm = Vm::new();
    let _ = vm.run(|_| panic!("Task の不具合"));
});
