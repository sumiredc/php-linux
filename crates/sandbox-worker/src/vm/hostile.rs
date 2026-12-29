//! 全てのホスト関数を、ゲストが選べる限りの値で呼ぶ。
//!
//! 線形メモリは 2 ページだけで、その後ろは予約の終わりまでアクセスできない。範囲の検査が漏れていると、
//! ホスト関数の中のアクセス違反としてプロセスごと落ちる。panic も同じ。値ごとの正しい結果は、それぞれの
//! モジュールのテストで確かめる。

use std::collections::BTreeSet;

use super::*;
use crate::devices::{ABSENT, PROBES};
use crate::handle::Irq;

/// 引数は、最も多い関数に合わせる。余分な引数と、32 ビットの引数の上位は無視される
type Function = unsafe extern "C" fn(&Host, u64, u64, u64, u64, u64, u64, u64, u64, u64);

const PAGES: u64 = 2;
const ROUNDS: usize = 3000;
/// ゲストの構造体の代わりに、不規則な値で埋める範囲
const FILLED: u64 = 512;

macro_rules! functions {
    ($($name:ident)*) => {{
        unsafe extern "C" {
            $(fn $name();)*
        }
        [$((stringify!($name), $name as *const ())),*]
    }};
}

struct Rng(u64); // xorshift64

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// 境目の値を多めに選ぶ。
    fn value(&mut self) -> u64 {
        const SIZE: u64 = PAGES * WASM_PAGE_SIZE;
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
        let random = self.next();
        match random % 4 {
            0 | 1 => EDGES[(random >> 8) as usize % EDGES.len()],
            2 => (random >> 8) % FILLED,
            _ => random,
        }
    }
}

fn call(host: &Host, function: Function, rng: &mut Rng) {
    for at in 0..FILLED / 8 {
        let word = rng.value().to_le_bytes();
        host.memory.write_array(0_u64, at, &word).unwrap();
    }
    // 期限のない poll_oneoff も戻るようにする
    host.handle.raise_irq(Irq::Console);
    let mut value = || rng.value();
    let [a, b, c, d, e, f, g, h, i] = [(); 9].map(|()| value());
    // SAFETY: host は生きている。ホスト関数は、他の引数がどんな値でも安全でなければならない
    unsafe { function(host, a, b, c, d, e, f, g, h, i) };
}

/// カーネルの import の名前。
fn imports() -> BTreeSet<&'static str> {
    include_str!("../../../../kernel/out/include/kernel.h")
        .lines()
        .filter_map(|line| line.split_once("(struct w2c_")?.0.rsplit(' ').next())
        .filter(|name| name.starts_with("w2c_"))
        .collect()
}

#[test]
fn no_argument_breaks_a_host_function() {
    let implemented = functions! {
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
    };
    let all = || implemented.iter().chain(PROBES).chain(ABSENT);
    let names: BTreeSet<_> = all().map(|(name, _)| *name).collect();
    let missing: Vec<_> = names.symmetric_difference(&imports()).copied().collect();
    assert!(
        missing.is_empty(),
        "カーネルの import と、試す関数が違う: {missing:?}"
    );

    let runtime = Runtime::new().unwrap();
    for &(name, address) in all() {
        // SAFETY: どれも extern "C" の関数で、引数は整数だけ
        let function: Function = unsafe { mem::transmute(address) };
        let handle = Handle::new().unwrap();
        // 後から切断を送る接続と、読めるパケットを用意する
        let _stream = handle.connect(1022).unwrap();
        let memory = Memory::new(PAGES, PAGES).unwrap();
        let wasi = Wasi::new(vec![b'c'; 100], vec![b'i'; 5000]);
        let mut host = Box::new(Host::new(memory, handle, wasi));
        host.image = Some(crate::block::tests::image());
        let shared = &raw const *host;
        // SAFETY: host は task より長く生きる。body は、捨てられて困る値を持たない
        let mut task = unsafe {
            Task::new(Stack::new(TASK_STACK).unwrap(), move |suspender| {
                let host = &*shared;
                host.suspender.set(Some(NonNull::from(suspender).cast()));
                let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
                for _ in 0..ROUNDS {
                    call(host, function, &mut rng);
                }
            })
        };
        let mut switches = 0;
        let end = loop {
            match runtime.resume(&mut task, &host.memory) {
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
        let expected = match name {
            "w2c_wasi__snapshot__preview1_proc_exit" => "exit",
            _ if is_absent => "trap",
            _ => "done",
        };
        assert_eq!(end, expected, "{name}");
        let is_switch = name == "w2c_unkernel_wasm_switch_to";
        assert_eq!(switches, if is_switch { ROUNDS } else { 0 }, "{name}");
        // 用意しない関数は、理由をコンソールに残す
        let console = String::from_utf8_lossy(&host.handle.console_tail()).into_owned();
        assert_eq!(console.contains(name), is_absent, "{name}");
    }
}
