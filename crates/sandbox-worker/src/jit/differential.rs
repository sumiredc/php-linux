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

use std::collections::BTreeMap;

use super::*;
use crate::handle::Handle;
use crate::vm::{Config, Exit, Halt, Vm};

#[path = "../../tests/jit/random.rs"]
#[expect(dead_code, reason = "tests/jit.rs だけが使う物がある")]
mod random_words;

use random_words::{
    CRYPTO, FLOAT_VECTORS, FLOATS, MemoryWord, Random, Registers, any_arithmetic_word,
    any_crypto_word, any_float_vector_word, any_float_word, any_vector_word, any_word,
    float_control, float_integer, float_lanes, float_value, integer_word, lanes_value, memory_word,
    vector_value,
};

thread_local! {
    /// このスレッドで次に起動する、JIT を使う VM で動かす物
    pub(super) static TEST: Cell<Option<fn(&Lab)>> = const { Cell::new(None) };
    /// その VM の [`JitSettings::absent`]
    static ABSENT: Cell<JitFeatures> = const { Cell::new(JitFeatures::NONE) };
}

pub(super) struct Lab<'a> {
    kernel: *mut RawKernel,
    host: &'a Host,
    cpu: u64,
    /// 使う範囲の始まり
    base: u64,
    phys: u64,
    irq: u64,
    absent: JitFeatures,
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

const ILLEGAL: u32 = 3;
/// 閉じた排他モニタ
const CLOSED: (u64, u32) = (u64::MAX, 0);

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
    /// 排他モニタの番地と大きさ。カーネルからは見えないが、JIT も同じ物を使う
    monitor: (u64, u32),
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
            absent: ABSENT.get(),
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
            monitor: self.monitor(),
        }
    }

    fn monitor(&self) -> (u64, u32) {
        let size = self.host.memory.read_u32(self.cpu + MONITOR_SIZE).unwrap();
        (self.word(self.cpu + MONITOR_ADDRESS), size)
    }

    fn set_monitor(&self, (address, size): (u64, u32)) {
        self.put(self.cpu + MONITOR_ADDRESS, address);
        let at = self.cpu + MONITOR_SIZE;
        self.host.memory.write_u32(at, size).unwrap();
    }

    /// ゲストで有効な `word` を、変換するホストか
    fn translates(&self, word: u32) -> bool {
        let Some(extension) = extension(word) else {
            return true;
        };
        !self.absent.contains(extension) && host_runs(extension)
    }

    fn stats(&self) -> JitStats {
        self.host.jit.as_ref().unwrap().jit.stats()
    }

    /// 同じ手順を、kwemu だけと JIT で動かして比べる。機械語で動いた命令の数を返す。
    fn compare(&self, name: &str, steps: impl Fn(&Self, bool) -> Vec<Seen>) -> u64 {
        let [expected, actual] = [false, true].map(|jit| {
            self.put(self.cpu + ICOUNT, 1000);
            self.set_monitor(CLOSED);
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
    boot_with(settings, "", test)
}

/// `options` は、カーネルのコマンドラインに足す物
fn boot_with(settings: JitSettings, options: &str, test: fn(&Lab)) -> Exit {
    let read = |name: &str| {
        let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../kernel/out");
        fs::read(out.join(name)).unwrap()
    };
    let config = Config {
        memory_mb: 64,
        cmdline: [read("cmdline").trim_ascii_end(), options.as_bytes()].concat(),
        initrd: read("initrd"),
        image: None,
        jit: Some(settings),
    };
    TEST.set(Some(test));
    ABSENT.set(settings.absent);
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
        assert!(lab.stats().translated > 10_000);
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
            assert_eq!(lab.stats().kwemu, before.kwemu);
        }
        lab.put(lab.irq, 0);
        lab.finish();
    });
}

const ROUNDS: u64 = if cfg!(debug_assertions) { 2000 } else { 20_000 };

/// LDXR から STXR までの間に起こることを、全ての順に並べる。別々の `kw_run` でも、1 つの続いた列でも、どこで切っても、
/// モニタの中身まで同じになる。
#[test]
fn exclusive_sequences_match_kwemu() {
    check(exclusive_sequences);
}

/// 既定の設定では、始めの数回は kwemu が動かす。LDXR と STXR の片方だけが機械語になっても、結果は変わらない。
#[test]
fn exclusive_sequences_match_kwemu_by_default() {
    let exit = boot(JitSettings::REPEATED, exclusive_sequences);
    assert_eq!(exit, Exit::Halt(Halt::Halt));
}

fn exclusive_sequences(lab: &Lab) {
    const PAGE: u64 = LOW + 8 * 4096;
    // 1 命令ずつ。X4 はデータ、X5 はその 16 バイト先、X8 は触れない所
    const WORDS: [u32; 15] = [
        0xc85f_7c86, // ldxr x6, [x4]
        0x885f_fc86, // ldaxr w6, [x4]
        0xc87f_2486, // ldxp x6, x9, [x4]
        0xc85f_7ca6, // ldxr x6, [x5]
        0xc85f_7d06, // ldxr x6, [x8]。フォールト
        0xc807_7c83, // stxr w7, x3, [x4]
        0x8807_fc83, // stlxr w7, w3, [x4]
        0xc827_2883, // stxp w7, x3, x10, [x4]
        0x8827_2883, // stxp w7, w3, w10, [x4]
        0xc807_7d03, // stxr w7, x3, [x8]。モニタが合わないため、フォールトしない
        0xd503_3f5f, // clrex
        0xf900_0083, // str x3, [x4]
        0xf823_0086, // ldadd x3, x6, [x4]
        0xc8a6_7c83, // cas x6, x3, [x4]
        UNTRANSLATED,
    ];
    let start = |lab: &Lab| {
        lab.map(0, 8, lab.entry(DATA, RW));
        lab.map(1, 8, lab.entry(DATA, RW));
        for task in 0..2 {
            for (register, value) in [
                (3, 0x1234_5678_9abc_def0 + task as u64),
                (4, PAGE + 64),
                (5, PAGE + 80),
                (8, LOW + 9 * 4096),
                (10, 7),
            ] {
                lab.put(lab.regs(task) + 8 * register, value);
            }
        }
    };
    let steps = WORDS.len() + 3;
    let random = &mut Random(0x56);
    let mut translated = 0;
    // 別々の kw_run。間に、カーネルのすることも挟む
    for sequence in sequences(steps, STEPS) {
        // JIT の側でも、いくつかは kwemu だけで動かし、どちらがどの命令を受け持っても同じになることを見る
        let left = random.below(1 << STEPS);
        translated += lab.compare(&format!("別々 {sequence:?} {left:b}"), |lab, jit| {
            start(lab);
            for (index, word) in (0..).zip(WORDS) {
                lab.code(0, 2 * index, &[word, SVC]);
            }
            lab.flush();
            let mut task = 0;
            let mut all = Vec::new();
            for (index, step) in sequence.iter().enumerate() {
                let jit = jit && left >> index & 1 == 0;
                match step.checked_sub(WORDS.len()) {
                    None => {
                        lab.set_pc(task, LOW + 8 * *step as u64);
                        all.push(lab.run(jit, task, 1));
                    }
                    // 例外からの復帰と、タスクの切り替え。kw_clear_reservation と同じ
                    Some(0) => {
                        lab.set_monitor((u64::MAX, lab.monitor().1));
                        task ^= 1;
                    }
                    Some(1) => {
                        lab.put(lab.irq, 1);
                        all.push(lab.run(jit, task, 100));
                        lab.put(lab.irq, 0);
                    }
                    _ => lab.enter(1),
                }
            }
            all
        });
    }
    // 続いた列。何度か動かし、途中で機械語に変わるようにする
    for sequence in sequences(WORDS.len(), 2).chain(sequences(WORDS.len(), 3)) {
        let budgets = [1, 2, 1 + u64::from(random.below(4)), 100];
        translated += lab.compare(&format!("続き {sequence:?} {budgets:?}"), |lab, jit| {
            start(lab);
            let words: Vec<_> = sequence.iter().map(|step| WORDS[*step]).collect();
            lab.code(0, 0, &words);
            lab.code(0, words.len() as u64, &[SVC]);
            lab.flush();
            let mut all = Vec::new();
            for budget in budgets.into_iter().chain([100, 1, 2, 100]) {
                lab.set_pc(0, LOW);
                for _ in 0..=words.len() {
                    let seen = lab.run(jit, 0, budget);
                    let more = seen.kind == KIND_BUDGET;
                    all.push(seen);
                    if !more {
                        break;
                    }
                }
            }
            all
        });
    }
    println!("機械語の命令 {translated}");
    assert!(translated > 10_000);
    lab.finish();
}

/// LDXR と STXR の間で別の所に書いても、モニタは閉じない。間のストアが同じ番地でも、kwemu と同じく書ける。
#[test]
fn an_exclusive_loop_runs_only_in_machine_code() {
    check(|lab| {
        let translated = lab.compare("加算", |lab, jit| {
            // 1: ldxr x6, [x4]; add x6, x6, #1; stxr w7, x6, [x4]; cbnz w7, 1b
            // subs x1, x1, #1; b.ne 1b; svc
            lab.code(
                0,
                0,
                &[
                    0xc85f_7c86,
                    0x9100_04c6,
                    0xc807_7c86,
                    0x35ff_ffa7,
                    0xf100_0421,
                    0x54ff_ff61,
                    SVC,
                ],
            );
            lab.map(0, 8, lab.entry(DATA, RW));
            lab.put(lab.regs(0) + 8, 1000);
            lab.put(lab.regs(0) + 8 * 4, LOW + 8 * 4096);
            lab.flush();
            lab.set_pc(0, LOW);
            let before = lab.stats();
            let seen = lab.run(jit, 0, 100_000);
            assert_eq!(seen.kind, KIND_SYSCALL);
            assert_eq!(lab.word(lab.page(DATA)), 1000);
            assert!(lab.stats().kwemu == before.kwemu);
            vec![seen]
        });
        assert!(translated == 6001);
        lab.finish();
    });
}

/// 有効でない拡張の命令は変換せず、kwemu が違法な命令にする。他の排他アクセスは、機械語で動く。
#[test]
fn disabled_extensions_are_illegal() {
    const WORDS: [u32; 16] = [
        0x9ac3_4c41, // crc32x w1, w2, x3
        0x1ac3_5041, // crc32cb w1, w2, w3
        0xf823_0086, // ldadd x3, x6, [x4]
        0xb823_8086, // swp w3, w6, [x4]
        0xc8a6_7c83, // cas x6, x3, [x4]
        0x4826_7c82, // casp x6, x7, x2, x3, [x4]
        0x1e7e_0086, // fjcvtzs w6, d4
        0x4e83_9486, // sdot v6.4s, v4.16b, v3.16b
        0x2fa3_e086, // udot v6.2s, v4.8b, v3.4b[1]
        0x4e28_6886, // aesmc v6.16b, v4.16b
        0x4ee3_e086, // pmull2 v6.1q, v4.2d, v3.2d
        0x5e03_1086, // sha1p q6, s4, v3.4s
        0x5e28_2886, // sha256su0 v6.4s, v4.4s
        0xce63_8486, // sha512h2 q6, q4, v3.2d
        0xce23_0886, // bcax v6.16b, v4.16b, v3.16b, v2.16b
        0xc85f_7c86, // ldxr x6, [x4]
    ];
    for (options, enabled, settings) in [
        ("", true, JitSettings::FIRST_RUN),
        ("", true, OTHER_FJCVTZS),
        (" kw.isa=armv8", false, JitSettings::FIRST_RUN),
    ] {
        ENABLED.set(enabled);
        let exit = boot_with(settings, options, |lab| {
            for (index, word) in WORDS.into_iter().enumerate() {
                let translated = lab.compare(&format!("{word:#x}"), |lab, jit| {
                    lab.map(0, 8, lab.entry(DATA, RW));
                    lab.put(lab.regs(0) + 8 * 4, LOW + 8 * 4096);
                    lab.code(0, 0, &[NOP, word, SVC]);
                    lab.flush();
                    let mut all = Vec::new();
                    for _ in 0..3 {
                        lab.set_pc(0, LOW);
                        all.push(lab.run(jit, 0, 100));
                    }
                    all
                });
                let runs = ENABLED.get() || index == WORDS.len() - 1;
                let kind = lab.word(lab.cpu + EVENT_KIND) as u32;
                assert_eq!(kind, if runs { KIND_SYSCALL } else { ILLEGAL }, "{word:#x}");
                // 前の NOP と後の SVC は、いつも変換する
                let expected = match (runs, lab.translates(word)) {
                    (true, true) => 9,
                    (true, false) => 6,
                    (false, _) => 3,
                };
                assert_eq!(translated, expected, "{word:#x}");
            }
            lab.finish();
        });
        assert_eq!(exit, Exit::Halt(Halt::Halt));
    }
}

/// FEAT_JSCVT はあるが、FZ での動きが kwemu と違う CPU と同じ設定。製品は、その CPU では FJCVTZS だけを kwemu に任せる
const OTHER_FJCVTZS: JitSettings = JitSettings {
    absent: JitFeatures::JSCVT,
    ..JitSettings::FIRST_RUN
};

/// `word` に要る、なくてもよい拡張。LSE は、ホストになくても変換するため含めない
fn extension(word: u32) -> Option<JitFeatures> {
    const EXTENSIONS: [(u32, u32, JitFeatures); 11] = [
        (0x7fe0_e000, 0x1ac0_4000, JitFeatures::CRC32),
        (0xffff_fc00, 0x1e7e_0000, JitFeatures::JSCVT),
        // SDOT と UDOT。要素を指定する形も
        (0x9fe0_fc00, 0x0e80_9400, JitFeatures::DOTPROD),
        (0x9fc0_f400, 0x0f80_e000, JitFeatures::DOTPROD),
        (0xffff_cc00, 0x4e28_4800, JitFeatures::AES),
        (0xbfe0_fc00, 0x0ee0_e000, JitFeatures::PMULL),
        (0xffe0_cc00, 0x5e00_0000, JitFeatures::SHA1),
        (0xffe0_8c00, 0x5e00_0000, JitFeatures::SHA2),
        (0xffff_ec00, 0x5e28_0800, JitFeatures::SHA1),
        (0xffff_fc00, 0x5e28_2800, JitFeatures::SHA2),
        (0xff00_0000, 0xce00_0000, JitFeatures::SHA3), // SHA512 も
    ];
    let found = EXTENSIONS
        .iter()
        .find(|(mask, bits, _)| word & mask == *bits);
    found.map(|(_, _, extension)| *extension)
}

/// ホストが、その拡張の命令を機械語で動かすか
#[cfg(target_arch = "aarch64")]
fn host_runs(extension: JitFeatures) -> bool {
    use std::arch::is_aarch64_feature_detected as has;
    match extension {
        // あるかだけでは決まらない。製品の判定が正しいことは、fjcvtzs_is_used_only_if_it_matches_kwemu で確かめる
        JitFeatures::JSCVT => host_extensions().contains(extension),
        JitFeatures::CRC32 => has!("crc"),
        JitFeatures::DOTPROD => has!("dotprod"),
        JitFeatures::AES => has!("aes"),
        JitFeatures::PMULL => has!("pmull"),
        JitFeatures::SHA1 | JitFeatures::SHA2 => has!("sha2"),
        JitFeatures::SHA3 => has!("sha3"),
        _ => unreachable!("{extension:?}"),
    }
}

/// [`disabled_extensions_are_illegal`] の語のうち、その拡張の物を、ホストが機械語で動かすか
#[cfg(target_arch = "x86_64")]
fn host_runs(extension: JitFeatures) -> bool {
    match extension {
        JitFeatures::AES => is_x86_feature_detected!("aes"),
        JitFeatures::PMULL => is_x86_feature_detected!("pclmulqdq"),
        JitFeatures::SHA2 => is_x86_feature_detected!("sha"),
        _ => true,
    }
}

/// 拡張のある形は、全ての回を機械語だけで動かし、ない形は 1 回も動かさない。aarch64 のホストは、どの値でも同じ命令を使う
#[cfg(target_arch = "aarch64")]
fn assert_all_native(lab: &Lab, forms: &[random_words::Form], counts: BTreeMap<usize, (u32, u32)>) {
    for (form, (tried, whole)) in counts {
        let bits = forms[form].bits();
        let expected = if lab.translates(bits) { tried } else { 0 };
        assert_eq!(whole, expected, "{bits:#x}: {tried} 回");
    }
}

thread_local! {
    /// [`disabled_extensions_are_illegal`] の、拡張を有効にした VM か
    static ENABLED: Cell<bool> = const { Cell::new(true) };
}

/// 有効な拡張を調べても、レジスタ、`kw_cpu`、モニタ、メモリは変わらず、kwemu は元のコードを動かす。
#[test]
fn reading_the_features_leaves_no_trace() {
    check(|lab| {
        lab.reset();
        lab.code(0, 0, &[0xd280_0020, SVC, NOP, b(-3), NOP]); // movz x0, #1
        lab.map(
            0,
            1,
            lab.entry(CODE + 1, ALL ^ PTE_READ ^ PTE_WRITE ^ DIRTY),
        );
        for at in (0..REGS_SIZE).step_by(8) {
            lab.put(lab.regs(0) + at, 0x1111 * at);
        }
        lab.flush();
        let jit = &lab.host.jit.as_ref().unwrap().jit;
        // SAFETY: 線形メモリは、動く間変わらない
        let guest = unsafe {
            let memory = &*lab.host.memory.as_ptr();
            Guest::new(memory.data, memory.size, lab.cpu, lab.regs(0))
        };
        let state = || {
            let cpu: Vec<_> = (lab.cpu..lab.cpu + EVENT_INSN + 8)
                .step_by(8)
                .map(|at| lab.word(at))
                .collect();
            let mut memory = vec![0; SCRATCH as usize];
            lab.host.memory.read(lab.base, &mut memory).unwrap();
            (cpu, memory, lab.monitor())
        };
        // SAFETY: タスクの中で呼ばれる。線形メモリは同じ
        let prepare = |kwemu: &dyn Fn() -> u32| unsafe {
            jit.prepare(&guest, kwemu, || {
                call_c(|| kwemu_kw_flush_tlb_all(lab.kernel));
            })
        };
        // SAFETY: 同上
        let kwemu = || unsafe { call_c(|| kwemu_kw_run(lab.kernel, lab.cpu, lab.regs(0))) };
        for (pc, interrupted, expected) in [
            (LOW, 0, true),
            (LOW + 12, 0, true),
            (LOW + 4094, 0, true), // 揃っていない番地でも、ページは分かる
            (LOW, 1, false),
            (LOW + 4096, 0, false), // 読めない
            (LOW + 9 * 4096, 0, false),
            (1 << 60, 0, false),
        ] {
            for jit in [false, true] {
                // kwemu に、今のコードを覚えさせておく
                lab.set_pc(0, LOW);
                assert_eq!(lab.run(jit, 0, 100).kind, KIND_SYSCALL);
                lab.set_pc(0, pc);
                lab.set_monitor((0x1234, 2));
                lab.put(lab.irq, interrupted);
                lab.put(lab.cpu + BUDGET, 77);
                let (before, stats) = (state(), lab.stats());
                assert_eq!(prepare(&kwemu), Ok(expected), "{pc:#x}");
                assert!(state() == before, "{pc:#x}");
                assert_eq!(lab.stats(), stats);
                lab.put(lab.irq, 0);
                lab.set_pc(0, LOW);
                let seen = lab.run(jit, 0, 100);
                assert_eq!((seen.kind, seen.regs[0]), (KIND_SYSCALL, 1));
            }
        }
        lab.set_pc(0, LOW);
        lab.put(lab.cpu + BUDGET, 77);
        let before = state();
        // 途中の割り込みでは、後でやり直す
        assert_eq!(prepare(&|| INTERRUPTED), Ok(false));
        assert!(state() == before);
        // ID レジスタを読めない版と、モニタの場所が違う版は、使わない
        assert!(prepare(&|| ILLEGAL).is_err());
        assert!(state() == before);
        for (moved, monitor) in [(1, (LOW + 8, 16)), (2, (0, 16)), (2, (u64::MAX, 8))] {
            let calls = Cell::new(0);
            let kwemu = || {
                let kind = kwemu();
                calls.set(calls.get() + 1);
                if calls.get() == moved {
                    lab.set_monitor(monitor);
                }
                kind
            };
            assert!(prepare(&kwemu).is_err(), "{moved} {monitor:?}");
            assert!(state() == before);
        }
        lab.finish();
    });
}

/// 命令、レジスタ、ページテーブル、割り込み、カーネルの書き込みを乱数で選び、最後まで一致するか。
#[test]
fn random_kernels_and_guests_match_kwemu() {
    check(random_kernels_and_guests);
}

/// 既定の設定では、変換できる命令も、始めの数回は kwemu がまとめて動かす。
#[test]
fn random_kernels_and_guests_match_kwemu_by_default() {
    let exit = boot(JitSettings::REPEATED, random_kernels_and_guests);
    assert_eq!(exit, Exit::Halt(Halt::Halt));
}

fn random_kernels_and_guests(lab: &Lab) {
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
    assert!(translated > 20 * ROUNDS);
    assert!(kinds.get().iter().all(|count| *count > 100));
    lab.finish();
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
                let page = rng.pick(&[0, 1, 2, 3, 4, 5, 8, 511]);
                let flags = if rng.below(3) == 0 {
                    ALL ^ 1 << rng.below(8)
                } else {
                    ALL
                };
                // 5 つ目は DATA
                lab.map(
                    space,
                    page,
                    lab.entry(CODE + rng.below(CODE_PAGES + 1), flags),
                );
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
        23 | 24 => 0xf100_0421, // SUBS X1, X1, #1
        // LDXR と STXR (X6、X8)、CLREX
        25 | 26 if rng.below(3) == 0 => rng.pick(&[
            0xc85f_7d06,
            0xc85f_7d06,
            0xc806_7d00,
            0xc806_7d00,
            0xd503_3f5f,
        ]),
        25 => rng.pick(&[0xd61f_0040, 0xd63f_0040]), // BR X2、BLR X2
        26 => rng.pick(&[0xb900_0083, 0xb900_00a3]), // STR W3, [X4] か [X5]
        29 | 31 if rng.below(4) != 0 => {
            // 番地は X4、X5、X8 から。コードにも書く
            let registers = Registers {
                bases: &[4, 5, 8, 8],
                indexes: &[1],
                data: &[0, 6, 7, 9, 10, 30, 31],
            };
            memory_word(&mut Random(rng.next()), &registers, rng.below(4) != 0).word
        }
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
                        lab.set_monitor(CLOSED);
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
        assert!(stats.translated - before.translated > runs);
        // フォールトなどを作るだけで、kwemu は 1 命令も進めない
        assert_eq!(stats.kwemu, before.kwemu);
        lab.finish();
    });
}

/// [`every_translated_form_matches_kwemu`] で、コードを書き直す回数。1 回で約 3,000 の語を試す
const WORDS: u64 = if cfg!(debug_assertions) { 4 } else { 60 };

/// 浮動小数点の全ての形を、全ての丸めと、NaN、無限大、非正規化数、範囲の端の値で動かす。FPSR のフラグも比べる。
/// 普通の値では、機械語だけで動く。
#[test]
fn every_float_form_matches_kwemu() {
    check(every_float_form);
}

/// FJCVTZS だけを kwemu に任せるホストでも、値は同じで、他の形は機械語で動く。
#[test]
fn every_float_form_matches_kwemu_without_the_host_fjcvtzs() {
    let exit = boot(OTHER_FJCVTZS, every_float_form);
    assert_eq!(exit, Exit::Halt(Halt::Halt));
}

fn every_float_form(lab: &Lab) {
    lab.reset();
    let random = &mut Random(0x57);
    let counts = run_forms(lab, random, float_rounds(), any_float_word, float_registers);
    let stats = lab.stats();
    println!("{stats:?}、形ごと {counts:?}");
    assert_eq!(stats.refused, 0);
    assert_eq!(counts.len(), FLOATS.len());
    #[cfg(target_arch = "aarch64")]
    assert_all_native(lab, FLOATS, counts);
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("sse4.1")
        && is_x86_feature_detected!("avx")
        && is_x86_feature_detected!("fma")
        && is_x86_feature_detected!("f16c")
    {
        // 特別な値を多く混ぜても、どの形も多くは機械語だけで終わる
        for (form, (tried, whole)) in counts {
            if !lab.translates(FLOATS[form].bits()) {
                assert_eq!(whole, 0, "{form}");
                continue;
            }
            // 倍精度から半精度へは、単精度で表せる値しか変換しないため、約 7%
            let least = if form == random_words::DOUBLE_TO_HALF {
                2
            } else {
                25
            };
            assert!(
                whole * 100 > tried * least,
                "{form}: {tried} 回のうち {whole} 回"
            );
        }
    }
    lab.finish();
}

/// 製品が FJCVTZS をホストに任せるのは、FEAT_JSCVT があり、kwemu と同じ結果になる CPU だけで、その CPU では必ず任せる。
///
/// 他のテストは、製品の判定に合わせて期待する値を変えるため、判定の間違いはここでしか見つからない。製品が調べる 1 つの
/// 値だけでなく、いろいろな値で、本物の kwemu と比べる。
#[cfg(target_arch = "aarch64")]
#[test]
fn fjcvtzs_is_used_only_if_it_matches_kwemu() {
    const FLUSH: u32 = 1 << 24;
    const STATUS: u32 = 0x0800_009f;
    check(|lab| {
        lab.reset();
        lab.code(0, 0, &[0x1e7e_0086, SVC]); // fjcvtzs w6, d4
        lab.flush();
        let random = &mut Random(0x93);
        let mut differ = Vec::new();
        for number in 0..2000 {
            // 始めの 4 つは、FZ で 0 になる値
            let value = match number {
                0..4 => [1, 1 << 63 | 1, (1 << 52) - 1, 1 << 51][number],
                _ => float_value(random),
            };
            for control in [FLUSH, 0, float_control(random) | FLUSH] {
                let mut regs = random_registers(random, LOW);
                let at = VECTORS as usize + 16 * 4;
                regs[at..at + 8].copy_from_slice(&value.to_le_bytes());
                for (at, value) in [(FPCR, control), (FPSR, 0)] {
                    regs[at as usize..at as usize + 4].copy_from_slice(&value.to_le_bytes());
                }
                lab.host.memory.write(lab.regs(0), &regs).unwrap();
                assert_eq!(lab.run(false, 0, 100).kind, KIND_SYSCALL);
                let half = |at| lab.host.memory.read_u32(lab.regs(0) + at).unwrap();
                let kwemu = (
                    lab.word(lab.regs(0) + 8 * 6),
                    half(NZCV),
                    half(FPSR) & STATUS,
                );
                if !std::arch::is_aarch64_feature_detected!("jsconv") {
                    continue;
                }
                let (result, flags, status): (u64, u64, u64);
                // SAFETY: FJCVTZS はこの CPU にある。FPCR と FPSR は元に戻す
                unsafe {
                    std::arch::asm!(
                        "mrs {old_control}, fpcr",
                        "mrs {old_status}, fpsr",
                        "msr fpcr, {control}",
                        "msr fpsr, xzr",
                        ".inst 0x1e7e0086",
                        "mrs {flags}, nzcv",
                        "mrs {status}, fpsr",
                        "msr fpcr, {old_control}",
                        "msr fpsr, {old_status}",
                        old_control = out(reg) _,
                        old_status = out(reg) _,
                        control = in(reg) u64::from(control),
                        flags = out(reg) flags,
                        status = out(reg) status,
                        out("x6") result,
                        in("d4") f64::from_bits(value),
                        options(nomem, nostack),
                    );
                }
                let host = (result, flags as u32, status as u32 & STATUS);
                if host != kwemu {
                    differ.push((value, control, kwemu, host));
                }
            }
        }
        let matches = std::arch::is_aarch64_feature_detected!("jsconv") && differ.is_empty();
        println!("FJCVTZS が kwemu と同じ: {matches}、違い {}", differ.len());
        assert_eq!(
            host_extensions().contains(JitFeatures::JSCVT),
            matches,
            "{:x?}",
            differ.first()
        );
        lab.finish();
    });
}

/// ベクトルの移動、並べ替え、論理演算の全ての形。どの値でも、機械語だけで動く。
#[test]
fn every_vector_form_matches_kwemu() {
    check(|lab| {
        lab.reset();
        let random = &mut Random(0x58);
        // 1 回目は続けて動かすだけなので、1 つずつの回も入れる
        let rounds = 1 + float_rounds().div_ceil(4);
        let counts = run_forms(lab, random, rounds, any_vector_word, vector_registers);
        let stats = lab.stats();
        println!("{stats:?}、形ごと {counts:?}");
        assert_eq!(stats.refused, 0);
        assert_eq!(counts.len(), random_words::VECTORS.len());
        #[cfg(target_arch = "aarch64")]
        assert_all_native(lab, random_words::VECTORS, counts);
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("ssse3") {
            for (form, (tried, whole)) in counts {
                assert_eq!(whole, tried, "{form}");
            }
        }
        lab.finish();
    });
}

/// ベクトルの整数の計算の全ての形。どの値でも、機械語だけで動く。FPSR の QC も比べる。
#[test]
fn every_vector_arithmetic_form_matches_kwemu() {
    check(|lab| {
        lab.reset();
        let random = &mut Random(0x59);
        let rounds = 1 + float_rounds().div_ceil(4);
        let registers = arithmetic_registers;
        let counts = run_forms(lab, random, rounds, any_arithmetic_word, registers);
        let stats = lab.stats();
        println!("{stats:?}、形ごと {counts:?}");
        assert_eq!(stats.refused, 0);
        assert_eq!(counts.len(), random_words::ARITHMETIC.len());
        #[cfg(target_arch = "aarch64")]
        assert_all_native(lab, &random_words::ARITHMETIC, counts);
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("ssse3") && is_x86_feature_detected!("sse4.1") {
            for (form, (tried, whole)) in counts {
                assert_eq!(whole, tried, "{form}");
            }
        }
        lab.finish();
    });
}

/// ベクトルの浮動小数点の全ての形。どの要素も普通の値なら、機械語だけで動く。
#[test]
fn every_float_vector_form_matches_kwemu() {
    check(|lab| {
        lab.reset();
        let random = &mut Random(0x60);
        let registers = float_vector_registers;
        let rounds = float_rounds();
        let counts = run_forms(lab, random, rounds, any_float_vector_word, registers);
        let stats = lab.stats();
        println!("{stats:?}、形ごと {counts:?}");
        assert_eq!(stats.refused, 0);
        assert_eq!(counts.len(), FLOAT_VECTORS.len());
        #[cfg(target_arch = "aarch64")]
        assert_all_native(lab, &FLOAT_VECTORS, counts);
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("sse4.1")
            && is_x86_feature_detected!("avx")
            && is_x86_feature_detected!("fma")
            && is_x86_feature_detected!("f16c")
        {
            for (form, (tried, whole)) in counts {
                assert!(
                    whole * 100 > tried * 20,
                    "{form}: {tried} 回のうち {whole} 回"
                );
            }
        }
        lab.finish();
    });
}

/// 暗号の全ての形。どの値でも、機械語だけで動く。
#[test]
fn every_crypto_form_matches_kwemu() {
    check(|lab| {
        lab.reset();
        let random = &mut Random(0x61);
        let rounds = 1 + float_rounds().div_ceil(4);
        let counts = run_forms(lab, random, rounds, any_crypto_word, vector_registers);
        let stats = lab.stats();
        println!("{stats:?}、形ごと {counts:?}");
        assert_eq!(stats.refused, 0);
        assert_eq!(counts.len(), CRYPTO.len());
        #[cfg(target_arch = "aarch64")]
        assert_all_native(lab, CRYPTO, counts);
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("aes")
            && is_x86_feature_detected!("pclmulqdq")
            && is_x86_feature_detected!("sha")
        {
            for (form, (tried, whole)) in counts {
                assert_eq!(whole, tried, "{form}");
            }
        }
        lab.finish();
    });
}

/// ホストに拡張がなければ、その命令だけを kwemu に任せ、同じ値になる。
#[test]
fn missing_host_extensions_match_kwemu() {
    let settings = JitSettings {
        absent: JitFeatures::from_bits(u64::MAX),
        ..JitSettings::FIRST_RUN
    };
    let exit = boot(settings, |lab| {
        lab.reset();
        let random = &mut Random(0x64);
        let crypto = run_forms(lab, random, 2, any_crypto_word, vector_registers);
        assert_eq!(crypto.len(), CRYPTO.len());
        assert!(crypto.values().all(|(_, whole)| *whole == 0), "{crypto:?}");
        let others = run_forms(lab, random, 2, any_arithmetic_word, arithmetic_registers);
        let native = others.values().filter(|(_, whole)| *whole > 0).count();
        assert!(
            native < others.len() && native * 2 > others.len(),
            "{others:?}"
        );
        run_forms(lab, random, 2, any_float_word, float_registers);
        assert_eq!(lab.stats().refused, 0);
        lab.finish();
    });
    assert_eq!(exit, Exit::Halt(Halt::Halt));
}

/// `any` の語を、1 つずつと、続けて動かす。1 つずつの物は、形の番号ごとに、試した数と、kwemu に任せずに済んだ数を返す
fn run_forms(
    lab: &Lab,
    random: &mut Random,
    rounds: u64,
    any: fn(&mut Random) -> (Option<usize>, u32),
    registers: fn(&mut Random, u64) -> Vec<u8>,
) -> BTreeMap<usize, (u32, u32)> {
    let mut counts = BTreeMap::new();
    for round in 0..rounds {
        // 1 つだけか、いくつか続けた後の SVC まで
        let (slot, count) = if round % 4 == 0 { (16, 13) } else { (2, 1) };
        let mut forms = Vec::new();
        for page in 0..CODE_PAGES {
            let words: Vec<_> = (0..1024)
                .map(|index| {
                    if index % slot >= count {
                        return SVC;
                    }
                    // 続けるときは、前への条件分岐と、フラグを使う整数の命令も挟む
                    if count > 1 && random.below(6) == 0 {
                        let skip = 2 + random.below((count - index % slot) as u32);
                        return 0x5400_0000 | skip << 5 | random.below(16); // b.cond
                    }
                    if count > 1 && random.below(6) == 0 {
                        let rd = random.below(31);
                        return integer_word(random, rd);
                    }
                    let (form, word) = any(random);
                    if count == 1 {
                        forms.push(form);
                    }
                    word
                })
                .collect();
            lab.code(page, 0, &words);
        }
        lab.flush();
        for number in 0..CODE_PAGES * 1024 / slot {
            let pc = LOW + 4 * slot * number;
            for budget in [1000, 1000, 1 + u64::from(random.below(slot as u32))] {
                let regs = registers(random, pc);
                let whole = compare_floats(lab, pc, &regs, budget);
                if let Some(Some(form)) = forms.get(number as usize).copied()
                    && budget == 1000
                {
                    let count: &mut (u32, u32) = counts.entry(form).or_default();
                    count.0 += 1;
                    count.1 += u32::from(whole);
                }
            }
        }
    }
    counts
}

/// 乱数では当たりにくい、境目の値。
#[test]
fn edges_of_floats_match_kwemu() {
    const NEAREST: u32 = 0;
    const UP: u32 = 1 << 22;
    // 語、V1、V2、X1、FPCR
    const EDGES: [(u32, u64, u64, u64, u32); 4] = [
        // fmul s0, s1, s2。丸める前は最小の正規化数より小さく、丸めた後は等しい
        (0x1e22_0820, 0x007f_ffff, 0xbf80_0001, 0, NEAREST),
        // 同じことが起こる、fcvt s0, d1 と fcvt h0, s1
        (0x1e62_4020, 0x380f_ffff_f000_0000, 0, 0, UP),
        (0x1e23_c020, 0x387f_ffef, 0, 0, UP),
        // scvtf s0, x1。倍精度に丸めてから単精度に丸めると、違う値になる
        (0x9e22_0020, 0, 0, 0x0200_0002_0000_0001, NEAREST),
    ];
    /// ベクトルの命令と、V1 と V2 のどちらの半分にも入れる値。2 つの丸め方で動かす
    const VECTOR_EDGES: [(u32, u64, u64); 17] = [
        // 同じことが、fmul v0.4s, v1.4s, v2.4s、fcvtn v0.2s, v1.2d、
        // fcvtn v0.4h, v1.4s、scvtf v0.2d, v1.2d と ucvtf でも起こる
        (0x6e22_dc20, 0x3f80_0000_007f_ffff, 0x4000_0000_bf80_0001),
        (0x0e61_6820, 0x380f_ffff_f000_0000, 0),
        (0x0e21_6820, 0x3f80_0000_387f_ffef, 0),
        (0x4e61_d820, 0x0200_0002_0000_0001, 0),
        (0x6e61_d820, 0xffff_ffff_ffff_fbff, 0),
        // 無限大と 0 の、fmulx v0.4s、frecps、frsqrts
        (0x4e22_dc20, 0x7f80_0000_ff80_0000, 0x8000_0000_0000_0000),
        (0x4e22_fc20, 0x7f80_0000_3f80_0000, 0x0000_0000_3f80_0001),
        (0x4ea2_fc20, 0x7f80_0000_3f80_0000, 0x0000_0000_3f80_0001),
        // 0.5 のすぐ下の、fcvtas v0.2d と frinta v0.2d。0.5 を足すと 1 になってしまう
        (0x4e61_c820, 0x3fdf_ffff_ffff_ffff, 0),
        (0x6e61_8820, 0x3fdf_ffff_ffff_ffff, 0),
        // 小数部が 64 ビットの fcvtzs v0.2d。すぐ下は収まり、0.5 は飽和する
        (0x4f40_fc20, 0x3fdf_ffff_ffff_ffff, 0),
        (0x4f40_fc20, 0x3fe0_0000_0000_0000, 0),
        // 小数部が 31 ビットの scvtf v0.4s
        (0x4f21_e420, 0x7fff_ffff_8000_0000, 0),
        // 片方の要素だけが特別な、fdiv v0.2s と fadd v0.2s、faddp v0.4s、fsqrt v0.4s
        (0x2e22_fc20, 0x0000_0000_3f80_0000, 0x0000_0000_4040_0000),
        (0x0e22_d420, 0x7fa0_0000_3f80_0000, 0x3f80_0000_3080_0000),
        (0x6e22_d420, 0x7f7f_ffff_7f7f_ffff, 0x3f80_0000_3080_0000),
        (0x6ea1_f820, 0xbf80_0000_4000_0000, 0),
    ];
    check(|lab| {
        lab.reset();
        let random = &mut Random(0x5e);
        let vectors = VECTOR_EDGES
            .iter()
            .flat_map(|&(word, v1, v2)| [NEAREST, UP].map(|control| (word, v1, v2, 0, control)));
        let edges: Vec<_> = EDGES.into_iter().chain(vectors).collect();
        let words: Vec<_> = edges.iter().flat_map(|edge| [edge.0, SVC]).collect();
        lab.code(0, 0, &words);
        lab.flush();
        for (number, (_, v1, v2, x1, control)) in (0..).zip(edges) {
            let pc = LOW + 8 * number;
            let mut regs = random_registers(random, pc);
            set_register(&mut regs, 1, x1);
            for (at, value) in [(VECTORS + 16, v1), (VECTORS + 32, v2)] {
                // 上位の要素も同じ値にする
                for half in regs[at as usize..][..16].as_chunks_mut().0 {
                    *half = value.to_le_bytes();
                }
            }
            for (at, value) in [(FPCR, control), (FPSR, 0)] {
                regs[at as usize..at as usize + 4].copy_from_slice(&value.to_le_bytes());
            }
            compare_floats(lab, pc, &regs, 1000);
        }
        assert_eq!(lab.stats().refused, 0);
        lab.finish();
    });
}

/// 浮動小数点とベクトルの符号の、レジスタの欄を除く全て。違法な命令と、変換しない命令を取り違えない。
#[test]
fn every_float_encoding_matches_kwemu() {
    // debug では間を空ける
    const STEP: usize = if cfg!(debug_assertions) { 16 } else { 1 };
    check(|lab| {
        lab.reset();
        let random = &mut Random(0x5f);
        let words: Vec<u32> = (0..1_u32 << 19)
            .step_by(STEP)
            .map(|index| (index >> 15) << 28 | 0x0e00_0000 | (index & 0x7fff) << 10)
            .collect();
        for words in words.chunks(CODE_PAGES as usize * 512) {
            // FCMP などは、下位の 5 ビットも命令の種類になる
            let words: Vec<_> = words
                .iter()
                .map(|word| {
                    let low = random.next() as u32;
                    word | low & if random.below(2) == 0 { 0x3ff } else { 0x3f8 }
                })
                .collect();
            for (page, words) in (0..).zip(words.chunks(512)) {
                let code: Vec<_> = words.iter().flat_map(|word| [*word, SVC]).collect();
                lab.code(page, 0, &code);
            }
            lab.flush();
            for number in 0..words.len() as u64 {
                let pc = LOW + 8 * number;
                let registers = if random.below(2) == 0 {
                    float_registers
                } else {
                    float_vector_registers
                };
                compare_floats(lab, pc, &registers(random, pc), 1000);
            }
        }
        assert_eq!(lab.stats().refused, 0);
        lab.finish();
    });
}

/// 構造体の読み書きの符号の、レジスタの欄を除く全て。違法な命令も、番地が使えないときの状態も一致する。
#[test]
fn every_structure_encoding_matches_kwemu() {
    check(|lab| {
        lab.reset();
        map_data(lab);
        let random = &mut Random(0x5a);
        // Q と、ビット 24〜21、15〜10。Rm は、0 と 31 と、番地のレジスタと同じ物
        let words: Vec<u32> = (0..3 << 11)
            .map(|index| {
                let (rm, field) = (index >> 11, index & 0x7ff);
                let rn = random.pointer();
                let rm = [0, 31, rn][rm as usize];
                let word = 0x0c00_0000 | (field >> 10) << 30 | (field >> 6 & 15) << 21;
                word | rm << 16 | (field & 63) << 10 | rn << 5 | random.below(32)
            })
            .collect();
        let mut native = 0;
        for words in words.chunks(CODE_PAGES as usize * 512) {
            for (page, words) in (0..).zip(words.chunks(512)) {
                let code: Vec<_> = words.iter().flat_map(|word| [*word, SVC]).collect();
                lab.code(page, 0, &code);
            }
            lab.flush();
            let before = Contents::read(lab);
            for (number, word) in (0..).zip(words) {
                for target in [data_address(random), LOW + 8 * 4096 + 512] {
                    let mut regs = random_registers(random, LOW + 8 * number);
                    fill_vectors(random, &mut regs);
                    set_register(&mut regs, word >> 5 & 31, target);
                    let left = lab.stats().kwemu;
                    let seen = compare_from(lab, &regs, CLOSED, 100, &before, &|| {
                        format!("{word:08x} {target:#x}")
                    });
                    let whole = lab.stats().kwemu == left && seen.kind == KIND_SYSCALL;
                    native += u32::from(whole);
                }
            }
        }
        println!("{:?}、機械語だけ {native}", lab.stats());
        assert_eq!(lab.stats().refused, 0);
        // 正しい符号は、およそ 4 つに 1 つ。半分の番地は、必ず使える
        assert!(native > 1000);
        lab.finish();
    });
}

/// `pc` から、kwemu だけと JIT で動かして比べる。JIT が kwemu を使わなかったかを返す
fn compare_floats(lab: &Lab, pc: u64, regs: &[u8], budget: u64) -> bool {
    let left = lab.stats().kwemu;
    let [expected, actual] = [false, true].map(|jit| {
        lab.host.memory.write(lab.regs(0), regs).unwrap();
        lab.put(lab.cpu + ICOUNT, 1000);
        lab.set_monitor(CLOSED);
        lab.run(jit, 0, budget)
    });
    if expected != actual {
        let page = lab.page(CODE) + pc - LOW;
        let words: Vec<_> = (0..16)
            .map(|index| lab.word(page + 4 * index) as u32)
            .take_while(|word| *word != SVC)
            .collect();
        let regs: Vec<_> = regs
            .as_chunks()
            .0
            .iter()
            .map(|word| u64::from_le_bytes(*word))
            .collect();
        let differ: Vec<_> = (0..expected.regs.len())
            .filter(|at| expected.regs[*at] != actual.regs[*at])
            .map(|at| (at, expected.regs[at], actual.regs[at]))
            .collect();
        panic!("{words:08x?} {budget} {regs:x?}\n{differ:x?}\n{expected:x?}\n{actual:x?}");
    }
    lab.stats().kwemu == left
}

/// 手元で長く試すときは、環境変数で増やす
fn float_rounds() -> u64 {
    let rounds = std::env::var("SANDBOX_JIT_FLOAT_ROUNDS").ok();
    rounds.map_or(FLOAT_ROUNDS, |rounds| rounds.parse().unwrap())
}

/// コードを書き直す回数。1 回で約 6,000 の語を試す
const FLOAT_ROUNDS: u64 = if cfg!(debug_assertions) { 4 } else { 40 };

fn float_registers(random: &mut Random, pc: u64) -> Vec<u8> {
    let mut regs = random_registers(random, pc);
    for register in 0..31 {
        set_register(&mut regs, register, float_integer(random));
    }
    // 近い値どうしの計算も試す
    let common = float_value(random);
    for register in 0..32 {
        let low = match random.below(8) {
            0 => common,
            1 => common ^ 1 << 63,
            2 => common.wrapping_add(1),
            _ => float_value(random),
        };
        let at = VECTORS as usize + 16 * register;
        regs[at..at + 8].copy_from_slice(&low.to_le_bytes());
        regs[at + 8..at + 16].copy_from_slice(&random.next().to_le_bytes());
    }
    let status = random.next() as u32 & 0x0800_009f;
    let status = if random.below(2) == 0 { 0 } else { status };
    for (at, value) in [(FPCR, float_control(random)), (FPSR, status)] {
        regs[at as usize..at as usize + 4].copy_from_slice(&value.to_le_bytes());
    }
    regs
}

/// 半分は、どの要素も普通の値で、FPCR も丸め方だけを変える。残りの半分には、特別な値と FZ なども混ぜる
fn float_vector_registers(random: &mut Random, pc: u64) -> Vec<u8> {
    let mut regs = float_registers(random, pc);
    let calm = random.below(2) == 0;
    let signs = random.below(2) == 0;
    let common = float_lanes(random, calm, signs);
    for half in regs[VECTORS as usize..][..512].as_chunks_mut().0 {
        let value = match random.below(8) {
            0 => common,
            // どれか 1 つの要素だけが特別な値
            1 if !calm => common ^ 1 << random.below(64),
            _ => {
                let calm = calm || random.below(2) == 0;
                float_lanes(random, calm, signs)
            }
        };
        *half = value.to_le_bytes();
    }
    if calm {
        let control = random.below(4) << 22;
        regs[FPCR as usize..][..4].copy_from_slice(&control.to_le_bytes());
    }
    regs
}

fn vector_registers(random: &mut Random, pc: u64) -> Vec<u8> {
    let mut regs = random_registers(random, pc);
    for half in regs[VECTORS as usize..][..512].as_chunks_mut().0 {
        *half = vector_value(random).to_le_bytes();
    }
    regs
}

fn arithmetic_registers(random: &mut Random, pc: u64) -> Vec<u8> {
    let mut regs = random_registers(random, pc);
    // 同じ値どうしの比較や計算も試す
    let common = lanes_value(random);
    for half in regs[VECTORS as usize..][..512].as_chunks_mut().0 {
        let value = match random.below(8) {
            0 => common,
            1 => !common,
            _ => lanes_value(random),
        };
        *half = value.to_le_bytes();
    }
    // 始めから飽和していれば、そのまま残る
    let status = random.below(2) << 27;
    regs[FPSR as usize..][..4].copy_from_slice(&status.to_le_bytes());
    regs
}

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

/// [`map_data`] の後の、ゲストの番地の並び。`LOW` から 4 MiB ずつ離れた 3 か所は、TLB の同じ組に入る
const REGIONS: [u64; 3] = [LOW, LOW + (4 << 20), LOW + (8 << 20)];
/// 使える物理ページのうち、コードの後ろの物。22 と 23 は表に使う
const DATA_PAGES: [u64; 10] = [DATA, 21, 24, 25, 26, 27, 28, 29, 30, 31];
const RW: u64 = ALL ^ PTE_EXECUTE;

/// 権限の違うデータのページを、[`REGIONS`] の 8 番目から並べる。
fn map_data(lab: &Lab) {
    for (index, table) in [(4, 22), (6, 23)] {
        lab.put(
            lab.page(TABLES + 1) + 8 * index,
            lab.entry(table, PTE_VALID),
        );
    }
    let pages = [
        (8, DATA, RW),
        (9, 24, ALL),
        (10, 25, RW ^ PTE_WRITE ^ DIRTY),
        (11, 26, 0),
        (12, 27, RW ^ DIRTY),
        (13, 28, RW ^ PTE_ACCESSED),
        (14, 29, RW ^ PTE_USER),
        (15, 30, RW ^ PTE_READ),
        (16, 31, RW),
        (17, DATA, RW), // 8 の別名
        (511, 21, RW),
    ];
    for (at, page, flags) in pages {
        lab.map(0, at, lab.entry(page, flags));
    }
    for (table, pages) in [
        (22, [(8, 24), (9, DATA), (16, 21), (17, 31)]),
        (23, [(8, 31), (9, 21), (16, 24), (17, 25)]),
    ] {
        for (at, page) in pages {
            lab.put(lab.page(table) + 8 * at, lab.entry(page, RW));
        }
    }
}

/// データの、いろいろな番地。ページの終わりの近くと、使えない番地を多くする
fn data_address(random: &mut Random) -> u64 {
    let offset = match random.below(4) {
        0 => 4096 - 1 - u64::from(random.below(70)),
        1 => 8 * u64::from(random.below(512)),
        2 => u64::from(random.below(70)),
        _ => u64::from(random.below(4096)),
    };
    let page = match random.below(16) {
        0 => return random.next(),
        1 => return (offset % 128).wrapping_sub(64), // 0 と 2^64 をまたぐ
        2 => LAST,
        3 => return (1 << 48) - 1 - offset % 64,
        4 => (LOW + 8 * 4096) | u64::from(random.below(256)) << 56 | 1 << 48,
        5 => LOW + 4096 * u64::from(random.below(8)), // コード
        6..9 => LOW + 4096 * u64::from(8 + random.below(10)),
        _ => {
            let page = [8, 9, 16, 17][random.below(4) as usize];
            REGIONS[random.below(3) as usize] + 4096 * page
        }
    };
    page + offset
}

/// 1 つの場面で比べる、レジスタの他の物: コードとデータの全てのページ
struct Contents(Vec<Vec<u8>>);

fn contents_pages() -> impl Iterator<Item = u64> {
    (CODE..CODE + CODE_PAGES).chain(DATA_PAGES)
}

impl Contents {
    fn read(lab: &Lab) -> Self {
        let read = |page| {
            let mut bytes = vec![0; 4096];
            lab.host.memory.read(lab.page(page), &mut bytes).unwrap();
            bytes
        };
        Self(contents_pages().map(read).collect())
    }

    /// 違うページだけを書き戻す。コードを変えたら true
    fn write(&self, lab: &Lab, now: &Self) -> bool {
        let mut code = false;
        for ((page, old), new) in contents_pages().zip(&self.0).zip(&now.0) {
            if old != new {
                lab.host.memory.write(lab.page(page), old).unwrap();
                code |= page < CODE + CODE_PAGES;
            }
        }
        code
    }
}

/// 同じレジスタとメモリから、kwemu と JIT で動かして比べる。メモリは元に戻す。
fn compare_from(
    lab: &Lab,
    regs: &[u8],
    monitor: (u64, u32),
    budget: u64,
    before: &Contents,
    name: &dyn Fn() -> String,
) -> Seen {
    let [expected, actual] = [false, true].map(|jit| {
        lab.host.memory.write(lab.regs(0), regs).unwrap();
        lab.put(lab.cpu + ICOUNT, 1000);
        lab.set_monitor(monitor);
        let seen = lab.run(jit, 0, budget);
        let after = Contents::read(lab);
        if before.write(lab, &after) {
            lab.flush();
        }
        (seen, after)
    });
    assert!(
        expected.0 == actual.0,
        "{}\n{:x?}\n{:x?}",
        name(),
        expected.0,
        actual.0
    );
    for (page, (old, new)) in contents_pages().zip(expected.1.0.iter().zip(&actual.1.0)) {
        assert!(old == new, "{}: ページ {page} の内容が違う", name());
    }
    actual.0
}

/// 読み書きの全ての形を、番地と権限を変えて 1 つずつ動かす。番地と値が同じレジスタの物も試す。終えた命令は、
/// ページをまたぐ物、コードに書く物、書き戻すレジスタに読み込む物の他は、機械語で動く。
#[test]
fn every_memory_form_matches_kwemu() {
    check(|lab| {
        lab.reset();
        map_data(lab);
        let random = &mut Random(0x54);
        let mut filled = vec![0; 4096];
        for page in DATA_PAGES {
            filled.fill_with(|| random.next() as u8);
            lab.host.memory.write(lab.page(page), &filled).unwrap();
        }
        let (mut native, mut faults, mut runs) = (0, 0, 0);
        let mut exclusives = [0; 2];
        let mut overlaps = 0;
        for _ in 0..MEMORY_ROUNDS {
            // それぞれの読み書きの後に SVC を置く
            let words: Vec<_> = (0..CODE_PAGES * 512)
                .map(|_| {
                    // 31 は、番地では SP、データでは XZR。5 は、SP を使えない DC ZVA のため
                    let base = random.pointer();
                    let bases = if base == 31 { [31, 5] } else { [base; 2] };
                    // 4 回に 1 回は、番地と同じ物を多くする
                    let count = if random.below(4) == 0 { 4 } else { 32 };
                    let data: Vec<u32> = (base..base + count).map(|reg| reg % 32).collect();
                    let registers = Registers {
                        bases: &bases,
                        indexes: &indexes(random, &bases),
                        data: &data,
                    };
                    memory_word(random, &registers, false)
                })
                .collect();
            for (page, words) in (0..).zip(words.chunks(512)) {
                let code: Vec<_> = words.iter().flat_map(|word| [word.word, SVC]).collect();
                lab.code(page, 0, &code);
            }
            lab.flush();
            let before = Contents::read(lab);
            for (number, word) in (0..).zip(&words) {
                let pc = LOW + 8 * number;
                let mut regs = random_registers(random, pc);
                fill_vectors(random, &mut regs);
                let mut target = match word.base {
                    Some(_) => data_address(random),
                    None => pc.wrapping_add_signed(word.offset),
                };
                if word.aligned && random.below(6) != 0 {
                    target &= !(word.bytes - 1);
                }
                // 合う物を多くする
                let size = word.bytes as u32;
                let monitor = match random.below(8) {
                    0 => CLOSED,
                    1 => (target, size * 2),
                    2 => (target, size / 2),
                    3 => (target ^ word.bytes, size),
                    _ => (target, size),
                };
                aim(random, &mut regs, word, target);
                let stats = lab.stats();
                let name = || format!("{:08x} {target:#x}", word.word);
                let seen = compare_from(lab, &regs, monitor, 100, &before, &name);
                let after = lab.stats();
                let first = if word.zero { target & !63 } else { target };
                let crosses = first % 4096 + word.bytes > 4096;
                let code = word.store && target < LOW + 8 * 4096;
                let kwemu = after.kwemu - stats.kwemu;
                let allowed = crosses || code || word.overlaps;
                assert!(kwemu == 0 || allowed, "{}", name());
                overlaps += u64::from(word.overlaps && seen.kind == KIND_SYSCALL);
                native += u64::from(kwemu == 0 && seen.kind == KIND_SYSCALL);
                if word.conditional && seen.kind == KIND_SYSCALL {
                    exclusives[usize::from(monitor == (target, size))] += 1;
                }
                faults += u64::from(seen.kind == KIND_FAULT);
                runs += 1;
            }
        }
        println!(
            "{runs} 回、機械語で終えた {native}、フォールト {faults}、書けなかった排他と書けた排他 {exclusives:?}、{:?}",
            lab.stats()
        );
        assert_eq!(lab.stats().refused, 0);
        assert!(faults > runs / 10);
        assert!(exclusives.iter().all(|count| *count > runs / 200));
        assert!(native > runs / 3);
        assert!(overlaps > 0);
        lab.finish();
    });
}

/// `kinds` 種類の操作を `length` 個並べる、全ての組み合わせ
fn sequences(kinds: usize, length: u32) -> impl Iterator<Item = Vec<usize>> {
    (0..kinds.pow(length)).map(move |number| {
        (0..length)
            .map(|at| number / kinds.pow(at) % kinds)
            .collect()
    })
}

const STEPS: u32 = if cfg!(debug_assertions) { 3 } else { 4 };

/// 1 ページのコードを、機械語と kwemu で動かし、機械語で書き換える。IC IVAU はどこでも省く。
///
/// kwemu は自分の書き込みだけを見て、覚えたコードを捨てる。機械語が黙って書くと、前の命令が動く。
#[test]
fn rewritten_code_matches_kwemu() {
    const STR: u32 = 0xb900_0083; // str w3, [x4]
    const fn movz(value: u32) -> u32 {
        0xd280_0000 | value << 5 // movz x0, #value
    }
    // 書き換えるページの 2 つの番地。物理ページは CODE + 1
    const PLAIN: u64 = LOW + 4096;
    const ALIAS: u64 = LOW + 5 * 4096;
    check(|lab| {
        for steps in sequences(16, STEPS) {
            lab.compare(&format!("{steps:?}"), |lab, jit| {
                // 書く側。別のページから、いろいろな大きさで書く
                lab.code(0, 0, &[STR, SVC]);
                lab.code(0, 8, &[0xad00_0480, SVC]); // stp q0, q1, [x4]
                lab.code(0, 16, &[0xf940_0086, SVC]); // ldr x6, [x4]
                // 書き換えられる側。機械語だけの物、kwemu から始まる物、自分のブロックを書き換える物
                lab.code(1, 0, &[NOP, movz(1), SVC, NOP]);
                lab.code(1, 8, &[UNTRANSLATED, movz(2), SVC, NOP]);
                lab.code(1, 16, &[STR, movz(3), SVC, NOP]);
                // 終わりまで kwemu だけで動く物。書き換えた後も、変換できない命令にする
                lab.code(1, 24, &[UNTRANSLATED, UNTRANSLATED + 1, 0]);
                lab.flush();
                let mut space = 0;
                let mut all = Vec::new();
                for (number, step) in (100..).zip(&steps) {
                    let run = |pc, target| {
                        lab.set_pc(0, pc);
                        let word = if target & 0xfff == 100 {
                            UNTRANSLATED + 1 + number % 16
                        } else {
                            movz(number)
                        };
                        lab.put(lab.regs(0) + 8 * 3, word.into());
                        lab.put(lab.regs(0) + 8 * 4, target);
                        // 16 バイトずつ、同じ命令の並びにする
                        let word = u64::from(movz(number + 50));
                        for (at, value) in [word << 32 | u64::from(NOP), u64::from(SVC)]
                            .into_iter()
                            .cycle()
                            .take(4)
                            .enumerate()
                        {
                            let value = if at % 2 == 1 {
                                value | u64::from(NOP) << 32
                            } else {
                                value
                            };
                            lab.put(lab.regs(0) + VECTORS + 8 * at as u64, value);
                        }
                        lab.run(jit, 0, 100)
                    };
                    all.push(match step {
                        0 => run(PLAIN, 0),
                        1 => run(ALIAS, 0),
                        2 => run(PLAIN + 32, 0),
                        3 => run(LOW, PLAIN + 4),
                        4 => run(LOW, ALIAS + 4),
                        5 => run(LOW, ALIAS + 36),
                        6 => run(LOW + 32, PLAIN + 16 * 2),
                        7 => run(LOW + 64, PLAIN),
                        8 => run(PLAIN + 64, PLAIN + 68),
                        9 => run(PLAIN + 64, ALIAS + 68),
                        10 => {
                            lab.flush_page(ALIAS);
                            continue;
                        }
                        11 => {
                            lab.flush();
                            continue;
                        }
                        12 => run(PLAIN + 96, 0),
                        13 => run(LOW, PLAIN + 100),
                        14 => run(LOW, ALIAS + 100),
                        _ => {
                            space ^= 1;
                            lab.enter(space);
                            continue;
                        }
                    });
                }
                // 最後に、どの古い物も残っていないか
                for pc in [PLAIN + 96, ALIAS + 96, PLAIN, ALIAS, PLAIN + 32, PLAIN + 64] {
                    lab.set_pc(0, pc);
                    lab.put(lab.regs(0) + 8 * 4, LOW + 8 * 4096);
                    all.push(lab.run(jit, 0, 100));
                }
                all
            });
        }
        assert!(lab.stats().translated > 10_000);
        lab.finish();
    });
}

/// 別のページのブロックに、連結とジャンプキャッシュで進めるようにしてから、行き先を変える。変え方を 2 つずつ続け、
/// つなぎ直した物も外れるかを見る。
#[test]
fn links_follow_every_change() {
    const TARGET: u64 = LOW + 4096;
    const ALIAS: u64 = LOW + 5 * 4096;
    const VALUE: u64 = 0xd280_0000; // movz x0, #0
    /// 値と、変えた後に x0 に入る値を受け取り、その値で動くか、フォールトするようにする
    type Change = fn(&Lab, bool, u64);
    fn written(lab: &Lab, value: u64) {
        lab.code(1, 0, &[(VALUE | value << 5) as u32]);
    }
    /// ゲストが `address` に書くか、IC IVAU をする
    fn guest(lab: &Lab, jit: bool, entry: u64, address: u64, value: u64) {
        lab.set_pc(0, LOW + 4 * entry);
        lab.put(lab.regs(0) + 8 * 3, VALUE | value << 5);
        lab.put(lab.regs(0) + 8 * 4, address);
        assert_eq!(lab.run(jit, 0, 100).kind, KIND_SYSCALL);
    }
    fn moved(lab: &Lab, value: u64, flags: u64) {
        // 2 ページの間を行き来する
        let page = CODE + 1 + value % 2;
        lab.code(1 + value % 2, 0, &[(VALUE | value << 5) as u32]);
        lab.map(0, 1, lab.entry(page, flags));
        lab.map(1, 1, lab.entry(page, flags));
    }
    fn range(lab: &Lab, start: u64, end: u64) {
        // SAFETY: タスクの中で呼ばれる
        unsafe { w2c_kernel_kw_flush_tlb_range(lab.kernel, lab.cpu, start, end) };
    }
    const CHANGES: [(&str, Change); 16] = [
        ("書いて全体", |lab, _, value| {
            moved(lab, value, ALL);
            lab.flush();
        }),
        ("書いて範囲", |lab, _, value| {
            moved(lab, value, ALL);
            lab.flush_page(TARGET);
        }),
        ("広い範囲", |lab, _, value| {
            moved(lab, value, ALL);
            range(lab, 0, u64::MAX);
        }),
        ("ページの一部の範囲", |lab, _, value| {
            moved(lab, value, ALL);
            range(lab, TARGET + 4095, TARGET + 4096);
        }),
        ("同じ根に入る", |lab, _, value| {
            moved(lab, value, ALL);
            lab.enter(0);
        }),
        ("別の根に入る", |lab, _, value| {
            moved(lab, value, ALL);
            lab.enter(1);
        }),
        ("実行の権限を外す", |lab, _, value| {
            moved(lab, value, ALL ^ PTE_EXECUTE);
            lab.flush_page(TARGET);
        }),
        ("アクセス済みを外す", |lab, _, value| {
            moved(lab, value, ALL ^ PTE_ACCESSED);
            lab.flush();
        }),
        ("項目を消す", |lab, _, value| {
            moved(lab, value, 0);
            lab.flush_page(TARGET);
        }),
        ("ゲストが書く", |lab, jit, value| {
            moved(lab, value + 1, ALL);
            lab.flush();
            guest(lab, jit, 32, TARGET, value);
        }),
        ("ゲストが別名から書く", |lab, jit, value| {
            moved(lab, 0, ALL);
            lab.flush();
            guest(lab, jit, 32, ALIAS, value);
        }),
        (
            "ゲストが、つないだ後に書く",
            |lab, jit, value| {
                moved(lab, value + 1, ALL);
                lab.flush();
                for _ in 0..3 {
                    through(lab, jit, 0);
                }
                guest(lab, jit, 32, TARGET, value);
            },
        ),
        ("IC IVAU", |lab, jit, value| {
            moved(lab, 0, ALL);
            lab.flush();
            for _ in 0..3 {
                through(lab, jit, 16);
            }
            written(lab, value);
            guest(lab, jit, 48, TARGET, 0);
        }),
        ("別名の IC IVAU", |lab, jit, value| {
            moved(lab, 0, ALL);
            lab.flush();
            for _ in 0..3 {
                through(lab, jit, 0);
            }
            written(lab, value);
            guest(lab, jit, 48, ALIAS, 0);
        }),
        ("分岐の側を書き換える", |lab, _, value| {
            moved(lab, 0, ALL);
            lab.code(3, 0, &[(VALUE | value << 5) as u32, SVC]);
            lab.code(0, 1, &[b(3 * 1024 - 1)]);
            lab.put(lab.regs(0) + 8 * 2, LOW + 3 * 4096);
            range(lab, LOW, LOW + 4 * 4096);
        }),
        ("何もしない", |_, _, _| {}),
    ];
    /// `entry` から、別のページを通って動かす。0 は直接の、16 は間接の分岐
    fn through(lab: &Lab, jit: bool, entry: u64) -> Seen {
        lab.set_pc(0, LOW + 4 * entry);
        lab.run(jit, 0, 100)
    }
    check(|lab| {
        for steps in sequences(CHANGES.len(), 2) {
            let names: Vec<_> = steps.iter().map(|step| CHANGES[*step].0).collect();
            let entered = Cell::new(0);
            lab.compare(&format!("{names:?}"), |lab, jit| {
                lab.code(0, 0, &[NOP, b(1023)]);
                lab.code(0, 16, &[NOP, 0xd61f_0040]); // br x2
                lab.code(0, 32, &[0xb900_0083, SVC]); // str w3, [x4]
                lab.code(0, 48, &[0xd50b_7524, SVC]); // ic ivau, x4
                for page in 1..3 {
                    lab.code(page, 0, &[(VALUE | 7 << 5) as u32, SVC]);
                }
                lab.put(lab.regs(0) + 8 * 2, TARGET);
                lab.flush();
                let mut all = Vec::new();
                let mut check = |expected: Option<u64>| {
                    for round in 0..3 {
                        for entry in [0, 16] {
                            let before = lab.stats();
                            let seen = through(lab, jit, entry);
                            let after = lab.stats();
                            if let Some(value) = expected {
                                let ran = seen.kind == KIND_SYSCALL && seen.regs[0] == value;
                                assert!(ran || seen.kind == KIND_FAULT, "{names:?}: {seen:x?}");
                            }
                            if jit && seen.kind == KIND_SYSCALL && round == 2 {
                                // 別のページまで、1 度入るだけで進む
                                assert_eq!(after.entered - before.entered, 1, "{names:?}");
                                assert_eq!(after.kwemu, before.kwemu);
                                entered.set(entered.get() + 1);
                            }
                            all.push(seen);
                        }
                    }
                };
                check(Some(7));
                // 分岐を書き換えた後は、変えたページを通らない
                let mut branched = None;
                for (value, step) in (100..).zip(&steps) {
                    CHANGES[*step].1(lab, jit, value);
                    let nothing = *step == CHANGES.len() - 1;
                    if CHANGES[*step].0 == "分岐の側を書き換える" {
                        branched = Some(value);
                    }
                    check((!nothing).then_some(branched.unwrap_or(value)));
                }
                all
            });
            assert!(entered.get() >= 2, "{names:?}");
        }
        assert!(lab.stats().linked > 500);
        lab.finish();
    });
}

/// 256 MiB 離れたページと版の欄を分け合い、その間にフラッシュなしで変わっても、別の版のブロックとはつながらない。
/// つながると、同じページの中の連結に見え、後でフラッシュしても外れない。
#[test]
fn pages_sharing_an_entry_do_not_mix_versions() {
    const FAR: u64 = LOW + (1 << 28);
    const VALUE: u32 = 0xd280_0000; // movz x0, #0
    check(|lab| {
        let value = |value: u32| VALUE | value << 5;
        for invalidate in [false, true] {
            lab.compare(&format!("IC IVAU {invalidate}"), |lab, jit| {
                // 21 は、他に使わないデータのページ
                lab.put(lab.page(TABLES + 1) + 8 * 130, lab.entry(21, PTE_VALID));
                lab.put(lab.page(21), lab.entry(CODE + 2, ALL));
                lab.code(0, 0, &[0xb400_0209, SVC]); // cbz x9, 64 バイト先
                lab.code(0, 16, &[value(1), SVC]);
                lab.code(0, 32, &[value(7), SVC]);
                lab.code(1, 0, &[b(-1024)]);
                lab.code(1, 8, &[0xd50b_7524, SVC]); // ic ivau, x4
                lab.code(2, 0, &[SVC]);
                lab.put(lab.regs(0) + 8 * 9, 0);
                lab.put(lab.regs(0) + 8 * 4, LOW + 64);
                lab.flush();
                let run = |pc, budget| {
                    lab.set_pc(0, pc);
                    lab.run(jit, 0, budget)
                };
                // 0 番のページの先頭まで、別のページからつなぎ、そこから先はつながない
                run(LOW + 128, 9);
                run(LOW + 4096, 2);
                run(LOW + 4096, 2);
                run(FAR, 9);
                // 変換した所も変えて、別の版にする
                lab.code(0, 16, &[value(2)]);
                lab.code(0, 32, &[value(8)]);
                run(LOW + 64, 9);
                run(LOW + 4096, 9);
                lab.code(0, 16, &[value(3)]);
                lab.code(0, 32, &[value(7)]); // 元の版に戻る
                if invalidate {
                    run(LOW + 4096 + 32, 9);
                } else {
                    lab.flush();
                }
                // フラッシュの前の見え方は決まっていないため、後だけを比べる
                let seen = [LOW + 4096, LOW, LOW + 64].map(|pc| run(pc, 9));
                assert!(seen.iter().all(|seen| seen.regs[0] == 3), "{jit} {seen:x?}");
                seen.into()
            });
        }
        lab.finish();
    });
}

/// 分かっているページの、動いたことのない所にカーネルが書いたコードは、フラッシュしなくても、書いたとおりに動く。
/// そこからゲストが別のコードを書き換えても、見落とさない。
#[test]
fn code_written_before_its_first_run_is_followed() {
    const TARGET: u64 = LOW + 2 * 4096;
    const VALUE: u32 = 0xd280_0000; // movz x0, #0
    check(|lab| {
        for old in [0, UNTRANSLATED, NOP, SVC] {
            for new in [
                &[UNTRANSLATED, 0xb900_0083, SVC][..], // str w3, [x4]
                &[0xb900_0083, SVC],
                &[0x885f_7c8c, 0x880e_7c83, SVC], // ldxr w12, [x4]; stxr w14, w3, [x4]
                &[VALUE | 9 << 5, SVC],
            ] {
                lab.compare(&format!("{old:#x} {new:x?}"), |lab, jit| {
                    lab.code(0, 0, &[SVC]);
                    lab.code(0, 32, &[old; 4]);
                    lab.code(2, 0, &[VALUE | 1 << 5, SVC]);
                    lab.put(lab.regs(0) + 8 * 4, TARGET);
                    lab.put(lab.regs(0) + 8 * 3, u64::from(VALUE | 5 << 5));
                    lab.flush();
                    let run = |pc| {
                        lab.set_pc(0, pc);
                        lab.run(jit, 0, 9)
                    };
                    let mut all = vec![run(TARGET), run(LOW)];
                    lab.code(0, 32, new);
                    all.extend([LOW + 128, TARGET, LOW, TARGET].map(run));
                    let expected = if new.len() == 2 && new[0] != 0xb900_0083 {
                        1
                    } else {
                        5
                    };
                    assert_eq!(all[5].regs[0], expected, "{jit}");
                    all
                });
            }
        }
        lab.finish();
    });
}

/// 同じ内容の別の物理ページに貼り替えた後は、同じ版を使い続けても、新しいページの今の内容と比べる。
#[test]
fn moved_pages_are_compared_with_their_new_memory() {
    const TARGET: u64 = LOW + 2 * 4096;
    const VALUE: u32 = 0xd280_0000; // movz x0, #0
    check(|lab| {
        for new in [
            &[VALUE | 5 << 5, SVC][..],
            &[UNTRANSLATED, 0xb900_0083, SVC], // str w3, [x4]
        ] {
            lab.compare(&format!("{new:x?}"), |lab, jit| {
                for page in [0, 1] {
                    lab.code(page, 0, &[SVC]);
                    lab.code(page, 32, &[VALUE | 1 << 5, SVC]);
                }
                lab.code(2, 0, &[VALUE | 1 << 5, SVC]);
                lab.put(lab.regs(0) + 8 * 4, TARGET);
                lab.put(lab.regs(0) + 8 * 3, u64::from(VALUE | 5 << 5));
                lab.flush();
                let run = |pc| {
                    lab.set_pc(0, pc);
                    lab.run(jit, 0, 9)
                };
                let mut all = vec![run(LOW)];
                lab.map(0, 0, lab.entry(CODE + 1, ALL));
                lab.flush();
                // 前と同じ版が、新しいページの物になる
                all.extend([LOW, TARGET].map(run));
                lab.code(1, 32, new);
                all.push(run(LOW + 128));
                if new.len() == 3 {
                    all.push(run(TARGET));
                }
                assert_eq!(all.last().unwrap().regs[0], 5, "{jit}");
                all
            });
        }
        lab.finish();
    });
}

/// 機械語が途中の 1 命令だけを kwemu に任せるときも、今の命令を見る。前の命令で判断すると、ゲストのストアを見落とす。
///
/// 実行済みの所をフラッシュせずに書き換えるため、新旧のどちらが動くかは決まっていない。書いたとおりに動くかだけを見る。
#[test]
fn single_steps_follow_the_current_code() {
    const TARGET: u64 = LOW + 2 * 4096;
    const VALUE: u32 = 0xd280_0000; // movz x0, #0
    check(|lab| {
        lab.reset();
        lab.code(0, 0, &[0x889f_fc83, SVC]); // stlr w3, [x4]
        lab.code(2, 0, &[VALUE | 1 << 5, SVC]);
        lab.map(0, 8, lab.entry(DATA, RW));
        for (register, value) in [
            (3, u64::from(VALUE | 5 << 5)),
            (4, LOW + 8 * 4096),
            (5, TARGET),
        ] {
            lab.put(lab.regs(0) + 8 * register, value);
        }
        lab.flush();
        let run = |pc| {
            lab.set_pc(0, pc);
            lab.run(true, 0, 9)
        };
        for pc in [LOW, LOW, TARGET, TARGET] {
            assert_eq!(run(pc).kind, KIND_SYSCALL);
        }
        // 揃っていない STLR は、機械語では終えられない
        lab.code(0, 0, &[0xb900_00a3]); // str w3, [x5]
        lab.put(lab.regs(0) + 8 * 4, LOW + 8 * 4096 + 1);
        run(LOW);
        let written = lab.word(lab.page(CODE + 2)) as u32 >> 5 & 0xffff;
        assert!(written == 5);
        assert_eq!(run(TARGET).regs[0], u64::from(written));
        lab.finish();
    });
}

/// どの種類の書き込みも、変換したコードに届けば、古い機械語を残さない。
#[test]
fn every_store_replaces_translated_code() {
    const TARGET: u64 = LOW + 4096;
    const PAIR: u64 = 0xd400_0001_d280_00e0; // movz x0, #7; svc
    let stores: [(&str, i64, &[u32]); 31] = [
        ("str w3, [x4]", 0, &[0xb900_0083]),
        ("str x3, [x4]", 0, &[0xf900_0083]),
        ("strb w3, [x4]", 0, &[0x3900_0083]),
        ("strh w3, [x4, #2]!", -2, &[0x7800_2c83]),
        ("str x3, [x4], #8", 0, &[0xf800_8483]),
        ("sttr x3, [x4]", 0, &[0xf800_0883]),
        ("str x3, [x4, x5]", -16, &[0xf825_6883]),
        ("stp x3, x10, [x4]", 0, &[0xa900_2883]),
        ("stp x10, x3, [x4]", -8, &[0xa900_0c8a]),
        ("stnp x3, x10, [x4]", 0, &[0xa800_2883]),
        ("str q0, [x4]", 0, &[0x3d80_0080]),
        ("stp q0, q1, [x4]", -16, &[0xad00_0480]),
        ("stlr x3, [x4]", 0, &[0xc89f_fc83]),
        ("dc zva, x4", 32, &[0xd50b_7424]),
        // ページをまたぐ。前のページは分岐の側
        ("str x3, [x4] (またぐ)", -4, &[0xf900_0083]),
        ("stp q0, q1, [x4] (またぐ)", -20, &[0xad00_0480]),
        ("ldxr, stxr", 0, &[0xc85f_7c8c, 0xc80e_7c83]),
        ("ldxp, stlxp", 0, &[0xc87f_348c, 0xc82e_a883]),
        ("st1 {v0.16b}, [x4]", 0, &[0x4c00_7080]),
        ("st1 {v0.16b-v3.16b}, [x4], #64", -48, &[0x4c9f_2080]),
        ("st4 {v0.4s-v3.4s}, [x4]", 0, &[0x4c00_0880]),
        ("st1 {v0.s}[1], [x4]", 0, &[0x0d00_9080]),
        ("st1 {v0.8b}, [x4], x5", 0, &[0x0c85_7080]),
        ("st2 {v31.d, v0.d}[0], [x4]", -8, &[0x0d20_849f]),
        ("st3 {v0.8h-v2.8h}, [x4]", -40, &[0x4c00_4480]),
        ("swp x3, x12, [x4]", 0, &[0xf823_808c]),
        ("ldset w3, w12, [x4]", 0, &[0xb823_308c]),
        ("cas x12, x3, [x4]", 0, &[0xc8ac_7c83]),
        // 書く番地が、任せる途中で決まる
        (
            "mrs、add、st1",
            -16,
            &[UNTRANSLATED, 0x9100_4084, 0x4c00_7080],
        ),
        (
            "mrs、ld1 の書き戻し、str",
            -16,
            &[UNTRANSLATED, 0x4cdf_7088, 0xf900_0083],
        ),
        (
            "mrs、st1 の書き戻し、str",
            -16,
            &[UNTRANSLATED, 0x4c85_7088, 0xf900_0083],
        ),
    ];
    for settings in [JitSettings::FIRST_RUN, JitSettings::REPEATED] {
        STORES.set(stores.to_vec());
        let exit = boot(settings, |lab| {
            for (name, offset, words) in STORES.take() {
                for alias in [0, 4 * 4096] {
                    lab.compare(&format!("{name} {alias:#x}"), |lab, jit| {
                        lab.code(0, 0, &[NOP, b(1023)]);
                        lab.code(0, 16, words);
                        lab.code(0, 16 + words.len() as u64, &[SVC]);
                        lab.code(1, 0, &[0xd280_0020, SVC, 0xd280_0040, SVC]);
                        let regs = lab.regs(0);
                        for (register, value) in [
                            (3, PAIR),
                            (10, PAIR),
                            (4, (TARGET + alias).wrapping_add_signed(offset)),
                            (5, 16),
                            (12, 0xd400_0001_d280_0020), // 前の内容
                        ] {
                            lab.put(regs + 8 * register, value);
                        }
                        for at in 0..8 {
                            lab.put(regs + VECTORS + 8 * at, PAIR);
                        }
                        lab.flush();
                        let run = |pc| {
                            lab.set_pc(0, pc);
                            lab.run(jit, 0, 100)
                        };
                        let mut all: Vec<_> = (0..6).map(|_| run(LOW)).collect();
                        assert_eq!((all[5].kind, all[5].regs[0]), (KIND_SYSCALL, 1));
                        all.push(run(LOW + 64));
                        for pc in [LOW, TARGET, TARGET + 4 * 4096, LOW] {
                            all.push(run(pc));
                        }
                        all
                    });
                }
            }
            assert!(lab.stats().linked > 40);
            lab.finish();
        });
        assert_eq!(exit, Exit::Halt(Halt::Halt));
    }
}

thread_local! {
    /// [`every_store_replaces_translated_code`] の、名前、書く番地とコードの差、命令
    static STORES: Cell<Vec<(&'static str, i64, &'static [u32])>> = const { Cell::new(Vec::new()) };
}

/// 今の項目では読めない所を kwemu が動かし続け、別のページへ進む。そこも、機械語で書き換えた後に古いままにならない。
#[test]
fn pages_reached_through_stale_entries_match_kwemu() {
    check(|lab| {
        for removed in [PTE_EXECUTE, PTE_VALID] {
            for forgotten in [false, true] {
                lab.compare(&format!("{removed:#x} {forgotten}"), |lab, jit| {
                    let target = LOW + 2 * 4096 + 4;
                    lab.code(0, 0, &[0xb900_0083, SVC]); // str w3, [x4]
                    lab.code(1, 0, &[UNTRANSLATED, b(1023)]);
                    lab.code(2, 0, &[UNTRANSLATED, UNTRANSLATED + 1, 0]);
                    lab.flush();
                    let run = |pc, budget| {
                        lab.set_pc(0, pc);
                        lab.put(lab.regs(0) + 8 * 3, u64::from(UNTRANSLATED + 7));
                        lab.put(lab.regs(0) + 8 * 4, target);
                        lab.run(jit, 0, budget)
                    };
                    // 書き込み用の表に入れてから、kwemu に項目を覚えさせ、フラッシュせずに外す
                    let mut all = vec![run(LOW, 100)];
                    lab.code(2, 1, &[UNTRANSLATED + 1]);
                    all.push(run(LOW + 4096, 1));
                    lab.map(0, 1, lab.entry(CODE + 1, ALL ^ removed));
                    if forgotten {
                        lab.flush_page(LAST); // JIT だけが、前の項目を忘れる
                    }
                    for pc in [LOW + 4096, LOW, LOW + 2 * 4096] {
                        all.push(run(pc, 100));
                    }
                    all
                });
            }
        }
        lab.finish();
    });
}

/// 今の項目では読めない所を kwemu が動かし、つないであるコードを書き換える。何を書いたかは、JIT には分からない。
#[test]
fn stores_from_unreadable_pages_replace_translated_code() {
    const TARGET: u64 = LOW + 2 * 4096;
    check(|lab| {
        for removed in [PTE_EXECUTE, PTE_VALID] {
            lab.compare(&format!("{removed:#x}"), |lab, jit| {
                lab.code(0, 0, &[NOP, b(2047)]);
                lab.code(1, 0, &[UNTRANSLATED, 0xb900_0083, SVC]); // str w3, [x4]
                lab.code(2, 0, &[0xd280_0020, SVC]); // movz x0, #1
                lab.put(lab.regs(0) + 8 * 3, 0xd280_0040); // movz x0, #2
                lab.put(lab.regs(0) + 8 * 4, TARGET);
                lab.flush();
                let run = |pc, budget| {
                    lab.set_pc(0, pc);
                    lab.run(jit, 0, budget)
                };
                // kwemu に項目を覚えさせ、フラッシュせずに外す。JIT だけが、前の項目を忘れる
                let mut all = vec![run(LOW + 4096, 1)];
                lab.map(0, 1, lab.entry(CODE + 1, ALL ^ removed));
                lab.flush_page(LAST);
                all.extend((0..3).map(|_| run(LOW, 100)));
                assert_eq!(all[3].regs[0], 1);
                all.push(run(LOW + 4096, 100));
                assert_eq!(all[4].kind, KIND_SYSCALL);
                for pc in [LOW, TARGET, LOW] {
                    all.push(run(pc, 100));
                    assert_eq!(all.last().unwrap().regs[0], 2);
                }
                all
            });
        }
        assert!(lab.stats().linked > 0);
        lab.finish();
    });
}

/// カーネルが項目と中身を変えながら、1 つのページを読み書きする。
#[test]
fn changed_entries_match_kwemu() {
    const PAGE: u64 = LOW + 8 * 4096;
    check(|lab| {
        let states = [
            (DATA, RW),
            (21, RW),
            (DATA, RW ^ PTE_WRITE ^ DIRTY),
            (DATA, RW ^ DIRTY),
            (DATA, RW ^ PTE_ACCESSED),
            (DATA, 0),
        ];
        let kinds = 2 + 3 * states.len();
        for steps in sequences(kinds, STEPS) {
            lab.compare(&format!("{steps:?}"), |lab, jit| {
                lab.code(0, 0, &[0xf940_0086, SVC, 0xf900_0083, SVC]); // ldr x6, [x4]; str x3, [x4]
                lab.put(lab.page(DATA) + 64, 1);
                lab.put(lab.page(21) + 64, 2);
                lab.flush();
                let mut all = Vec::new();
                for (number, step) in (1000..).zip(&steps) {
                    let access = |store: u64| {
                        lab.set_pc(0, LOW + 8 * store);
                        lab.put(lab.regs(0) + 8 * 3, number);
                        lab.put(lab.regs(0) + 8 * 4, PAGE + 64);
                        lab.run(jit, 0, 100)
                    };
                    match step.checked_sub(2) {
                        None => all.push(access(*step as u64)),
                        Some(change) => {
                            let (page, flags) = states[change / 3];
                            lab.map(0, 8, lab.entry(page, flags));
                            // カーネルが直に書いた物も見える
                            lab.put(lab.page(DATA) + 64, number + 100);
                            match change % 3 {
                                0 => lab.flush_page(PAGE),
                                1 => lab.flush(),
                                _ => lab.enter(0),
                            }
                            all.push(access(0));
                        }
                    }
                }
                all
            });
        }
        lab.finish();
    });
}

/// フラッシュしない変更。権限を足したなら、フォールトの後すぐに使える。外したなら、フラッシュまでは前のままでもよいが、
/// 結果は、前か後のどちらかになる。
#[test]
fn entries_changed_without_a_flush_are_old_or_new() {
    const PAGE: u64 = LOW + 8 * 4096;
    check(|lab| {
        let weaker = [
            RW ^ PTE_WRITE ^ DIRTY,
            RW ^ DIRTY,
            RW ^ PTE_ACCESSED,
            RW ^ PTE_USER,
            0,
        ];
        for flags in weaker {
            for store in [0, 1] {
                let access = |lab: &Lab, jit| {
                    lab.set_pc(0, LOW + 8 * store);
                    lab.put(lab.regs(0) + 8 * 4, PAGE);
                    lab.run(jit, 0, 100)
                };
                let start = |lab: &Lab, flags| {
                    lab.code(0, 0, &[0xf940_0086, SVC, 0xf900_0083, SVC]);
                    lab.map(0, 8, lab.entry(DATA, flags));
                    lab.flush();
                };
                lab.compare(&format!("足す {flags:#x} {store}"), |lab, jit| {
                    start(lab, flags);
                    let first = access(lab, jit);
                    lab.map(0, 8, lab.entry(DATA, RW));
                    vec![first, access(lab, jit), access(lab, jit)]
                });
                for jit in [false, true] {
                    lab.put(lab.cpu + ICOUNT, 1000);
                    lab.reset();
                    start(lab, RW);
                    assert_eq!(access(lab, jit).kind, KIND_SYSCALL);
                    lab.map(0, 8, lab.entry(DATA, flags));
                    let stale = access(lab, jit);
                    assert!([KIND_SYSCALL, KIND_FAULT].contains(&stale.kind));
                    lab.flush_page(PAGE);
                    let faults = store == 1
                        || flags & PTE_READ == 0
                        || flags != weaker[0] && flags != weaker[1];
                    let expected = if faults { KIND_FAULT } else { KIND_SYSCALL };
                    assert_eq!(access(lab, jit).kind, expected, "{flags:#x} {store} {jit}");
                }
            }
        }
        lab.finish();
    });
}

/// 続けた読み書き。前の命令の書き戻しと、残したフラグが、次に正しくつながる。
#[test]
fn sequences_of_accesses_match_kwemu() {
    const LENGTH: usize = 15;
    check(|lab| {
        lab.reset();
        map_data(lab);
        let random = &mut Random(0x55);
        let mut native = 0;
        for _ in 0..MEMORY_ROUNDS {
            let mut blocks = Vec::new();
            for page in 0..CODE_PAGES {
                for block in 0..(1024 / (LENGTH as u64 + 1)) {
                    // 固定したレジスタが、どの役にもなるように混ぜる
                    let mut order: Vec<u32> = (0..32).collect();
                    for at in (1..order.len()).rev() {
                        order.swap(at, random.below(at as u32 + 1) as usize);
                    }
                    // 番地に使う所の 31 は SP、他では XZR になる
                    let registers = Registers {
                        bases: &order[..8],
                        indexes: &order[8..10],
                        data: &order[10..],
                    };
                    let mut regs = random_registers(random, 0);
                    fill_vectors(random, &mut regs);
                    for index in registers.indexes {
                        set_register(&mut regs, *index, u64::from(random.below(16)));
                    }
                    for base in registers.bases {
                        let page = [8, 9, 16, 17][random.below(4) as usize];
                        let region = REGIONS[random.below(3) as usize];
                        let offset = u64::from(256 + random.below(3500));
                        // 排他と LSE のために、揃った番地も作る
                        let offset = if random.below(4) == 0 {
                            offset
                        } else {
                            offset & !15
                        };
                        set_register(&mut regs, *base, region + 4096 * page + offset);
                    }
                    let words: Vec<_> = (0..LENGTH)
                        .map(|_| match random.below(4) {
                            0 => {
                                let rd = registers.data[random.below(8) as usize];
                                integer_word(random, if rd == 31 { registers.data[9] } else { rd })
                            }
                            _ => {
                                // 番地と値が同じ物も混ぜる。31 は番地では SP になる
                                let base = registers.bases[random.below(8) as usize];
                                let other = registers.bases[usize::from(registers.bases[0] == 31)];
                                let bases = if base == 31 { [31, other] } else { [base; 2] };
                                let data = [registers.data, &[base]].concat();
                                let registers = Registers {
                                    bases: &bases,
                                    data: &data,
                                    ..registers
                                };
                                memory_word(random, &registers, true).word
                            }
                        })
                        .chain([SVC])
                        .collect();
                    let index = block * (LENGTH as u64 + 1);
                    lab.code(page, index, &words);
                    blocks.push((LOW + 4096 * page + 4 * index, regs, words));
                }
            }
            lab.flush();
            let before = Contents::read(lab);
            for (pc, mut regs, words) in blocks {
                regs[PC as usize..PC as usize + 8].copy_from_slice(&pc.to_le_bytes());
                for budget in [100, 1 + u64::from(random.below(LENGTH as u32))] {
                    let stats = lab.stats();
                    compare_from(lab, &regs, CLOSED, budget, &before, &|| {
                        format!("{words:08x?} {budget}")
                    });
                    native += lab.stats().translated - stats.translated;
                }
            }
        }
        println!("機械語の命令 {native}、{:?}", lab.stats());
        assert_eq!(lab.stats().refused, 0);
        assert!(native > MEMORY_ROUNDS * 256 * 8);
        lab.finish();
    });
}

/// 読み書きの命令を置き直す回数
const MEMORY_ROUNDS: u64 = if cfg!(debug_assertions) { 1 } else { 12 };

/// `bases` と重ならないレジスタ
fn indexes(random: &mut Random, bases: &[u32]) -> [u32; 1] {
    loop {
        let index = random.below(31);
        if !bases.contains(&index) {
            return [index];
        }
    }
}

fn set_register(regs: &mut [u8], register: u32, value: u64) {
    let at = 8 * register as usize;
    regs[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn fill_vectors(random: &mut Random, regs: &mut [u8]) {
    regs[VECTORS as usize..].fill_with(|| random.next() as u8);
}

/// `word` が `target` に触るように、番地のレジスタを決める。
fn aim(random: &mut Random, regs: &mut [u8], word: &MemoryWord, target: u64) {
    let mut index = 0;
    if let Some(by) = &word.index {
        index = random.value();
        set_register(regs, by.register, index);
    }
    if let Some(base) = word.base {
        set_register(regs, base, word.base_for(target, index));
    }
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
                // JIT だけが、前の項目を忘れる
                lab.flush_page(LAST);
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
