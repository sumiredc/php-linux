//! JIT につなぐ 4 つの関数を、壊れた引数、`kw_cpu`、`kw_regs`、ページテーブルと、任意のゲストのコードで呼ぶ。
//!
//! 変換と検証の中身は `sandbox-jit` の対象が試す。ここでは、ゲストのメモリを読む所 (`guest.rs`、`tlb.rs`、`engine.rs`) と、
//! できた機械語のアクセスが、線形メモリに収まることを見る。結果が kwemu と同じことは `differential.rs` で確かめる。

use std::sync::OnceLock;

use super::contract::*;
use super::*;
use crate::handle::{Handle, Irq};
use crate::hostile::{Digest, Guard, Input, check};
use crate::memory::WASM_PAGE_SIZE;
use crate::vm::hostile::set_stack;
use crate::vm::{Exit, Vm};
use crate::wasi::Wasi;

const PAGE: u64 = 4096;
const MIB: u64 = 1 << 20;
/// 始めの 11 MiB ほどは、カーネルのデータと `kw_cpu` (9 MiB)
const SIZE: u64 = 22 * MIB;
/// カーネルの物ではない `kw_cpu`。手前はカーネルのスタックにする
const OTHER_CPU: u64 = 12 * MIB;
const SCRATCH: u64 = 32;
const BASE: u64 = SIZE - SCRATCH * PAGE;
/// 1 回の `kw_run` の命令数の上限。ゲストが計算を続けるのは欠陥ではない
const MAX_BUDGET: u64 = 1024;
const RUNS: u32 = 64;

// 使う範囲の中のページ
const TABLES: u64 = 0;
const REGS: u64 = 3;
const IRQ: u64 = 4;
const CODE: u64 = 8;
const DATA: u64 = 12;
/// ページテーブルなど、ゲストのコードには書かせないページの数
const PRIVATE: u64 = CODE;
/// ゲストの番地。`CODE` からの 7 ページと、最後のページを、ここから順に見せる
const LOW: u64 = 0x40_0000;
const ALL: u64 =
    PTE_VALID | PTE_READ | PTE_WRITE | PTE_EXECUTE | PTE_USER | PTE_ACCESSED | PTE_DIRTY;

unsafe extern "C" {
    /// カーネルが起動時に呼ぶ、`kw_cpu` の初期化
    fn w2c_kernel_kw_cpu_setup(kernel: *mut RawKernel) -> u32;
}

thread_local! {
    /// 今の入力。カーネルの入口の関数には、引数を渡せない
    static CURRENT: Cell<Option<(*const Lab, Digest)>> = const { Cell::new(None) };
}

struct Lab {
    data: Vec<u8>,
    cpu: u64,
}

/// libFuzzer が選んだか、乱数の入力を 1 つ動かす。
pub fn run(data: &[u8]) {
    check(data, |data| {
        let (digest, stats) = emulate(data);
        // 変換器の不具合は、検証器が断って kwemu が代わりに動かすため、結果には現れない
        assert_eq!(stats.refused, 0, "変換した機械語を、検証器が断った");
        digest
    });
}

fn emulate(data: &[u8]) -> (Digest, JitStats) {
    // カーネルの中の `kw_cpu` の場所。kw_set_pgd だけは、引数ではなく、この場所に書く
    static CPU: OnceLock<u64> = OnceLock::new();
    let lab = Lab {
        data: data.to_vec(),
        cpu: *CPU.get_or_init(find_cpu),
    };
    CURRENT.set(Some((&raw const lab, Digest::new())));
    let settings = match data.first() {
        Some(byte) if byte % 4 == 0 => JitSettings::REPEATED,
        _ => JitSettings::FIRST_RUN,
    };
    let (exit, stats) = boot(settings, play);
    let (_, mut digest) = CURRENT.take().unwrap();
    digest.add(format!("{exit:?} {stats:?}").as_bytes());
    (digest, stats)
}

fn boot(settings: JitSettings, entry: unsafe extern "C" fn(*mut RawKernel)) -> (Exit, JitStats) {
    let pages = SIZE / WASM_PAGE_SIZE;
    let (memory, _guard) = Guard::memory(pages, pages);
    let handle = Handle::new().unwrap();
    let mut host = Host::new(memory, handle.clone(), Wasi::new(Vec::new(), Vec::new()));
    host.jit = Some(Jit::new(settings).unwrap());
    let vm = Vm::hostile(host, 1);
    // 初期化の最後の printk は、起動していないカーネルでは trap する。kw_cpu は、その前に使える状態になっている
    vm.call(true, setup);
    let exit = vm.call(false, entry);
    (exit, handle.jit_stats())
}

unsafe extern "C" fn setup(kernel: *mut RawKernel) {
    // SAFETY: instantiate の後に、タスクの中で呼ばれる
    unsafe {
        set_stack(kernel, OTHER_CPU);
        w2c_kernel_kw_cpu_setup(kernel);
    }
}

fn find_cpu() -> u64 {
    const MARK: u64 = 0x5bd1_e995_9e37_79b9;
    thread_local! {
        static FOUND: Cell<u64> = const { Cell::new(0) };
    }
    unsafe extern "C" fn entry(kernel: *mut RawKernel) {
        // SAFETY: タスクの中で呼ばれる
        let host = unsafe {
            w2c_kernel_kw_set_pgd(kernel, MARK);
            host(kernel)
        };
        let mark = |at: &u64| host.memory.read_array(*at, 0) == Ok(MARK.to_le_bytes());
        let at = (0..SIZE).step_by(8).find(mark).expect("kw_cpu がある");
        FOUND.set(at - PGD);
        host.suspend(Event::Exit(0));
    }
    boot(JitSettings::NEVER, entry);
    let cpu = FOUND.get();
    assert!(cpu + CPU_SIZE < OTHER_CPU, "kw_cpu が、使う範囲に重なる");
    cpu
}

unsafe extern "C" fn play(kernel: *mut RawKernel) {
    // SAFETY: instantiate の後に呼ばれる
    unsafe { set_stack(kernel, OTHER_CPU) };
    let (lab, mut digest) = CURRENT.get().unwrap();
    // SAFETY: run が、VM が止まるまで持っている
    let lab = unsafe { &*lab };
    // SAFETY: タスクの中で呼ばれる
    let host = unsafe { host(kernel) };
    let player = Player {
        kernel,
        host,
        cpu: lab.cpu,
        input: Input::new(&lab.data),
    };
    player.input.byte();
    player.prepare();
    let mut runs = 0;
    while !player.input.is_empty() && runs < RUNS {
        if let Some(kind) = player.step() {
            runs += 1;
            digest.add(&[kind as u8]);
            digest.add(&player.word(player.page(REGS) + PC).to_le_bytes());
            digest.add(&player.word(lab.cpu + ICOUNT).to_le_bytes());
            CURRENT.set(Some((lab, digest)));
        }
    }
    host.suspend(Event::Exit(0));
}

struct Player<'a> {
    kernel: *mut RawKernel,
    host: &'a Host,
    cpu: u64,
    input: Input<'a>,
}

impl Player<'_> {
    fn page(&self, page: u64) -> u64 {
        BASE + PAGE * page
    }

    fn put(&self, address: u64, value: u64) {
        let _ = self.host.memory.write(address, &value.to_le_bytes());
    }

    fn word(&self, address: u64) -> u64 {
        let word = self.host.memory.read_array(address, 0);
        word.map_or(0, u64::from_le_bytes)
    }

    /// 契約の照合を通り、機械語まで進める状態にする。
    fn prepare(&self) {
        self.put(self.cpu + PHYS_BASE, 0);
        self.put(self.cpu + IRQ_PENDING, self.page(IRQ));
        self.put(self.cpu + MONITOR_ADDRESS, u64::MAX);
        self.host.set_irq_word(self.page(IRQ));
        let table = |page| (self.page(page) >> 12) << 10;
        // phys_base を 8 か 2048 ずらしても、最後の段までたどれるようにする
        for shift in [0, 8, 2048] {
            let last = self.page(TABLES + 2) + 8 * (LOW >> 21);
            self.put(self.page(TABLES) + shift, table(TABLES + 1) | PTE_VALID);
            self.put(self.page(TABLES + 1) + shift, table(TABLES + 2) | PTE_VALID);
            self.put(last + shift, table(TABLES + 5) | PTE_VALID);
        }
        for page in 0..8 {
            for shift in [0, 2048] {
                let at = self.page(TABLES + 5) + 8 * page + shift;
                // 最後は、線形メモリの終わりのページにする
                let target = if page == 7 { SCRATCH - 1 } else { CODE + page };
                self.put(at, table(target) | ALL);
            }
        }
        let regs = self.page(REGS);
        for register in 0..32 {
            // よく使う X8 は、ページの後ろ半分を指す
            let place = LOW + PAGE * (DATA - CODE) + 264 * register % PAGE;
            self.put(regs + 8 * register, place);
        }
        self.put(regs + PC, LOW);
        let count = self.input.byte() % 32;
        for index in 0..u64::from(count) {
            let at = self.page(CODE) + 4 * index;
            self.put_code(at);
            // phys_base を 2048 ずらしても、同じ命令を動かす
            let word = self.host.memory.read_u32(at).unwrap();
            self.host.memory.write_u32(at + 2048, word).unwrap();
        }
        // SAFETY: タスクの中で呼ばれる
        unsafe { w2c_kernel_kw_set_pgd(self.kernel, self.page(TABLES)) };
    }

    fn put_code(&self, address: u64) {
        const COMMON: [u32; 22] = [
            0xf940_0106, // ldr x6, [x8]
            0xf900_0106, // str x6, [x8]
            0xa940_0906, // ldp x6, x2, [x8]
            0xa900_0906, // stp x6, x2, [x8]
            0xc85f_7d06, // ldxr x6, [x8]
            0xc805_7d06, // stxr w5, x6, [x8]
            0x3dc0_0101, // ldr q1, [x8]
            0x3d80_0101, // str q1, [x8]
            0x9100_4108, // add x8, x8, #16
            0x9140_0508, // add x8, x8, #1, lsl #12
            0x17ff_fffc, // b .-16
            0x5400_0060, // b.eq .+12
            0xd61f_0100, // br x8
            0xd50b_7528, // ic ivau, x8
            0xd400_0001, // svc #0
            0xf81f_8106, // stur x6, [x8, #-8]
            0xd50b_7428, // dc zva, x8
            0xf865_6906, // ldr x6, [x8, x5]
            0xf825_c906, // str x6, [x8, w5, sxtw]
            0xf825_0106, // ldadd x5, x6, [x8]
            0xc8a5_7d06, // cas x5, x6, [x8]
            0x4c40_7100, // ld1 {v0.16b}, [x8]
        ];
        let word = match self.input.byte() {
            byte @ 0..=127 => COMMON[usize::from(byte) % COMMON.len()],
            _ => self.input.u32(),
        };
        let _ = self.host.memory.write_u32(address, word);
    }

    /// 番地や値。境目を多めに選ぶ
    fn value(&self) -> u64 {
        let input = &self.input;
        let near = [
            LOW,
            LOW + 8 * PAGE,
            self.cpu,
            self.cpu + CPU_SIZE,
            BASE,
            SIZE,
            SIZE - CPU_SIZE,
            1 << 32,
            1 << 48,
            1 << 55 | LOW,
            u64::MAX,
            0,
        ];
        match input.byte() % 4 {
            0 => input.pick(&near).wrapping_add(input.byte().into()),
            1 => input.pick(&near).wrapping_sub(input.byte().into()),
            2 => self.page(input.byte().into()) + u64::from(input.u16()) % PAGE,
            _ => input.u64(),
        }
    }

    /// ページテーブルの項目。
    ///
    /// kwemu は、`kw_cpu` の中身が壊れていると、同じ所を回り続けることがある。ゲストが計算を続けるのと同じで欠陥では
    /// ないが、時間切れと区別できない。そのため、`kw_cpu` とページテーブルには、ゲストのコードからは書けなくする。
    fn entry(&self) -> u64 {
        let flags = match self.input.byte() {
            byte @ 128.. => u64::from(byte),
            0..=63 => ALL,
            _ => PTE_VALID,
        };
        let page = match self.input.byte() {
            byte @ 0..=63 => self.page((byte % 40).into()) >> 12,
            64..=95 => SIZE >> 12,
            96..=111 => (SIZE >> 12) - 1,
            // 予約の外。下の 32 ビットは、範囲の中を指す
            112..=127 => 1 << (20 + self.input.byte() % 24) | self.page(DATA) >> 12,
            _ => self.value() & ((1 << 44) - 1),
        };
        // kwemu は、番地の下の 32 ビットだけを使う
        let writable = (self.page(PRIVATE) >> 12..=SIZE >> 12).contains(&(page & 0xf_ffff));
        let mask = if writable { u64::MAX } else { !PTE_WRITE };
        page << 10 | flags & mask
    }

    /// 自分の `kw_cpu` に重ならない、`kw_regs` の場所
    fn odd_regs(&self) -> u64 {
        self.input.pick(&[
            self.page(REGS) + 8,
            self.page(REGS) + 1024,
            SIZE - REGS_SIZE,
            SIZE - REGS_SIZE + 16,
            SIZE,
            1 << 32 | self.page(REGS),
            u64::MAX - 15,
        ])
    }

    /// 1 つ操作する。`kw_run` を呼んだら、その戻り値を返す。
    fn step(&self) -> Option<u32> {
        let input = &self.input;
        match input.byte() % 16 {
            0 => self.put_code(self.page(CODE) + 4 * (u64::from(input.u16()) % 4096)),
            1 => {
                const LAST: u64 = TABLES + 5;
                let table = input.pick(&[LAST, LAST, LAST, TABLES, TABLES + 1, TABLES + 2]);
                let index = match table {
                    LAST => input.byte() % 8,
                    _ => input.byte() % 16,
                };
                let first = if table == TABLES + 2 { LOW >> 21 } else { 0 };
                self.put(
                    self.page(table) + 8 * (first + u64::from(index)),
                    self.entry(),
                );
                // 前の対応を忘れさせないと、新しい項目はなかなか使われない
                if input.one_in(2) {
                    // SAFETY: タスクの中で呼ばれる
                    unsafe { w2c_kernel_kw_flush_tlb_all(self.kernel) };
                }
            }
            2 => {
                let register = u64::from(input.byte()) % (REGS_SIZE / 8);
                self.put(self.page(REGS) + 8 * register, self.value());
            }
            3 => self.put(self.page(REGS) + PC, LOW + u64::from(input.byte()) * 4),
            4 => {
                // kw_cpu の公開された欄と、排他モニタ
                let offset = 8 * u64::from(input.byte() % 10);
                let value = match offset {
                    // ページの境界に揃わない物も選ぶ
                    PHYS_BASE => input.pick(&[0, SIZE, 1 << 40, 1 << 63, 8, 2048]),
                    IRQ_PENDING => {
                        input.pick(&[self.page(IRQ), SIZE - 4, SIZE - 3, SIZE, 0, 1 << 40, !3])
                    }
                    _ => self.value(),
                };
                self.put(self.cpu + offset, value);
                if input.one_in(4) {
                    let size = input.u32().to_le_bytes();
                    let _ = self.host.memory.write(self.cpu + MONITOR_SIZE, &size);
                }
            }
            5 => self.host.handle.raise_irq(Irq::Console),
            6 => self.put(self.page(IRQ), u64::from(input.one_in(4))),
            7 => {
                let pgd = match input.byte() {
                    0..=127 => self.page(TABLES),
                    _ => self.value(),
                };
                // SAFETY: タスクの中で呼ばれる
                unsafe { w2c_kernel_kw_set_pgd(self.kernel, pgd) };
            }
            // SAFETY: 同上
            8 => unsafe { w2c_kernel_kw_flush_tlb_all(self.kernel) },
            9 => {
                // kwemu は `kw_cpu` の中の鎖をたどる。`kw_cpu` でない所を指すと、終わりがなく、時間切れになることがある
                // (`entry` と同じで欠陥ではない)。上の 32 ビットだけを壊し、メモリの中では本物を指す
                let high = |bits: u64| bits << 32 | self.cpu;
                let cpu = input.pick(&[self.cpu, self.cpu, SIZE, high(u32::MAX.into()), high(1)]);
                let (start, end) = (self.value(), self.value());
                // SAFETY: 同上
                unsafe { w2c_kernel_kw_flush_tlb_range(self.kernel, cpu, start, end) };
            }
            other => {
                let budget = u64::from(input.u16()) % MAX_BUDGET;
                let regs = if other == 14 {
                    self.odd_regs()
                } else {
                    self.page(REGS)
                };
                let cpu = if other == 15 {
                    let cpu = input.pick(&[
                        OTHER_CPU,
                        SIZE - CPU_SIZE + 8,
                        SIZE - 64,
                        SIZE,
                        1 << 32 | OTHER_CPU,
                        u64::MAX - 7,
                    ]);
                    // 初期化していない kw_cpu なので、割り込みですぐに戻らせる
                    let actual = cpu & u64::from(u32::MAX);
                    self.put(self.page(IRQ), 1);
                    self.put(actual + IRQ_PENDING, self.page(IRQ));
                    self.put(actual + BUDGET, budget);
                    cpu
                } else {
                    self.put(self.cpu + BUDGET, budget);
                    self.cpu
                };
                // SAFETY: 同上
                return Some(unsafe { w2c_kernel_kw_run(self.kernel, cpu, regs) });
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hostile::tests::smoke;

    #[test]
    fn no_guest_state_breaks_the_jit() {
        smoke("host_jit", 100, run);
    }

    /// 普通の状態から始まることを確かめる。準備が壊れると、契約の照合で全て止まり、何も試さない。
    #[test]
    fn the_first_state_reaches_translated_code() {
        // 初回から変換し、5 つの命令 (str、ldr、add、add、b) を 3 回動かす
        let mut data = vec![1, 5, 1, 0, 8, 8, 10];
        for _ in 0..3 {
            data.extend([10, 200, 0]);
        }
        let (_, stats) = emulate(&data);
        assert!(stats.translated > 100, "{stats:?}");
        assert_eq!(stats.refused, 0);
    }
}
