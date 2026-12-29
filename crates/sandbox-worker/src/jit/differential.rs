//! `kw_run` を、カーネルの代わりに直接呼び、JIT と本物の kwemu の結果を 1 回の呼び出しごとに比べる。
//!
//! 起動したカーネルの `kw_cpu` を借りるため、最初の `kw_run` を乗っ取り、終わったらカーネルには戻らずに VM を止める。
//! メモリの終わりの [`SCRATCH`] バイトに、ページテーブル、コード、データ、2 つのタスクの `kw_regs` を置く。

use std::cell::Cell;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use sandbox_jit::contract::*;

use super::*;
use crate::handle::Handle;
use crate::vm::{Config, Exit, Halt, Vm};

#[path = "../../tests/jit/random.rs"]
#[expect(dead_code, reason = "tests/jit.rs だけが使う物がある")]
mod random_words;

use random_words::{Random, any_word, integer_word};

thread_local! {
    /// このスレッドで次に起動する、JIT を使う VM で動かす物
    pub(super) static TEST: Cell<Option<fn(&Lab)>> = const { Cell::new(None) };
}

pub(super) struct Lab<'a> {
    kernel: *mut RawKernel,
    host: &'a Host,
    cpu: u64,
    /// 使う範囲の始まり
    base: u64,
    phys: u64,
    irq: u64,
}

const SCRATCH: u64 = 32 * 4096;

// 使う範囲の中のページ
const ROOTS: [u64; 2] = [0, 1];
/// 根ごとに、低い番地の 3 段と、2^48 の手前の 3 段
const TABLES: u64 = 2;
const REGS: [u64; 2] = [14, 15];
const CODE: u64 = 16;
const CODE_PAGES: u64 = 4;
const DATA: u64 = 20;

/// ゲストの番地。ここから 9 ページと、最後の 1 ページを使う
const LOW: u64 = 0x40_0000;
const LAST: u64 = (1 << 48) - 4096;

const DIRTY: u64 = 1 << 7;
const ALL: u64 = PTE_VALID | PTE_READ | PTE_WRITE | PTE_EXECUTE | PTE_USER | PTE_ACCESSED | DIRTY;
const INTERRUPTED: u32 = 6;

const NOP: u32 = 0xd503_201f;
const SVC: u32 = 0xd400_0001;
const BRK: u32 = 0xd420_0000;
/// MRS X1, ID_AA64ISAR0_EL1。値が有効な拡張で決まるため、変換しない
const UNTRANSLATED: u32 = 0xd538_0601;
/// LDR X6, [X8]
const LOAD: u32 = 0xf940_0106;

const fn b(insns: i32) -> u32 {
    0x1400_0000 | insns as u32 & 0x3ff_ffff
}

/// 1 回の `kw_run` の後の、カーネルから見える状態
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    kind: u32,
    /// `budget`、`icount`、`ev`
    cpu: Vec<u64>,
    regs: Vec<u64>,
}

struct Rng(u64); // xorshift64*

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, limit: u64) -> u64 {
        (self.next() >> 20) % limit
    }

    fn pick<T: Copy>(&mut self, values: &[T]) -> T {
        values[self.below(values.len() as u64) as usize]
    }
}

impl<'a> Lab<'a> {
    pub(super) fn new(kernel: *mut RawKernel, host: &'a Host, cpu: u64) -> Self {
        let mut lab = Self {
            kernel,
            host,
            cpu,
            base: host.memory.size() - SCRATCH,
            phys: 0,
            irq: host.irq_word().unwrap(),
        };
        lab.phys = lab.word(cpu + PHYS_BASE);
        assert!(cpu + CPU_SIZE <= lab.base);
        lab
    }

    fn word(&self, address: u64) -> u64 {
        u64::from_le_bytes(self.host.memory.read_array(address, 0).unwrap())
    }

    fn put(&self, address: u64, value: u64) {
        let bytes = value.to_le_bytes();
        self.host.memory.write_array(address, 0, &bytes).unwrap();
    }

    fn page(&self, page: u64) -> u64 {
        self.base + 4096 * page
    }

    /// 使う範囲のページを指す、ページテーブルの項目
    fn entry(&self, page: u64, flags: u64) -> u64 {
        (self.page(page) - self.phys) >> 12 << 10 | flags
    }

    /// 使う範囲を 0 にし、同じ内容のアドレス空間を 2 つ作る。コードのページは、読み書きも実行もできる。
    fn reset(&self) {
        let zero = vec![0; SCRATCH as usize];
        self.host.memory.write(self.base, &zero).unwrap();
        let link = |table, index: u64, next| {
            self.put(self.page(table) + 8 * index, self.entry(next, PTE_VALID));
        };
        for (space, root) in ROOTS.into_iter().enumerate() {
            let low = TABLES + 6 * space as u64;
            let last = low + 3;
            link(root, 0, low);
            link(low, 0, low + 1);
            link(low + 1, 2, low + 2);
            link(root, 511, last);
            link(last, 511, last + 1);
            link(last + 1, 511, last + 2);
            for page in 0..CODE_PAGES {
                // 0〜3 と 4〜7 は、同じページの別名
                self.map(space, page, self.entry(CODE + page, ALL));
                self.map(space, page + 4, self.entry(CODE + page, ALL));
            }
            self.map(space, 8, self.entry(DATA, ALL));
            self.map(space, 511, self.entry(CODE + 3, ALL));
        }
        self.put(self.irq, 0);
        self.enter(0);
        self.flush();
    }

    /// `LOW` から `page` 番目の仮想ページの項目を書く。511 は [`LAST`]
    fn map(&self, space: usize, page: u64, entry: u64) {
        let table = TABLES + 6 * space as u64 + if page == 511 { 5 } else { 2 };
        self.put(self.page(table) + 8 * page, entry);
    }

    fn code(&self, page: u64, index: u64, words: &[u32]) {
        let start = self.page(CODE + page) + 4 * index;
        for (at, word) in (start..).step_by(4).zip(words) {
            self.host.memory.write_u32(at, *word).unwrap();
        }
    }

    fn regs(&self, task: usize) -> u64 {
        self.page(REGS[task])
    }

    fn set_pc(&self, task: usize, pc: u64) {
        self.put(self.regs(task) + PC, pc);
    }

    fn enter(&self, space: usize) {
        let root = self.page(ROOTS[space]) - self.phys;
        // SAFETY: タスクの中で呼ばれる
        unsafe { w2c_kernel_kw_set_pgd(self.kernel, root) };
    }

    fn flush(&self) {
        // SAFETY: タスクの中で呼ばれる
        unsafe { w2c_kernel_kw_flush_tlb_all(self.kernel) };
    }

    fn flush_page(&self, address: u64) {
        // SAFETY: タスクの中で呼ばれる
        unsafe { w2c_kernel_kw_flush_tlb_range(self.kernel, self.cpu, address, address + 4096) };
    }

    fn run(&self, jit: bool, task: usize, budget: u64) -> Seen {
        self.put(self.cpu + BUDGET, budget);
        // SAFETY: タスクの中で呼ばれる
        let kind = unsafe {
            if jit {
                w2c_kernel_kw_run(self.kernel, self.cpu, self.regs(task))
            } else {
                call_c(|| kwemu_kw_run(self.kernel, self.cpu, self.regs(task)))
            }
        };
        let words = |start: u64, end| (start..end).step_by(8).map(|at| self.word(at)).collect();
        Seen {
            kind,
            cpu: words(self.cpu + BUDGET, self.cpu + EVENT_INSN + 8),
            regs: words(self.regs(task), self.regs(task) + REGS_SIZE),
        }
    }

    fn stats(&self) -> JitStats {
        self.host.jit.as_ref().unwrap().jit.stats()
    }

    /// 同じ手順を、kwemu だけと JIT で動かして比べる。機械語で動いた命令の数を返す。
    fn compare(&self, name: &str, steps: impl Fn(&Self, bool) -> Vec<Seen>) -> u64 {
        let [expected, actual] = [false, true].map(|jit| {
            self.put(self.cpu + ICOUNT, 1000);
            self.reset();
            let before = self.stats();
            let seen = steps(self, jit);
            let after = self.stats();
            assert_eq!(after.refused, 0, "{name}");
            let mut memory = vec![0; SCRATCH as usize];
            self.host.memory.read(self.base, &mut memory).unwrap();
            (seen, memory, after.translated - before.translated)
        });
        for (number, (expected, actual)) in expected.0.iter().zip(&actual.0).enumerate() {
            assert_eq!(expected, actual, "{name}: {number} 回目");
        }
        assert_eq!(expected.0.len(), actual.0.len(), "{name}");
        assert!(expected.1 == actual.1, "{name}: メモリの内容が違う");
        actual.2
    }

    fn finish(&self) {
        self.host.suspend(Event::Exit(1));
    }
}

fn boot(settings: JitSettings, test: fn(&Lab)) -> Exit {
    let read = |name: &str| {
        let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../kernel/out");
        fs::read(out.join(name)).unwrap()
    };
    let config = Config {
        memory_mb: 64,
        cmdline: read("cmdline"),
        initrd: read("initrd"),
        image: None,
        jit: Some(settings),
    };
    TEST.set(Some(test));
    let vm = Vm::new(config, Handle::new().unwrap()).unwrap();
    vm.run().unwrap()
}

/// `test` は、最後に [`Lab::finish`] を呼ぶ。中で panic すると、テストのプロセスごと終わる。
fn check(test: fn(&Lab)) {
    let exit = boot(JitSettings::FIRST_RUN, test);
    assert_eq!(exit, Exit::Halt(Halt::Halt));
}

/// 命令数の上限が、どの命令の前で尽きても、割り込みがあっても、おかしな pc でも、同じ所で同じ値になる。
#[test]
fn events_match_kwemu() {
    check(|lab| {
        let programs: [&[u32]; 6] = [
            &[NOP, NOP, SVC, NOP, b(-4)],
            &[NOP, b(1), NOP, b(-3)],
            &[b(0)],
            &[NOP; 1024],
            &[NOP, 0, NOP],
            &[NOP, BRK, SVC],
        ];
        // タグ付き、揃っていない、範囲の外、ページの終わり
        let places = [
            LOW,
            0xff << 56 | LOW,
            LOW + 2,
            LOW + 4092,
            LAST,
            LAST + 4092,
            1 << 48,
            1 << 55 | LOW,
            u64::MAX - 3,
            0,
        ];
        for program in programs {
            for budget in [0, 1, 2, 3, 4, 5, 7, 64, 65, 1023, 1024, 1025, 3000] {
                for interrupted in [false, true] {
                    for pc in places {
                        let name = format!("{:x?} {budget} {pc:#x}", &program[..1]);
                        lab.compare(&name, |lab, jit| {
                            lab.code(0, 0, program);
                            lab.code(3, 1022, &[NOP, NOP]);
                            lab.flush();
                            lab.set_pc(0, pc);
                            lab.put(lab.irq, interrupted.into());
                            (0..3).map(|_| lab.run(jit, 0, budget)).collect()
                        });
                    }
                }
            }
        }
        assert!(!TRANSLATES || lab.stats().translated > 10_000);
        lab.finish();
    });
}

/// 別のスレッドが割り込みのワードを変えれば、命令数の上限が大きくても、無限ループから戻る。
#[test]
fn an_interrupt_stops_an_endless_loop() {
    check(|lab| {
        for program in [&[b(0)][..], &[NOP, b(-1)], &[b(2), 0, b(-2)]] {
            lab.reset();
            lab.put(lab.cpu + ICOUNT, 1000);
            lab.code(0, 0, program);
            lab.flush();
            lab.set_pc(0, LOW);
            // SAFETY: 線形メモリの中の、揃った 4 バイト
            let word = unsafe {
                let data = (*lab.host.memory.as_ptr()).data;
                &*data.add(lab.irq as usize).cast::<AtomicU32>()
            };
            let before = lab.stats();
            let start = Instant::now();
            let seen = thread::scope(|scope| {
                scope.spawn(|| {
                    thread::sleep(Duration::from_millis(50));
                    word.store(1, Ordering::SeqCst);
                });
                lab.run(true, 0, u64::MAX)
            });
            assert_eq!(seen.kind, INTERRUPTED, "{program:x?}");
            assert!(start.elapsed() < Duration::from_secs(10));
            assert_eq!(u64::MAX - seen.cpu[0], seen.cpu[1] - 1000);
            assert!(!TRANSLATES || lab.stats().kwemu == before.kwemu);
        }
        lab.put(lab.irq, 0);
        lab.finish();
    });
}

/// 変換できるホストか。できなければ全て kwemu で動くため、機械語で動いたことは確かめない。結果は同じに比べる。
const TRANSLATES: bool = cfg!(target_arch = "x86_64");

const ROUNDS: u64 = if cfg!(debug_assertions) { 2000 } else { 20_000 };

/// 命令、レジスタ、ページテーブル、割り込み、カーネルの書き込みを乱数で選び、最後まで一致するか。
#[test]
fn random_kernels_and_guests_match_kwemu() {
    check(|lab| {
        let mut translated = 0;
        let kinds = Cell::new([0_u64; 7]);
        for seed in 1..=ROUNDS {
            translated += lab.compare(&format!("種 {seed}"), |lab, jit| {
                let all = random(lab, jit, seed);
                let mut counts = kinds.get();
                all.iter().for_each(|seen| counts[seen.kind as usize] += 1);
                kinds.set(counts);
                all
            });
        }
        println!("機械語の命令 {translated}、出来事 {:?}", kinds.get());
        assert!(!TRANSLATES || translated > 20 * ROUNDS);
        assert!(kinds.get().iter().all(|count| *count > 100));
        lab.finish();
    });
}

fn random(lab: &Lab, jit: bool, seed: u64) -> Vec<Seen> {
    let rng = &mut Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    // 同じ所を何度も通るように、ページの始めと終わりの狭い範囲だけに、いろいろな命令を置く
    let span = rng.pick(&[8, 24, 100]);
    for page in 0..CODE_PAGES {
        for index in 0..1024 {
            let word = if index < span || index >= 1024 - span {
                instruction(rng)
            } else {
                b(-(index as i32))
            };
            lab.code(page, index, &[word]);
        }
    }
    for task in 0..2 {
        let regs = lab.regs(task);
        for at in (0..REGS_SIZE).step_by(8) {
            lab.put(regs + at, rng.next());
        }
        // NZCV と FPCR、FPSR。他のビットは、カーネルが 0 にする
        lab.put(regs + NZCV, rng.next() & 0xf000_0000);
        lab.put(regs + NZCV + 8, 0);
        registers(lab, task, rng, span);
    }
    lab.flush();
    let mut all = Vec::new();
    let mut space = 0;
    for _ in 0..16 {
        let task = rng.below(2) as usize;
        lab.put(lab.irq, u64::from(rng.below(12) == 0));
        let budget = match rng.below(4) {
            0 => rng.below(4),
            1 => rng.below(70),
            _ => rng.below(1500),
        };
        let seen = lab.run(jit, task, budget);
        // フォールトなどは、直さなければ繰り返す
        let stuck = ![KIND_BUDGET, KIND_SYSCALL, INTERRUPTED].contains(&seen.kind);
        if stuck || rng.below(8) == 0 {
            registers(lab, task, rng, span);
        }
        all.push(seen);
        // 次に戻るまでに、カーネルがすること
        match rng.below(10) {
            0 => {
                space ^= 1;
                lab.enter(space);
            }
            1 => {
                lab.code(rng.below(CODE_PAGES), rng.below(span), &[instruction(rng)]);
                lab.flush();
            }
            2 | 3 => {
                // 貼り替えるか、権限を変える
                let page = rng.pick(&[0, 1, 2, 3, 4, 5, 511]);
                let flags = if rng.below(3) == 0 {
                    ALL ^ 1 << rng.below(8)
                } else {
                    ALL
                };
                lab.map(space, page, lab.entry(CODE + rng.below(CODE_PAGES), flags));
                lab.flush_page(if page == 511 { LAST } else { LOW + 4096 * page });
            }
            _ => {}
        }
    }
    lab.put(lab.irq, 0);
    all
}

/// 命令の使うレジスタと pc を選び直す。
fn registers(lab: &Lab, task: usize, rng: &mut Rng, span: u64) {
    let regs = lab.regs(task);
    let place = |rng: &mut Rng| {
        let index = rng.pick(&[0, 1024 - span]) + rng.below(span);
        LOW + 4096 * rng.below(8) + 4 * index
    };
    let strange = |rng: &mut Rng| {
        let pc = place(rng);
        match rng.below(12) {
            0 => pc | rng.below(256) << 56,
            1 => pc + 1 + rng.below(3),
            2 => rng.next(),
            3 => LAST + 4 * rng.below(1024),
            4 => 1 << 48 | pc,
            _ => pc,
        }
    };
    lab.put(regs + PC, strange(rng));
    let data = LOW + 8 * 4096 + 8 * rng.below(500);
    let values = [
        (1, rng.below(6)),
        (2, strange(rng)),
        (3, instruction(rng).into()),
        (4, place(rng)),
        (5, place(rng)),
        (8, data),
    ];
    for (register, value) in values {
        lab.put(regs + 8 * register, value);
    }
}

/// X1 は回数、X2 は飛び先、X3 は命令の語、X4 と X5 はコードの番地、X8 はデータの番地
fn instruction(rng: &mut Rng) -> u32 {
    let near = |rng: &mut Rng| rng.below(24) as i32 - 10;
    match rng.below(32) {
        // X1〜X5 と X8 は、番地や回数のまま残す
        0..8 => integer_word(&mut Random(rng.next()), rng.pick(&[0, 6, 7, 9, 10, 30])),
        8..12 => NOP,
        12..18 => b(near(rng)),
        18 => b(rng.pick(&[1024, -1024, 2048, 5000, -(1 << 25), (1 << 25) - 1])),
        19 => SVC,
        20 => SVC | (rng.below(1 << 16) as u32) << 5,
        21 | 22 => {
            let offset = near(rng) as u32 & 0x7_ffff;
            rng.pick(&[0xb500_0001, 0x5400_0001]) | offset << 5 // CBNZ X1、B.NE
        }
        23 | 24 => 0xf100_0421,                      // SUBS X1, X1, #1
        25 => rng.pick(&[0xd61f_0040, 0xd63f_0040]), // BR X2、BLR X2
        26 => rng.pick(&[0xb900_0083, 0xb900_00a3]), // STR W3, [X4] か [X5]
        27 => rng.pick(&[0xd50b_7524, 0xd503_3fdf]), // IC IVAU, X4、ISB
        // CNTVCT、NZCV と TPIDR の読み書き
        28 => rng.pick(&[
            0xd53b_e047,
            0xd53b_4207,
            0xd51b_4203,
            0xd53b_d047,
            0xd51b_d043,
        ]),
        29 => rng.pick(&[0xf900_0101, LOAD]), // STR X1, [X8]
        30 => rng.pick(&[0x9400_0003, 0xd503_211f, 0xd503_3bbf]), // BL、ヒント、DMB
        _ => rng.pick(&[0, BRK, 0x1234, 0x885f_7c84]), // 違法な命令、LDXR W4, [X4]
    }
}

/// 変換できる整数、分岐、システムの命令の全ての形を、端の値で 1 つずつと、続けて動かす。どれも機械語だけで動く。
#[test]
fn every_translated_form_matches_kwemu() {
    check(|lab| {
        lab.reset();
        let random = &mut Random(0x53);
        let before = lab.stats();
        let mut runs = 0;
        let mut kinds = [0_u64; 7];
        for round in 0..WORDS {
            // 1 つだけか、いくつか続けた後の SVC まで
            let (slot, count) = if round % 4 == 0 { (16, 13) } else { (4, 1) };
            for page in 0..CODE_PAGES {
                let words: Vec<_> = (0..1024)
                    .map(|index| {
                        if index % slot < count {
                            any_word(random)
                        } else {
                            SVC
                        }
                    })
                    .collect();
                lab.code(page, 0, &words);
            }
            lab.flush();
            for number in 0..CODE_PAGES * 1024 / slot {
                let pc = LOW + 4 * slot * number;
                for budget in [1000, 1 + u64::from(random.below(slot as u32))] {
                    let regs = random_registers(random, pc);
                    let [expected, actual] = [false, true].map(|jit| {
                        lab.host.memory.write(lab.regs(0), &regs).unwrap();
                        lab.put(lab.cpu + ICOUNT, 1000);
                        lab.run(jit, 0, budget)
                    });
                    if expected != actual {
                        let page = lab.page(CODE) + 4 * slot * number;
                        let words: Vec<_> = (0..slot)
                            .map(|index| lab.word(page + 4 * index) as u32)
                            .collect();
                        let regs: Vec<_> = regs.chunks(8).take(34).collect();
                        panic!("{words:08x?} {budget} {regs:x?}\n{expected:x?}\n{actual:x?}");
                    }
                    kinds[actual.kind as usize] += 1;
                    runs += 1;
                }
            }
        }
        let stats = lab.stats();
        println!("{runs} 回、{stats:?}、出来事 {kinds:?}");
        assert_eq!(stats.refused, 0);
        if TRANSLATES {
            assert!(stats.translated - before.translated > runs);
            // フォールトなどを作るだけで、kwemu は 1 命令も進めない
            assert_eq!(stats.kwemu, before.kwemu);
        }
        lab.finish();
    });
}

/// [`every_translated_form_matches_kwemu`] で、コードを書き直す回数。1 回で約 3,000 の語を試す
const WORDS: u64 = if cfg!(debug_assertions) { 4 } else { 60 };

/// 計算の端の値と、BR などで届くコードの番地を入れた `kw_regs`
fn random_registers(random: &mut Random, pc: u64) -> Vec<u8> {
    let mut regs = vec![0; REGS_SIZE as usize];
    let mut put = |at: u64, value: u64| {
        regs[at as usize..at as usize + 8].copy_from_slice(&value.to_le_bytes());
    };
    for at in (0..PC).step_by(8) {
        let value = if random.below(8) == 0 {
            (LOW + 4 * u64::from(random.below(8 * 1024))) | u64::from(random.below(3)) << 55
        } else {
            random.value()
        };
        put(at, value);
    }
    put(PC, pc);
    put(NZCV, u64::from(random.below(16)) << 28);
    put(THREAD_POINTER, random.next());
    regs
}

/// 途中の表の項目が、無効か、大きいページの葉の形なら、その先はたどらない。
#[test]
fn broken_table_entries_match_kwemu() {
    check(|lab| {
        let tables = [
            (ROOTS[0], 0, TABLES),
            (TABLES, 0, TABLES + 1),
            (TABLES + 1, 2, TABLES + 2),
        ];
        for (table, index, next) in tables {
            for flags in 0..1 << 8 {
                let name = format!("表 {table}: {flags:#x}");
                let translated = lab.compare(&name, |lab, jit| {
                    lab.code(0, 0, &[NOP, NOP, b(-2)]);
                    lab.put(lab.page(table) + 8 * index, lab.entry(next, flags));
                    lab.flush();
                    lab.set_pc(0, LOW);
                    vec![lab.run(jit, 0, 100)]
                });
                let link = flags & (PTE_VALID | PTE_READ | PTE_WRITE | PTE_EXECUTE) == PTE_VALID;
                assert!(link || translated == 0, "{name}");
            }
        }
        lab.finish();
    });
}

/// 項目を変えてもフラッシュしなければ、kwemu は前の権限のまま動かし続けられる。そのときも 1 命令ずつにはしない。
#[test]
fn stale_entries_are_left_to_kwemu() {
    check(|lab| {
        let calls = Cell::new(0);
        for removed in [PTE_ACCESSED, PTE_EXECUTE, PTE_USER, PTE_VALID] {
            lab.compare(&format!("{removed:#x}"), |lab, jit| {
                lab.code(0, 0, &[UNTRANSLATED; 63]);
                lab.code(0, 63, &[b(-63)]);
                lab.flush();
                lab.set_pc(0, LOW);
                let first = lab.run(jit, 0, 640);
                lab.map(0, 0, lab.entry(CODE, ALL ^ removed));
                let before = lab.stats();
                let second = lab.run(jit, 0, 6400);
                assert_eq!((first.kind, second.kind), (KIND_BUDGET, KIND_BUDGET));
                if jit {
                    assert_eq!(lab.stats().translated, before.translated);
                    // 同じ状態から、kwemu を呼ぶ回数を数える
                    let jit = &lab.host.jit.as_ref().unwrap().jit;
                    lab.put(lab.cpu + BUDGET, 6400);
                    // SAFETY: 線形メモリは、動く間変わらない
                    unsafe {
                        let memory = &*lab.host.memory.as_ptr();
                        let guest = Guest::new(memory.data, memory.size, lab.cpu, lab.regs(0));
                        jit.run(&guest, || {
                            calls.set(calls.get() + 1);
                            call_c(|| kwemu_kw_run(lab.kernel, lab.cpu, lab.regs(0)))
                        });
                    }
                } else {
                    lab.run(false, 0, 6400);
                }
                vec![first, second]
            });
        }
        assert!(calls.get() <= 4 * (6400 / 64 + 1), "{}", calls.get());
        lab.finish();
    });
}

thread_local! {
    /// 動かす場合の番号と、止まらなかったときの戻り値、残りの命令数、フォールトの番地
    static BROKEN: Cell<(u64, Option<[u64; 3]>)> = const { Cell::new((0, None)) };
}

/// カーネルのメモリを 1 か所壊して動かす。
fn break_kernel(lab: &Lab) {
    let number = BROKEN.get().0;
    lab.reset();
    lab.code(0, 0, &[NOP, NOP, b(-2)]);
    lab.set_pc(0, LOW);
    let far = 1 << 40;
    let highest = u64::MAX >> 10 << 10;
    match number {
        // コードのページの項目
        0 => lab.map(0, 0, far | ALL),
        1 => lab.map(0, 0, highest | ALL),
        2 => lab.map(0, 0, lab.entry(32, ALL)), // メモリのすぐ後ろ
        // 途中の表の項目
        3 => lab.put(lab.page(ROOTS[0]), far | PTE_VALID),
        4 => lab.put(lab.page(TABLES), highest | PTE_VALID),
        5 => lab.put(lab.page(TABLES + 1) + 16, lab.entry(32, PTE_VALID)),
        // kw_cpu
        6 => lab.put(lab.cpu + PGD, u64::MAX - 7),
        7 => lab.put(lab.cpu + PGD, lab.host.memory.size()),
        8 => lab.put(lab.cpu + PHYS_BASE, u64::MAX - 4095),
        9 => lab.put(lab.cpu + PHYS_BASE, lab.phys + 1),
        10 => lab.put(lab.cpu + IRQ_PENDING, 0xfff0_0000),
        11 => lab.put(lab.cpu + IRQ_PENDING, u64::MAX),
        12 => lab.put(lab.cpu + IRQ_PENDING, 0), // 割り込みを確かめない
        13 => lab.put(lab.cpu + IRQ_PENDING, lab.irq + 2),
        _ => unreachable!(),
    }
    lab.flush();
    let seen = lab.run(true, 0, 100);
    let result = [
        seen.kind.into(),
        seen.cpu[0],
        lab.word(lab.cpu + EVENT_ADDRESS),
    ];
    BROKEN.set((number, Some(result)));
    lab.finish();
}

/// kwemu が trap する状態では、JIT でも同じ理由で VM が止まる。ホストのメモリの外は読まない。
#[test]
fn broken_kernel_memory_ends_the_vm_in_the_same_way() {
    let mut traps = 0;
    for number in 0..14 {
        let [expected, actual] = [JitSettings::NEVER, JitSettings::FIRST_RUN].map(|settings| {
            BROKEN.set((number, None));
            (boot(settings, break_kernel), BROKEN.get().1)
        });
        println!("{number}: {expected:?}");
        assert_eq!(actual, expected, "{number}");
        traps += u32::from(matches!(actual.0, Exit::Trap(_)));
    }
    assert!(traps >= 4, "{traps}");
}

/// kwemu を呼ぶ間は、何も借りていない。trap でそのまま捨てられても、別のタスクの `kw_run` は正しく動く。
#[test]
fn another_task_can_run_while_kwemu_has_not_returned() {
    check(|lab| {
        lab.reset();
        lab.code(0, 0, &[NOP, NOP, LOAD, b(-3)]);
        lab.flush();
        for task in 0..2 {
            lab.set_pc(task, LOW + 4 * task as u64);
            lab.put(lab.regs(task) + 8 * 8, LOW + 8 * 4096);
        }
        let jit = &lab.host.jit.as_ref().unwrap().jit;
        // SAFETY: 線形メモリは、動く間変わらない
        let guest = unsafe {
            let memory = &*lab.host.memory.as_ptr();
            Guest::new(memory.data, memory.size, lab.cpu, lab.regs(0))
        };
        lab.put(lab.cpu + BUDGET, 50);
        let nested = Cell::new(false);
        // SAFETY: 同上
        let kind = unsafe {
            jit.run(&guest, || {
                if !nested.replace(true) {
                    let lent = lab.word(lab.cpu + BUDGET);
                    assert_eq!(lab.run(true, 1, 30).kind, KIND_BUDGET);
                    lab.put(lab.cpu + BUDGET, lent);
                }
                call_c(|| kwemu_kw_run(lab.kernel, lab.cpu, lab.regs(0)))
            })
        };
        assert!(nested.get());
        assert_eq!(kind, KIND_BUDGET);
        assert_eq!(lab.word(lab.regs(0) + PC), LOW + 4 * (50 % 4));
        assert_eq!(lab.word(lab.regs(1) + PC), LOW + 4 * (31 % 4));
        lab.finish();
    });
}
