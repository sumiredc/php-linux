//! 全てのホスト関数を、ゲストが選べる限りの順番と値で呼ぶ。
//!
//! カーネルの代わりに [`Lab::play`] をタスクとして動かし、本物のスケジューラーで切り替える。入力のバイト列を操作の列として読み、
//! ゲストのメモリを書き換えながら、ホスト関数を呼ぶ。値ごとの正しい結果は、それぞれのモジュールのテストで確かめる。ここで
//! 欠陥とするのは次の物。
//!
//! - panic、範囲の外へのアクセス (`crate::hostile`)
//! - ホスト関数が、引数で指定されていない場所のゲストのメモリを書き換えた
//! - block が、条件を満たさない要求を成功させたか、イメージと違う内容を返した
//! - `fd_read` が、initrd かコンソールの入力と違う内容を返した
//! - 止まっていないタスクか、上限を超えるタスクに切り替えた
//! - 同じ入力の結果が変わる
//!
//! VM が止まるのは正しい動作で、そこで終わる。

use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::ops::Range;
use std::slice;

use super::*;
use crate::block::sample;
use crate::devices::{ABSENT, PROBES};
use crate::handle::Irq;
use crate::hostile::{Digest, Guard, Input, check};
use crate::vsock::VsockStream;

/// 引数は、最も多い関数に合わせる。余分な引数と、32 ビットの引数の上位は無視される
type Function = unsafe extern "C" fn(&Host, u64, u64, u64, u64, u64, u64, u64, u64, u64) -> u64;

const PAGES: u64 = 2;
const MAX_PAGES: u64 = 3;
const SIZE: u64 = PAGES * WASM_PAGE_SIZE;
const IRQ_WORD: u64 = 64;
const CMDLINE: usize = 100;
/// 1 つの入力で、写すか調べる量の目安。正しい要求だけでも、時間はいくらでもかけられるため
const WORK: u64 = 8 << 20;
const TASKS: usize = 4;
const STREAMS: usize = 20;
const INITRD: u32 = 4;

unsafe extern "C" {
    fn wasm_rt_grow_memory(memory: *mut RawMemory, delta_pages: u64) -> u64;
}

macro_rules! functions {
    ($($name:ident)*) => {{
        unsafe extern "C" {
            $(fn $name();)*
        }
        &[$((stringify!($name), $name as *const ())),*]
    }};
}

fn implemented() -> &'static [(&'static str, *const ())] {
    functions! {
        w2c_env_memory
        w2c_unkernel_kw_host_jit_caps
        w2c_unkernel_wasm_driver_block_info
        w2c_unkernel_wasm_driver_block_reap
        w2c_unkernel_wasm_driver_block_submit
        w2c_unkernel_wasm_driver_console_size
        w2c_unkernel_wasm_driver_vsock_init
        w2c_unkernel_wasm_driver_vsock_keep
        w2c_unkernel_wasm_driver_vsock_recv
        w2c_unkernel_wasm_driver_vsock_rx_len
        w2c_unkernel_wasm_driver_vsock_send
        w2c_unkernel_wasm_dump_stacktrace
        w2c_unkernel_wasm_switch_to
        w2c_wasi__snapshot__preview1_args_get
        w2c_wasi__snapshot__preview1_args_sizes_get
        w2c_wasi__snapshot__preview1_clock_time_get
        w2c_wasi__snapshot__preview1_fd_close
        w2c_wasi__snapshot__preview1_fd_filestat_get
        w2c_wasi__snapshot__preview1_fd_prestat_get
        w2c_wasi__snapshot__preview1_fd_read
        w2c_wasi__snapshot__preview1_fd_write
        w2c_wasi__snapshot__preview1_path_open
        w2c_wasi__snapshot__preview1_poll_oneoff
        w2c_wasi__snapshot__preview1_proc_exit
        w2c_wasi__snapshot__preview1_random_get
        w2c_wasi__snapshot__preview1_sched_yield
    }
}

fn functions() -> impl Iterator<Item = (&'static str, *const ())> {
    implemented().iter().chain(PROBES).chain(ABSENT).copied()
}

/// `w2c_` の後の、モジュール名を除いた名前
fn short(name: &str) -> &str {
    ["w2c_unkernel_wasm_", "w2c_wasi__snapshot__preview1_"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name)
}

/// 境目の値を多めに選ぶ。
fn value(input: &Input) -> u64 {
    const EDGES: [u64; 20] = [
        0,
        1,
        2,
        3,
        4,
        44,
        512,
        SIZE - 64,
        SIZE - 4,
        SIZE - 1,
        SIZE,
        SIZE + 1,
        (1 << 31) - 1,
        u32::MAX as u64 - 7,
        u32::MAX as u64,
        1 << 32,
        1 << 55,
        1 << 61,
        u64::MAX - 7,
        u64::MAX,
    ];
    match input.byte() % 4 {
        0 => input.pick(&EDGES),
        1 => u64::from(input.byte()),
        2 => u64::from(input.u32()) % (MAX_PAGES * WASM_PAGE_SIZE),
        _ => input.u64(),
    }
}

/// `libFuzzer` が選んだか、乱数の入力を 1 つ動かす。
pub fn run(data: &[u8]) {
    check(data, |data| Lab::new(data).run());
}

/// 1 つの入力のための VM
struct Lab<'a> {
    vm: Vm,
    _guard: Guard,
    input: Input<'a>,
    work: Cell<u64>,
    // タスクは途中で捨てられる。解放の要る値と借用は、タスクのスタックではなく、ここに置く
    streams: RefCell<Vec<VsockStream>>,
    before: RefCell<Vec<u8>>,
    writable: RefCell<Vec<Range<u64>>>,
    digest: RefCell<Digest>,
    /// 切り替えの後に、止まっているはずのタスク
    parked: RefCell<BTreeSet<u64>>,
    /// initrd のまだ読んでいない部分。閉じたら None
    initrd: RefCell<Option<VecDeque<u8>>>,
    /// コンソールに入力し、まだ読まれていない物
    stdin: RefCell<VecDeque<u8>>,
    /// 次に入力する文字。順番の違いに気付けるよう、1 つずつ変える
    typed: Cell<u8>,
    /// 最後の切り替えが、許される物だった
    switchable: Cell<bool>,
}

/// 場所によって違う内容
fn initrd() -> Vec<u8> {
    let byte = |at: u32| at.wrapping_mul(0x9e37_79b1).to_be_bytes()[0];
    (0..5000).map(byte).collect()
}

/// カーネルを起動していない VM
fn new_vm(broken_image: bool) -> (Vm, Guard) {
    let (memory, guard) = Guard::memory(PAGES, MAX_PAGES);
    let wasi = Wasi::new(vec![b'c'; CMDLINE], initrd());
    let mut host = Host::new(memory, Handle::new().unwrap(), wasi);
    host.image = Some(sample::shared(broken_image));
    host.set_irq_word(IRQ_WORD);
    (Vm::hostile(host, TASKS), guard)
}

/// カーネルの `_start` の代わりに、カーネルのスタックを決める。
///
/// # Safety
///
/// `kernel` は、instantiate の済んだ物であること。
pub(crate) unsafe fn set_stack(kernel: *mut RawKernel, top: u64) {
    // SAFETY: 呼び出し側の条件による。先頭の変数が __stack_pointer
    unsafe { (*kernel).globals[0] = top };
}

impl Vm {
    pub(crate) fn hostile(host: Host, max_tasks: usize) -> Self {
        let vm = Self {
            kernel: Kernel::new(),
            host: Box::new(host),
            runtime: Runtime::new().unwrap(),
            stacks: Stacks::new(max_tasks, TASK_STACK).unwrap(),
            max_tasks,
        };
        #[cfg(feature = "fuzzing")]
        crate::hostile::relay_faults();
        vm
    }

    /// カーネルの関数を 1 つ動かす。trap しても、それまでに書いたメモリは残る。`first` なら、その前にカーネルを用意する。
    pub(crate) fn call(&self, first: bool, function: unsafe extern "C" fn(*mut RawKernel)) -> Exit {
        let kernel = self.kernel.0.as_ptr();
        let host = (&raw const *self.host).cast();
        let task = self.task(move || {
            // SAFETY: self は、タスクを捨てるまで生きている
            unsafe {
                if first {
                    wasm2c_kernel_instantiate(kernel, host, host, host);
                }
                function(kernel);
            }
        });
        let fork = |_, _| Err(io::ErrorKind::Unsupported.into());
        self.schedule(task.unwrap(), fork).unwrap()
    }
}

impl<'a> Lab<'a> {
    fn new(data: &'a [u8]) -> Self {
        let input = Input::new(data);
        let (vm, guard) = new_vm(input.one_in(16));
        Self {
            vm,
            _guard: guard,
            input,
            work: Cell::new(0),
            streams: RefCell::default(),
            before: RefCell::default(),
            writable: RefCell::default(),
            digest: RefCell::new(Digest::new()),
            parked: RefCell::default(),
            initrd: RefCell::new(Some(initrd().into())),
            stdin: RefCell::default(),
            typed: Cell::new(0),
            switchable: Cell::new(true),
        }
    }

    fn run(self) -> Digest {
        let lab = (&raw const self).cast::<()>();
        let task = |previous: u64, next: u64| {
            self.vm.task(move || {
                // SAFETY: self は、タスクを全て捨てるまで生きている
                let lab = unsafe { &*lab.cast::<Lab>() };
                assert!(lab.switchable.get(), "作れないはずのタスク");
                lab.note(&[previous, next]);
                lab.play();
            })
        };
        let exit = self.vm.schedule(task(0, 1).unwrap(), task).unwrap();
        let mut digest = *self.digest.borrow();
        digest.add(format!("{exit:?}").as_bytes());
        digest.add(self.bytes());
        let tail = self.vm.host.handle.console_tail();
        assert!(tail.len() <= 64 * 1024);
        digest.add(&tail);
        digest
    }

    fn host(&self) -> &Host {
        &self.vm.host
    }

    fn note(&self, values: &[u64]) {
        let mut digest = self.digest.borrow_mut();
        for value in values {
            digest.add(&value.to_le_bytes());
        }
    }

    /// ゲストのメモリの全体。使う間は、ホスト関数を呼ばない
    fn bytes(&self) -> &[u8] {
        // SAFETY: アクセスできる範囲で、同時に書き換える者はいない
        unsafe { slice::from_raw_parts((*self.host().memory.as_ptr()).data, self.size() as usize) }
    }

    fn size(&self) -> u64 {
        self.host().memory.size()
    }

    /// 範囲の外なら、何もしない。
    fn put(&self, address: u64, bytes: &[u8]) {
        let _ = self.host().memory.write(address, bytes);
    }

    fn word(&self, address: u64) -> u64 {
        let word = self.host().memory.read_array(address, 0);
        word.map_or(0, u64::from_le_bytes)
    }

    fn half(&self, address: u64) -> u32 {
        self.host().memory.read_u32(address).unwrap_or(0)
    }

    /// タスク 1 つの本体。続きの入力を、動いているタスクが順に読む。
    fn play(&self) {
        while !self.input.is_empty() && self.work.get() < WORK {
            self.step();
        }
        self.host().suspend(Event::Exit(1));
    }

    fn step(&self) {
        let input = &self.input;
        match input.byte() % 16 {
            0..=3 => {
                let index = input.below(implemented().len() + PROBES.len() + ABSENT.len());
                let (name, _) = functions().nth(index).unwrap();
                self.call(name, [(); 9].map(|()| value(input)));
            }
            4 => {
                let address = value(input);
                for at in 0..u64::from(input.byte() % 8) {
                    self.put(address.wrapping_add(8 * at), &value(input).to_le_bytes());
                }
            }
            5 => {
                let (address, bytes) = (value(input), input.take::<32>());
                self.put(address, &bytes);
            }
            6 | 7 => self.block(),
            8 => self.iovecs(),
            9 => self.poll(),
            10 => {
                self.put(256, b"initrd");
                let path = [value(input), 256][usize::from(input.byte() % 2)];
                let len = [6, value(input)][usize::from(input.one_in(8))];
                let args = [3, 0, path, len, 0, 0, 0, 0, value(input)];
                self.call("w2c_wasi__snapshot__preview1_path_open", args);
            }
            11 => self.outside(),
            12 => self.packet(),
            13 => {
                let task = |choice: u8| u64::from(choice % 8);
                let (previous, next) = (task(input.byte()), task(input.byte()));
                let flags = input.byte();
                let args = [previous, next, (flags & 1).into(), (flags >> 7).into()];
                self.call("w2c_unkernel_wasm_switch_to", pad(args));
            }
            14 => {
                // 今のカーネルは呼ばないが、変換後の C にはありうる
                let delta = value(input);
                // SAFETY: メモリは生きている
                let old = unsafe { wasm_rt_grow_memory(self.host().memory.as_ptr(), delta) };
                self.note(&[old]);
            }
            _ => {
                // カーネルが、fork を断ったときに出す文言。分かれて書かれることもある
                let text = b"cgroup: fork rejected by pids controller in ";
                let cut = u32::from(input.byte()) % 64;
                self.put(1024, text);
                for (at, part) in [(1024, cut), (1024 + cut, 44_u32.saturating_sub(cut))] {
                    self.put(2048, &[at.to_le_bytes(), part.to_le_bytes()].concat());
                    let args = pad([1, 2048, 1, 2056]);
                    self.call("w2c_wasi__snapshot__preview1_fd_write", args);
                }
            }
        }
    }

    /// `struct kwblk_req`
    fn block(&self) {
        let input = &self.input;
        let at = if input.one_in(8) { value(input) } else { 4096 };
        let shape = input.byte();
        let count = match shape % 8 {
            0 => 128 + shape / 128,
            other => other,
        };
        let same = shape & 8 != 0;
        let mut total = 0_u64;
        let mut segment = (0, 0);
        for index in 0..u64::from(count) {
            if index == 0 || !same {
                let len = match input.byte() {
                    byte @ 0..=199 => 512 * u64::from(byte % 32 + 1),
                    _ => value(input),
                };
                segment = (value(input), len);
            }
            let address = at.wrapping_add(32 + 16 * index);
            self.put(address, &segment.0.to_le_bytes());
            self.put(address.wrapping_add(8), &segment.1.to_le_bytes());
            total = total.wrapping_add(segment.1);
        }
        let sector = match input.byte() {
            byte @ 0..=127 => byte.into(),
            // イメージの終わりの前後
            byte @ 128..=199 => {
                (sample::SIZE / 512 + 36 - u64::from(byte - 128)).saturating_sub(total / 512)
            }
            _ => value(input),
        };
        let odd = input.byte();
        let bytes = if odd & 1 == 0 { total } else { value(input) };
        let count = if odd & 2 == 0 {
            count.into()
        } else {
            value(input)
        };
        let kind = [odd >> 5, 0][usize::from(odd & 4 == 0)];
        let device = [odd >> 3 & 3, 0][usize::from(odd & 4 == 0)];
        self.put(at, &[device, 0, 0, 0, kind, 0, 0, 0]);
        for (offset, value) in [(8, sector), (16, bytes), (24, count)] {
            self.put(at.wrapping_add(offset), &value.to_le_bytes());
        }
        self.call("w2c_unkernel_wasm_driver_block_submit", pad([at]));
    }

    fn iovecs(&self) {
        let input = &self.input;
        let table = if input.one_in(8) { value(input) } else { 8192 };
        let count = input.byte() % 5;
        for index in 0..u64::from(count) {
            let iovec = (value(input) as u32, value(input) as u32);
            let address = table.wrapping_add(8 * index);
            self.put(address, &iovec.0.to_le_bytes());
            self.put(address.wrapping_add(4), &iovec.1.to_le_bytes());
        }
        let count = if input.one_in(8) {
            value(input)
        } else {
            count.into()
        };
        let (name, fd) = input.pick(&[
            ("w2c_wasi__snapshot__preview1_fd_read", 0),
            ("w2c_wasi__snapshot__preview1_fd_read", 4),
            ("w2c_wasi__snapshot__preview1_fd_write", 1),
            ("w2c_wasi__snapshot__preview1_fd_write", 2),
        ]);
        self.call(name, pad([fd, table, count, value(input)]));
    }

    fn poll(&self) {
        let input = &self.input;
        let count = input.byte() % 18;
        for index in 0..u64::from(count) {
            let at = 12288 + 48 * index;
            self.put(at + 8, &[input.byte() % 4]);
            self.put(at + 16, &[input.byte() % 5, 0, 0, 0]);
            self.put(at + 24, &value(input).to_le_bytes());
            self.put(at + 40, &[input.byte() % 2]);
        }
        let args = pad([12288, value(input), count.into(), value(input)]);
        self.call("w2c_wasi__snapshot__preview1_poll_oneoff", args);
    }

    /// 別のスレッドがすること
    fn outside(&self) {
        let input = &self.input;
        let handle = &self.host().handle;
        let mut streams = self.streams.borrow_mut();
        match input.byte() % 6 {
            0 => {
                let next = |_| self.typed.replace(self.typed.get().wrapping_add(1));
                let bytes: Vec<u8> = (0..input.byte()).map(next).collect();
                handle.console_input(&bytes);
                self.stdin.borrow_mut().extend(bytes);
            }
            1 | 2 if streams.len() < STREAMS => {
                if let Ok(stream) = handle.connect(1022) {
                    streams.push(stream);
                }
            }
            3 if !streams.is_empty() => {
                let index = input.below(streams.len());
                streams.swap_remove(index);
            }
            4 => handle.raise_irq(Irq::Vsock),
            _ => self.put(IRQ_WORD, &[0; 4]),
        }
    }

    /// 接続に合う `struct virtio_vsock_hdr` を作り、送る。状態の細かい確認は `vsock/hostile.rs` で行う。
    fn packet(&self) {
        let input = &self.input;
        let (at, data) = (16384, value(input));
        let len = input.pick(&[0, 1, 300, 65536, 65537]);
        for (offset, value) in [
            (0, 3),
            (8, 2),
            (16, 1022 | (49152 + u64::from(input.byte() % 32)) << 32),
            (24, len | 1 << 32 | u64::from(input.byte() % 9) << 48),
            (32, u64::from(input.byte() % 4) | 1 << 50),
            (40, 0),
        ] {
            self.put(at + offset, &value.to_le_bytes());
        }
        self.call("w2c_unkernel_wasm_driver_vsock_send", pad([at, data, len]));
    }

    /// ホスト関数を 1 つ呼び、書き換えた場所を確かめる。
    fn call(&self, name: &'static str, args: [u64; 9]) {
        let (_, function) = functions().find(|(other, _)| *other == name).unwrap();
        // SAFETY: どれも extern "C" の関数で、引数は整数だけ
        let function: Function = unsafe { mem::transmute(function) };
        let host = self.host();
        let name = short(name);
        // 実際の引数は 32 ビット
        let low = args.map(|arg| u64::from(arg as u32));
        if name == "poll_oneoff" {
            self.tame_clocks(low[0], low[2]);
            // 起こす者がいないと、期限のない待機は終わらない
            host.handle.raise_irq(Irq::Console);
            if self.input.byte().is_multiple_of(2) {
                host.handle.take_irqs();
            }
        }
        let invoke = || {
            let [a, b, c, d, e, f, g, h, i] = args;
            // SAFETY: host は生きている。ホスト関数は、他の引数がどんな値でも安全でなければならない
            unsafe { function(host, a, b, c, d, e, f, g, h, i) }
        };
        if name == "driver_block_submit" {
            self.work
                .set(self.work.get() + self.word(args[0].saturating_add(16)).min(1 << 19));
        }
        if name == "switch_to" {
            let ([previous, next, ..], [_, _, is_new, is_dead, ..]) = (args, low);
            {
                let mut parked = self.parked.borrow_mut();
                if is_dead == 0 {
                    parked.insert(previous);
                }
                let was_parked = parked.remove(&next);
                let has_room = parked.len() < TASKS;
                self.switchable
                    .set(if is_new != 0 { has_room } else { was_parked });
            }
            // 戻るまでに、他のタスクが動く
            let previous = invoke();
            assert!(self.switchable.get(), "止まっていないタスクに切り替えた");
            self.note(&[previous]);
            return;
        }
        self.prepare(name, args, low);
        let read = (name == "fd_read").then(|| self.expect_read(low));
        let request = (name == "driver_block_submit").then(|| Request::read(self, args[0]));
        let result = invoke();
        // 断った要求は、途中までも書かない。イメージを読めなければ (EIO)、それまでの分は書かれている
        if name == "driver_block_submit" && ![0, -5].contains(&(result as i32)) {
            self.writable.borrow_mut().clear();
        }
        if let Some((memory, succeeds)) = read {
            assert_eq!(result as u32 == 0, succeeds, "fd_read の成否が違う");
            assert!(memory == self.bytes(), "fd_read の内容か場所が違う");
        } else {
            self.verify(name);
        }
        match name {
            "path_open" if result as u32 == 0 => {
                *self.initrd.borrow_mut() = Some(initrd().into());
            }
            "fd_close" if result as u32 == 0 => *self.initrd.borrow_mut() = None,
            // 途中で範囲を外れても、それまでの分は書かれている
            "random_get" => self.scrub(low[0], low[1].min(self.size())),
            "clock_time_get" if result as u32 == 0 => self.scrub(low[2], 8),
            _ => {}
        }
        if let Some(request) = request
            && result as u32 == 0
        {
            request.check(self);
        }
        // ポインタを返す関数と、値を返さない関数がある
        if !matches!(name, "w2c_env_memory" | "dump_stacktrace") {
            self.note(&[u64::from(result as u32)]);
        }
    }

    /// `fd_read` の後の、あるべきメモリと、成功するか。読んだ内容が、後の iovec を書き換えることもある。
    fn expect_read(&self, [fd, table, count, read, ..]: [u64; 9]) -> (Vec<u8>, bool) {
        let mut memory = self.bytes().to_vec();
        let (mut initrd, mut stdin) = (self.initrd.borrow_mut(), self.stdin.borrow_mut());
        let mut nothing = VecDeque::new();
        let source = match fd as u32 {
            0 => Some(&mut *stdin),
            // 読む所がなければ、閉じていることは調べない
            INITRD if count == 0 => Some(&mut nothing),
            INITRD => initrd.as_mut(),
            _ => None,
        };
        let done = source.filter(|_| count <= 1024).and_then(|source| {
            let mut total = 0;
            for index in 0..count {
                let at = (table + 8 * index) as usize;
                let half = |at: usize| Some(u32::from_le_bytes(*memory.get(at..)?.first_chunk()?));
                let (address, len) = (half(at)? as usize, half(at + 4)? as usize);
                let size = len.min(source.len());
                let target = memory.get_mut(address..address + size);
                // コンソールの入力は、渡す場所がなくても失われる
                if target.is_some() || fd == 0 {
                    let bytes: Vec<u8> = source.drain(..size).collect();
                    target?.copy_from_slice(&bytes);
                } else {
                    return None;
                }
                total += size as u32;
                if size < len {
                    break;
                }
            }
            if fd == 0 && total == 0 && count > 0 {
                return None;
            }
            let target = memory.get_mut(read as usize..)?.first_chunk_mut()?;
            *target = total.to_le_bytes();
            Some(())
        });
        let succeeds = done.is_some();
        (memory, succeeds)
    }

    /// 書いてよい範囲と、今のメモリを控える。
    fn prepare(&self, name: &str, args: [u64; 9], low: [u64; 9]) {
        let mut writable = self.writable.borrow_mut();
        writable.clear();
        let mut allow = |address: u64, len: u64| {
            let end = address.saturating_add(len).min(self.size());
            if address < end {
                writable.push(address..end);
            }
        };
        match name {
            "args_get" => {
                allow(low[0], 8);
                allow(low[1], 8 + CMDLINE as u64 + 1);
            }
            "args_sizes_get" => {
                allow(low[0], 4);
                allow(low[1], 4);
            }
            "clock_time_get" => {
                allow(IRQ_WORD, 4);
                allow(low[2], 8);
            }
            "sched_yield" => allow(IRQ_WORD, 4),
            "random_get" => allow(low[0], low[1]),
            "fd_filestat_get" => allow(low[1], 64),
            "fd_prestat_get" => allow(low[1], 8),
            "path_open" => allow(low[8], 4),
            "fd_write" => {
                allow(low[3], 4);
                let lengths = (0..low[2].min(1024)).map(|index| self.half(low[1] + 8 * index + 4));
                let work: u64 = lengths.map(|len| u64::from(len).min(self.size())).sum();
                self.work.set(self.work.get() + work);
            }
            "poll_oneoff" => {
                allow(IRQ_WORD, 4);
                allow(low[1], 32 * low[2].min(16));
                allow(low[3], 4);
            }
            "driver_block_info" => allow(args[1], 16),
            "driver_block_submit" => {
                let count = u64::from(self.half(args[0].saturating_add(24))).min(128);
                for index in 0..count {
                    let at = args[0].saturating_add(32 + 16 * index);
                    allow(self.word(at), self.word(at.saturating_add(8)));
                }
            }
            "driver_vsock_recv" => allow(args[0], low[1]),
            "dump_stacktrace" => {
                self.put(args[0], &[0xff]);
                allow(args[0], args[1].min(1));
            }
            _ => {}
        }
        let mut before = self.before.borrow_mut();
        before.clear();
        before.extend_from_slice(self.bytes());
    }

    fn verify(&self, name: &str) {
        let (mut before, now) = (self.before.borrow_mut(), self.bytes());
        for range in self.writable.borrow().iter() {
            let range = range.start as usize..range.end as usize;
            before[range.clone()].copy_from_slice(&now[range]);
        }
        if *before != now {
            let at = before.iter().zip(now).position(|(a, b)| a != b);
            panic!("{name}: 指定されていない場所 {at:#x?} を書き換えた");
        }
    }

    /// 実行ごとに変わる値を消す。残すと、後の動作が変わり、同じ入力でも再現しない。
    fn scrub(&self, address: u64, len: u64) {
        for at in (address..address + len).step_by(256) {
            self.put(at, &[0x5a; 256][..(address + len - at).min(256) as usize]);
        }
    }

    /// 実行の速さや日時で結果が変わる期限を、十分に先へ延ばす。
    fn tame_clocks(&self, base: u64, count: u64) {
        const MONTH: u64 = 30 * 86400 * 1_000_000_000;
        for index in 0..count.min(16) {
            let at = base + 48 * index;
            let field = |offset| self.word(at + offset);
            let (tag, id, timeout) = (field(8) as u8, field(16) as u32, field(24));
            let absolute = field(40) & 1 != 0;
            // 期限を過ぎているか、当分来ないかが、いつ動かしても同じになる範囲
            let steady = match (absolute, id) {
                (false, _) | (true, 1..=3) => timeout == 0 || timeout >= MONTH,
                // 1970 年からのナノ秒。2020 年から 2100 年ごろまでは変わりうる
                _ => !(1_577_000_000_000_000_000..4_100_000_000_000_000_000).contains(&timeout),
            };
            if tag == 0 && !steady {
                self.put(at + 24, &(timeout | 1 << 62).to_le_bytes());
            }
        }
    }
}

fn pad<const N: usize>(args: [u64; N]) -> [u64; 9] {
    let mut padded = [0; 9];
    padded[..N].copy_from_slice(&args);
    padded
}

/// 呼ぶ前に読んだ、block の要求。製品のコードとは別に、成功してよい条件を書く
#[derive(Clone, Copy)]
struct Request {
    device: u32,
    kind: u32,
    sector: u64,
    bytes: u64,
    count: u32,
    segments: [(u64, u64); 128],
}

impl Request {
    fn read(lab: &Lab, at: u64) -> Self {
        let mut segments = [(0, 0); 128];
        for (index, segment) in segments.iter_mut().enumerate() {
            let address = at.saturating_add(32 + 16 * index as u64);
            *segment = (lab.word(address), lab.word(address.saturating_add(8)));
        }
        Self {
            device: lab.half(at),
            kind: lab.half(at.saturating_add(4)),
            sector: lab.word(at.saturating_add(8)),
            bytes: lab.word(at.saturating_add(16)),
            count: lab.half(at.saturating_add(24)),
            segments,
        }
    }

    /// 成功した要求を確かめる。
    fn check(&self, lab: &Lab) {
        assert_eq!(
            (self.device, self.kind),
            (0, 0),
            "ない装置か、読み取り以外の要求が成功した"
        );
        assert!((1..=128).contains(&self.count), "セグメントの数");
        assert!((1..=512 * 1024).contains(&self.bytes) && self.bytes.is_multiple_of(512));
        let start = u128::from(self.sector) * 512;
        let end = start + u128::from(self.bytes);
        assert!(end <= sample::SIZE.into(), "イメージの外を読めた");
        let segments = &self.segments[..self.count as usize];
        let total: u128 = segments.iter().map(|(_, len)| u128::from(*len)).sum();
        assert_eq!(total, self.bytes.into(), "長さの合計が違う");
        // 後のセグメントが上に書いた所は比べない
        let mut position = start as usize;
        for (index, &(address, len)) in segments.iter().enumerate() {
            let covered = segments[index + 1..]
                .iter()
                .any(|&(other, other_len)| other < address + len && address < other + other_len);
            if !covered {
                let data = &lab.bytes()[address as usize..][..len as usize];
                assert!(sample::is_content(position, data), "イメージの内容と違う");
            }
            position += len as usize;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hostile::tests::{fill_random, smoke};

    const ROUNDS: usize = 3000;
    /// ゲストの構造体の代わりに、不規則な値で埋める範囲
    const FILLED: u64 = 512;

    /// カーネルの import の名前。
    fn imports() -> BTreeSet<&'static str> {
        include_str!("../../../../kernel/out/include/kernel.h")
            .lines()
            .filter_map(|line| line.split_once("(struct w2c_")?.0.rsplit(' ').next())
            .filter(|name| name.starts_with("w2c_"))
            .collect()
    }

    #[test]
    fn every_import_is_covered() {
        let names: BTreeSet<_> = functions().map(|(name, _)| name).collect();
        let missing: Vec<_> = names.symmetric_difference(&imports()).copied().collect();
        assert!(
            missing.is_empty(),
            "カーネルの import と、試す関数が違う: {missing:?}"
        );
    }

    /// 1 つの関数を、止まるまで何度も呼ぶ。止まってよい関数は決まっている。
    #[test]
    fn no_argument_breaks_a_host_function() {
        for (name, address) in functions() {
            // SAFETY: どれも extern "C" の関数で、引数は整数だけ
            let function: Function = unsafe { mem::transmute(address) };
            let (vm, _guard) = new_vm(false);
            let handle = vm.host.handle.clone();
            // 後から切断を送る接続と、読めるパケットを用意する
            let _stream = handle.connect(1022).unwrap();
            let host = &raw const *vm.host;
            let first = vm.task(move || {
                // SAFETY: vm は、タスクを捨てるまで生きている
                let host = unsafe { &*host };
                let mut random = 0x9e37_79b9_7f4a_7c15;
                let mut bytes = [0; 1024];
                for _ in 0..ROUNDS {
                    fill_random(&mut random, &mut bytes);
                    let input = Input::new(&bytes);
                    for at in 0..FILLED / 8 {
                        let word = value(&input).to_le_bytes();
                        host.memory.write_array(0_u64, at, &word).unwrap();
                    }
                    // 期限のない poll_oneoff も戻るようにする
                    host.handle.raise_irq(Irq::Console);
                    let [a, b, c, d, e, f, g, h, i] = [(); 9].map(|()| value(&input));
                    // SAFETY: host は生きている。ホスト関数は、他の引数がどんな値でも安全でなければならない
                    unsafe { function(host, a, b, c, d, e, f, g, h, i) };
                }
            });
            let mut task = first.unwrap();
            let mut switches = 0;
            let end = loop {
                match vm.runtime.resume(&mut task, &vm.host.memory) {
                    Step::Yield(Event::Switch(_)) => switches += 1,
                    Step::Yield(Event::Exit(_)) => break "exit",
                    Step::Yield(Event::ForkRejected) => break "fork rejected",
                    Step::Yield(Event::Violation(text)) => panic!("{name}: {text}"),
                    Step::Trap(Trap::Unreachable) => break "trap",
                    Step::Trap(trap) => panic!("{name}: {trap:?}"),
                    Step::Done => break "done",
                }
            };
            let is_absent = ABSENT.iter().any(|(absent, _)| *absent == name);
            let expected = match short(name) {
                "proc_exit" => "exit",
                _ if is_absent => "trap",
                _ => "done",
            };
            assert_eq!(end, expected, "{name}");
            let is_switch = short(name) == "switch_to";
            assert_eq!(switches, if is_switch { ROUNDS } else { 0 }, "{name}");
            // 用意しない関数は、理由をコンソールに残す
            let console = String::from_utf8_lossy(&handle.console_tail()).into_owned();
            assert_eq!(console.contains(name), is_absent, "{name}");
        }
    }

    #[test]
    fn no_sequence_of_calls_breaks_the_host() {
        smoke("host_calls", 1000, run);
    }
}
