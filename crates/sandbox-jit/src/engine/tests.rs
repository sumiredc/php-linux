//! kwemu の代わりに、[`Machine::interpret`] を使う。本物の kwemu との比較は `sandbox-worker` の
//! `jit/differential.rs` にある。

use std::cell::RefCell;
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;
use std::{io, process, thread};

use super::*;
use crate::decode::decode;
use crate::guest::Permission;
use crate::state;

mod leaving;

const NOP: u32 = 0xd503_201f;
const SVC: u32 = 0xd400_0001;
/// MRS X1, ID_AA64ISAR0_EL1。値が有効な拡張で決まるため、変換しない
const UNTRANSLATED: u32 = 0xd538_0601;

const fn b(insns: i32) -> u32 {
    0x1400_0000 | insns as u32 & 0x3ff_ffff
}

const CPU: u64 = 4096;
const REGS: u64 = CPU + CPU_SIZE;
const INTERRUPT: u64 = 64;
const TABLES: u64 = REGS + 4096;
const PAGES: u64 = TABLES + 4 * 4096;
const PC0: u64 = 0x40_0000;
const LEAF: u64 = PTE_VALID | PTE_READ | PTE_EXECUTE | PTE_USER | PTE_ACCESSED;

struct Machine {
    memory: RefCell<Vec<u8>>,
    engine: Engine,
    stats: Cell<Stats>,
}

/// `kw_run` の後の状態
#[derive(Debug, PartialEq, Eq)]
struct End {
    kind: u32,
    pc: u64,
    left: u64,
    retired: u64,
}

/// 壊れると終わらないテストを、1 分で止める。スレッドは外から止められないため、プロセスごと終える。
fn ends<T>(test: impl FnOnce() -> T) -> T {
    let (sender, receiver) = mpsc::channel::<()>();
    let name = thread::current().name().unwrap_or_default().to_owned();
    thread::spawn(move || {
        if receiver.recv_timeout(Duration::from_secs(60)) == Err(RecvTimeoutError::Timeout) {
            let _ = writeln!(io::stderr(), "{name} が終わらない");
            process::abort();
        }
    });
    let result = test();
    drop(sender);
    result
}

impl Machine {
    /// `pages` ページのコードを、[`PC0`] から並べる。
    fn new(pages: u64, limits: Limits) -> Self {
        let size = PAGES + pages * 4096;
        let machine = Self {
            memory: RefCell::new(vec![0; size as usize]),
            engine: Engine::new(Settings::FIRST_RUN, limits).unwrap(),
            stats: Cell::default(),
        };
        machine.put(CPU + PGD, TABLES);
        machine.put(CPU + IRQ_PENDING, INTERRUPT);
        let entry = |page: u64, flags| page >> 12 << 10 | flags;
        machine.put(TABLES, entry(TABLES + 4096, PTE_VALID));
        machine.put(TABLES + 4096, entry(TABLES + 8192, PTE_VALID));
        machine.put(TABLES + 8192 + 8 * 2, entry(TABLES + 12288, PTE_VALID));
        assert!(pages <= 512);
        for page in 0..pages {
            let entry = entry(PAGES + 4096 * page, LEAF);
            machine.put(TABLES + 12288 + 8 * page, entry);
        }
        machine
    }

    fn put(&self, address: u64, value: u64) {
        let at = address as usize;
        self.memory.borrow_mut()[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    /// [`PC0`] から `index` 番目の命令から、`words` を書く。
    fn code(&self, index: usize, words: &[u32]) {
        let start = PAGES as usize + 4 * index;
        let mut memory = self.memory.borrow_mut();
        for (at, word) in (start..).step_by(4).zip(words) {
            memory[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }

    /// カーネルが書き換え、フラッシュする。
    fn rewrite(&mut self, index: usize, words: &[u32]) {
        self.code(index, words);
        self.engine.flush(Flush::All);
    }

    fn guest(&self) -> Guest {
        let mut memory = self.memory.borrow_mut();
        // SAFETY: 大きさは変えない。動かす間は、この Guest だけを通して触る
        unsafe { Guest::new(memory.as_mut_ptr(), memory.len() as u64, CPU, REGS) }
    }

    /// 本物の kwemu の代わり。[`STORE`] は、書けて 1 ページに収まれば書く。知らない命令は、何もせずに終える。0 は違法な命令
    fn interpret(guest: &Guest) -> u32 {
        loop {
            let (left, pc) = (guest.cpu(BUDGET), guest.regs(PC));
            if left == 0 {
                return guest.set_event(KIND_BUDGET);
            }
            if guest.word(INTERRUPT).unwrap() as u32 != 0 {
                return guest.set_event(6);
            }
            let Some(words) = guest.code(pc) else {
                return guest.set_event(KIND_FAULT);
            };
            let word = words.as_slice()[0];
            if word == 0 {
                return guest.set_event(3);
            }
            let address = guest.regs(8 * 8);
            if word == STORE
                && address % 4096 <= 4096 - 8
                && let Some(page) = guest.page(address)
                && page.allows(Permission::Write)
            {
                let target = (page.host + address % 4096) as *mut u64;
                // SAFETY: ページの全体が線形メモリに収まり、その中の 8 バイト
                unsafe { target.write_unaligned(guest.regs(8 * 6)) };
            }
            let offset = match decode(word, Features::NONE) {
                Some(Insn::Branch { offset, .. }) => offset,
                _ => 4,
            };
            guest.set_regs(PC, pc.wrapping_add_signed(offset));
            guest.set_cpu(BUDGET, left - 1);
            guest.set_cpu(ICOUNT, guest.cpu(ICOUNT) + 1);
            if word == SVC {
                return guest.set_event(KIND_SYSCALL);
            }
        }
    }

    /// `Jit::run` と同じ手順で動かす。
    fn run(&mut self, pc: u64, budget: u64) -> End {
        let guest = self.guest();
        guest.set_regs(PC, pc);
        guest.set_cpu(BUDGET, budget);
        let before = guest.cpu(ICOUNT);
        let mut run = Run::begin(&guest, &self.stats).unwrap();
        let kind = loop {
            // SAFETY: guest() のとおり
            match unsafe { self.engine.advance(&guest, &mut run) } {
                Next::Event(kind) => break kind,
                Next::Kwemu => {
                    let kind = Self::interpret(&guest);
                    if let Some(kind) = self.engine.returned(&guest, &mut run, kind) {
                        break kind;
                    }
                }
            }
        };
        End {
            kind,
            pc: guest.regs(PC),
            left: guest.cpu(BUDGET),
            retired: guest.cpu(ICOUNT) - before,
        }
    }

    /// `run` と、その間に増えた統計
    fn counted(&mut self, pc: u64, budget: u64) -> (End, Stats) {
        let before = self.stats.get();
        let end = self.run(pc, budget);
        let after = self.stats.get();
        let stats = Stats {
            translated: after.translated - before.translated,
            kwemu: after.kwemu - before.kwemu,
            refused: after.refused - before.refused,
            entered: after.entered - before.entered,
            linked: after.linked - before.linked,
        };
        assert_eq!(stats.translated + stats.kwemu, end.retired);
        (end, stats)
    }
}

const fn end(kind: u32, pc: u64, left: u64, retired: u64) -> End {
    End {
        kind,
        pc,
        left,
        retired,
    }
}

/// どこで命令数が尽きても、その命令で止まる。機械語だけで動く。
#[test]
fn the_budget_ends_at_any_instruction() {
    let mut machine = Machine::new(1, Limits::DEFAULT);
    // 5 命令の輪。3 番目で別のブロックに分かれる
    machine.code(0, &[NOP, NOP, b(2), SVC, NOP, b(-5)]);
    for budget in 0..40 {
        let order = [0, 1, 2, 4, 5];
        let expected = end(KIND_BUDGET, PC0 + 4 * order[budget % 5], 0, budget as u64);
        let (actual, stats) = machine.counted(PC0, budget as u64);
        assert_eq!(actual, expected);
        assert_eq!((stats.kwemu, stats.refused), (0, 0), "{budget}");
    }
    // 自分だけに戻る輪は、1 度入れば尽きるまで回る
    machine.rewrite(0, &[NOP, NOP, b(-2)]);
    for budget in [1, 2, 3, 100, 100_001] {
        let pc = PC0 + 4 * (budget % 3);
        assert_eq!(machine.run(PC0, budget), end(KIND_BUDGET, pc, 0, budget));
    }
    // 大きすぎて符号付きに収まらない数でも、終わりまで正しく数える
    machine.rewrite(0, &[NOP, SVC]);
    let expected = end(KIND_SYSCALL, PC0 + 8, u64::MAX - 2, 2);
    assert_eq!(machine.run(PC0, u64::MAX), expected);
}

#[test]
fn hot_code_is_translated_at_the_given_run() {
    let mut machine = Machine::new(1, Limits::DEFAULT);
    machine.engine.translate_from = 3;
    machine.code(0, &[NOP, UNTRANSLATED, SVC]);
    let translated = [(); 5].map(|()| machine.counted(PC0, 100).1.translated);
    // 変換しない命令の後の SVC は、NOP が別のブロックになってから数え始める
    assert_eq!(translated, [0, 0, 1, 1, 2]);
}

/// 回数の表でぶつかる 2 か所を往復しても、いずれ機械語で動く。
#[test]
fn colliding_places_are_translated() {
    let limits = Limits {
        counters: 1,
        ..Limits::DEFAULT
    };
    let mut machine = Machine::new(1, limits);
    machine.engine.translate_from = 100;
    machine.code(0, &[NOP, b(9)]);
    machine.code(10, &[NOP, b(-11)]);
    let (end, stats) = machine.counted(PC0, 10_000);
    assert_eq!(end.retired, 10_000);
    assert!(stats.translated > 9_000, "{stats:?}");
}

/// カーネルのメモリが壊れていて、`budget` の減り方が偽でも、止まらずにカーネルへ戻る。
#[test]
fn false_budgets_are_survived() {
    let mut machine = Machine::new(1, Limits::DEFAULT);
    machine.code(0, &[UNTRANSLATED, b(-1)]);
    let guest = machine.guest();
    // 進んだ数の合計が、u64 を超える
    for left in [0, 0, u64::MAX, 1] {
        guest.set_regs(PC, PC0);
        guest.set_cpu(BUDGET, u64::MAX);
        let mut run = Run::begin(&guest, &machine.stats).unwrap();
        run.lent = u64::MAX;
        guest.set_cpu(BUDGET, left);
        let event = machine.engine.returned(&guest, &mut run, 6);
        assert_eq!(event, Some(6));
        assert_eq!(guest.cpu(BUDGET), left);
    }
}

/// ブロックの途中で尽きるとき、aarch64 では、続けて起きるまで 1 命令ごとに引く版を作らない。どちらで動いても同じ所で止まる。
#[test]
fn rare_ends_are_left_to_kwemu() {
    let mut machine = Machine::new(1, Limits::DEFAULT);
    machine.engine.translate_from = 2;
    machine.code(0, &[NOP, NOP, NOP, SVC]);
    for _ in 0..3 {
        machine.run(PC0, 100);
    }
    let kwemu = [(); 40].map(|()| {
        let (actual, stats) = machine.counted(PC0, 2);
        assert_eq!(actual, end(KIND_BUDGET, PC0 + 8, 0, 2));
        stats.kwemu
    });
    let left = kwemu.iter().take_while(|count| **count == 2).count();
    assert_eq!(left, usize::from(METERED_FROM - 1));
    assert!(kwemu[left..].iter().all(|count| *count == 0), "{kwemu:?}");
}

/// 内容が変われば、フラッシュの後は新しい物が動く。元に戻れば、前の物を使う。
#[test]
fn changed_code_is_translated_again() {
    let mut machine = Machine::new(1, Limits::DEFAULT);
    machine.code(0, &[NOP, NOP, SVC]);
    assert_eq!(machine.run(PC0, 9), end(KIND_SYSCALL, PC0 + 12, 6, 3));
    machine.rewrite(1, &[SVC]);
    assert_eq!(machine.run(PC0, 9), end(KIND_SYSCALL, PC0 + 8, 7, 2));
    machine.rewrite(1, &[0]);
    assert_eq!(machine.run(PC0, 9), end(3, PC0 + 4, 8, 1));
    let used = machine.engine.area.next();
    machine.rewrite(1, &[NOP]);
    assert_eq!(machine.run(PC0, 9), end(KIND_SYSCALL, PC0 + 12, 6, 3));
    assert_eq!(machine.engine.area.next(), used);
}

/// 動かせる番地がどれだけ多くても、記録は上限を超えず、動き続ける。
#[test]
fn many_addresses_fit_in_bounded_memory() {
    const PAGES: u64 = 32;
    let limits = Limits {
        blocks: 1000,
        versions: 20,
        sites: 500,
        sets: 64,
        counters: 64,
    };
    let mut machine = Machine::new(PAGES, limits);
    let count = PAGES as usize * 1024;
    let words: Vec<_> = (0..count)
        .map(|index| if index % 3 == 2 { b(1) } else { NOP })
        .collect();
    machine.code(0, &words);
    machine.code(count - 1, &[b(1 - count as i32)]);
    let empty = machine.engine.area.next();
    let mut largest = empty;
    let mut resets = 0;
    let mut last = empty;
    for round in 0..20 {
        // 毎回違う所で尽きさせ、1 命令ごとに引く版も作る
        for budget in [1, 2, 7001, 40_000] {
            let pc = PC0 + 4 * (round * 1021 % count as u64);
            let (end, stats) = machine.counted(pc, budget);
            assert_eq!((end.kind, end.left), (KIND_BUDGET, 0));
            assert_eq!((stats.kwemu, stats.refused), (0, 0));
            let next = machine.engine.area.next();
            resets += u32::from(next < last);
            largest = largest.max(next);
            last = next;
        }
    }
    assert!(resets > 10, "{resets}");
    assert!(largest - empty < 1000 * 1024);
}

/// 記録に入りきらない広いコードを回り続けても、作っては捨てることを繰り返さない。狭いループは変換する。
#[test]
fn translation_backs_off_when_code_does_not_fit() {
    const PAGES: u64 = 32;
    let limits = Limits {
        versions: 20,
        ..Limits::DEFAULT
    };
    let mut machine = Machine::new(PAGES, limits);
    machine.engine.translate_from = 4;
    let count = PAGES as usize * 1024;
    machine.code(0, &vec![NOP; count]);
    machine.code(count - 1, &[b(1 - count as i32)]);
    machine.code(8, &[NOP, b(-1)]);
    let round = |machine: &mut Machine| {
        let before = machine.engine.reset_at;
        let translated = machine.counted(PC0 + 64, count as u64 - 16).1.translated;
        (translated > 0, machine.engine.reset_at != before)
    };
    let rounds: Vec<_> = (0..50).map(|_| round(&mut machine)).collect();
    // 4 周目の途中で一杯になり、捨てる
    assert_eq!(rounds[..3], [(false, false); 3]);
    assert_eq!(rounds[3], (true, true));
    assert_eq!(rounds[4..], [(false, false); 46]);
    // 前の回数は忘れ、捨てた周から数え直す
    assert_eq!(machine.engine.blocks.count(PC0 + 64), 47);

    let stats = machine.counted(PC0 + 32, 10_000).1;
    assert!(stats.translated > 7_000, "{stats:?}");

    // 十分に動いたら、元の回数に戻す
    let mut total = machine.stats.get();
    total.kwemu = total.kwemu.wrapping_sub(CALM);
    machine.engine.reset_at = total;
    assert_eq!(round(&mut machine), (true, true));
    // 機械語がよく動いていれば、捨てた後もすぐに変換する
    machine.engine.patient = false;
    machine.engine.reset_at.translated = total.translated.wrapping_sub(2 * WORTHWHILE);
    let run = Run::begin(&machine.guest(), &machine.stats).unwrap();
    machine.engine.reset(&run);
    assert!(!machine.engine.patient);
}

/// 機械語の領域が先に一杯になっても、全て捨てて続ける。
#[test]
fn a_full_code_area_starts_over() {
    let mut machine = Machine::new(1, Limits::DEFAULT);
    machine.code(0, &[NOP, NOP, b(-2)]);
    let empty = machine.engine.area.next();
    machine.run(PC0, 6);
    machine.engine.area.skip_links(crate::code::LINKS - 1);
    // 1 命令ごとに引く版が入らない所と、新しいブロックが入らない所
    machine.rewrite(0, &[NOP, NOP, b(2)]);
    machine.rewrite(4, &[SVC]);
    let (end, stats) = machine.counted(PC0, 2);
    assert_eq!((end.pc, end.left), (PC0 + 8, 0));
    assert_eq!((stats.kwemu, stats.refused), (0, 0));
    let expected = super::tests::end(KIND_SYSCALL, PC0 + 20, 5, 4);
    assert_eq!(machine.run(PC0, 9), expected);
    assert!(machine.engine.area.next() - empty < 1024);
}

/// ホストに CRC32 などの命令がなければ、その命令だけを kwemu に任せる。LSE は、ホストになくても変換する。
#[test]
fn missing_host_extensions_are_left_to_kwemu() {
    use crate::arm64::usable_with;
    const CRC32X: u32 = 0x9ac3_4c41; // crc32x w1, w2, x3
    let guest = Features::from_bits(u64::MAX);
    assert_eq!(usable_with(guest, guest), guest);
    let without = guest.without(Features::CRC32);
    assert_eq!(usable_with(guest, without), without);
    assert!(usable_with(guest, Features::NONE).contains(Features::LSE));
    assert!(!usable_with(guest, Features::NONE).contains(Features::AES));
    let mut machine = Machine::new(1, Limits::DEFAULT);
    machine.engine.features = without;
    machine.code(0, &[NOP, CRC32X, NOP, SVC]);
    for _ in 0..3 {
        let (actual, stats) = machine.counted(PC0, 9);
        assert_eq!(actual, end(KIND_SYSCALL, PC0 + 16, 5, 4));
        assert_eq!((stats.translated, stats.kwemu, stats.refused), (3, 1, 0));
    }
}

/// 通らなかったブロックは kwemu で動き、同じ内容なら 1 度しか変換しない。
#[test]
fn refused_blocks_run_in_kwemu() {
    let mut machine = Machine::new(1, Limits::DEFAULT);
    machine.engine.sabotage = Some(|translation| translation.code.push(0));
    machine.code(0, &[NOP, NOP, SVC]);
    for refused in [1, 0, 0] {
        let (actual, stats) = machine.counted(PC0, 9);
        assert_eq!(actual, end(KIND_SYSCALL, PC0 + 12, 6, 3));
        assert_eq!((stats.kwemu, stats.refused), (3, refused));
    }
    // 内容が変われば、変換し直す
    machine.engine.sabotage = None;
    assert_eq!(machine.counted(PC0, 9).1.translated, 0);
    machine.rewrite(1, &[b(1)]);
    assert_eq!(machine.counted(PC0, 9).1.translated, 3);
    // 1 命令ごとに引く版だけが通らない
    machine.engine.sabotage = Some(|translation| {
        if translation.metered {
            translation.code.push(0);
        }
    });
    machine.rewrite(1, &[NOP]);
    machine.rewrite(3, &[NOP, NOP, SVC]);
    let pc = PC0 + 12;
    assert_eq!(machine.counted(pc, 9).1.translated, 3);
    for refused in [1, 0, 0] {
        let (actual, stats) = machine.counted(pc, 2);
        assert_eq!(actual, end(KIND_BUDGET, pc + 8, 0, 2));
        assert_eq!((stats.kwemu, stats.refused), (2, refused));
    }
}

/// LDR X6, [X8] と STR X6, [X8]
const LOAD: u32 = 0xf940_0106;
const STORE: u32 = 0xf900_0106;

/// 読み書きも機械語だけで動く。補充できない番地では、その命令だけを kwemu に任せる。
#[test]
fn accesses_run_as_machine_code() {
    let mut machine = Machine::new(2, Limits::DEFAULT);
    let entry = (PAGES + 4096) >> 12 << 10 | LEAF | PTE_WRITE | PTE_DIRTY;
    machine.put(TABLES + 12288 + 8, entry);
    machine.code(0, &[LOAD, STORE, NOP, b(-3)]);
    let data = PC0 + 4096;
    machine.put(REGS + 8 * 8, data + 8);
    assert_eq!(machine.counted(PC0, 100).1.kwemu, 0);
    // フラッシュの後も、1 度の補充で続く
    for flush in [
        Flush::All,
        Flush::AddressSpace(TABLES),
        Flush::Range {
            start: data,
            end: data + 1,
        },
    ] {
        machine.engine.flush(flush);
        assert_eq!(machine.counted(PC0, 100).1.kwemu, 0);
    }
    // ページをまたぐ。kwemu の代わりは、何もせずに進める
    machine.put(REGS + 8 * 8, data + 4092);
    assert_eq!(machine.counted(PC0, 100).1.kwemu, 50);
    // 実行したページへの書き込みだけを任せる
    machine.put(REGS + 8 * 8, data + 16);
    machine.code(1024, &[SVC]);
    assert_eq!(machine.run(data, 9).kind, KIND_SYSCALL);
    assert_eq!(machine.counted(PC0, 100).1.kwemu, 25);
    machine.engine.flush(Flush::All);
    assert_eq!(machine.counted(PC0, 100).1.kwemu, 0);
    // 別の道で kwemu が動いた後は、全体のフラッシュまで書かない
    machine.engine.lose_track();
    assert_eq!(machine.counted(PC0, 100).1.kwemu, 25);
    machine.engine.flush(Flush::All);
    assert_eq!(machine.counted(PC0, 100).1.kwemu, 0);
    assert_eq!(machine.stats.get().refused, 0);
}

/// 側出口は、飛ばした命令を数えない。
#[test]
fn side_exits_count_only_retired_instructions() {
    use crate::host::translate::tests::with_side_exit;
    for (x0, whole, pc) in [(0, 6, 6), (1, 4, 6)] {
        let mut machine = Machine::new(1, Limits::DEFAULT);
        // 2 番目から 4 番目へ飛ぶ。kwemu の代わりは飛ばないため、機械語だけを見る
        machine.engine.sabotage = Some(|t| {
            if t.insns == 6 {
                *t = with_side_exit(PC0, 6, 1, PC0 + 16, t.metered);
            }
        });
        machine.code(0, &[NOP, NOP, NOP, NOP, NOP, NOP, 0]);
        machine.put(REGS, x0);
        let (actual, stats) = machine.counted(PC0, 100);
        assert_eq!(actual, end(3, PC0 + 4 * pc, 100 - whole, whole));
        assert_eq!((stats.translated, stats.refused), (whole, 0));
        // 途中で尽きる
        let order: &[u64] = if x0 == 0 {
            &[0, 1, 2, 3, 4, 5]
        } else {
            &[0, 1, 4, 5]
        };
        for (budget, at) in order.iter().enumerate().skip(1) {
            let budget = budget as u64;
            let expected = end(KIND_BUDGET, PC0 + 4 * at, 0, budget);
            assert_eq!(machine.counted(PC0, budget).0, expected);
        }
    }
}

/// レジスタと NZCV と TPIDR は、2 つのタスクで混ざらず、機械語の書いた値が `kw_regs` に戻る。
#[test]
fn state_of_each_task_is_kept() {
    let mut machine = Machine::new(1, Limits::DEFAULT);
    // msr tpidr_el0, x4; msr nzcv, x5; add x6, x4, #1; add sp, x4, #2; svc
    let write = [0xd51b_d044, 0xd51b_4205, 0x9100_0486, 0x9100_089f, SVC];
    // mrs x7, tpidr_el0; mrs x8, nzcv; svc
    let read = [0xd53b_d047, 0xd53b_4208, SVC];
    machine.code(0, &write);
    machine.code(16, &read);
    let mut saved = [vec![0; REGS_SIZE as usize], vec![0; REGS_SIZE as usize]];
    let range = REGS as usize..(REGS + REGS_SIZE) as usize;
    for round in 0..6 {
        for (task, saved) in (0_u64..).zip(&mut saved) {
            machine.memory.borrow_mut()[range.clone()].copy_from_slice(saved);
            let (tpidr, nzcv) = (round << 32 | (task + 1) << 60, (round + task * 5) << 28);
            let guest = machine.guest();
            if round > 0 {
                machine.counted(PC0 + 64, 100);
                let before = (
                    (round - 1) << 32 | (task + 1) << 60,
                    (round - 1 + task * 5) << 28,
                );
                assert_eq!((guest.regs(8 * 7), guest.regs(8 * 8)), before);
            }
            guest.set_regs(8 * 4, tpidr);
            guest.set_regs(8 * 5, nzcv);
            let (end, stats) = machine.counted(PC0, 100);
            assert_eq!(
                (end.kind, stats.translated, stats.kwemu),
                (KIND_SYSCALL, 5, 0)
            );
            assert_eq!(guest.regs(THREAD_POINTER), tpidr);
            assert_eq!(guest.regs_half(NZCV), nzcv as u32);
            assert_eq!(
                (guest.regs(8 * 6), guest.regs(8 * 31)),
                (tpidr + 1, tpidr + 2)
            );
            saved.copy_from_slice(&machine.memory.borrow()[range.clone()]);
        }
    }
}

/// カーネルのタスクは、ホスト関数のために 64 KiB のスタックを残す。変換と検証は、そこに収まる。
#[test]
fn translating_fits_in_a_small_stack() {
    let small = thread::Builder::new().stack_size(STACK);
    let run = small.spawn(|| {
        let mut machine = Machine::new(1, Limits::DEFAULT);
        let mut words = [NOP; 1024];
        words[63] = b(-63);
        machine.code(0, &words);
        for budget in [64, 63, 200] {
            assert_eq!(machine.run(PC0, budget).retired, budget);
        }
        // 機械語の長い命令、途中の分岐、フラグの書き出しが続くブロック:
        // adcs x9, x10, x11; rbit x9, x10; sdiv x9, x10, x11; ccmp x9, x10, #5, hi; tbz x9, #3, +32;
        // stp q0, q1, [x9], #32; ldar x9, [x10]; dc zva, x9
        let long = [
            0xba0b_0149,
            0xdac0_0149,
            0x9acb_0d49,
            0xfa4a_8125,
            0x3618_0109,
            0xac81_0520,
            0xc8df_fd49,
            0xd50b_7429,
        ];
        for word in long {
            machine.rewrite(0, &[word; 64]);
            machine.run(PC0, 64);
            machine.run(PC0, 63);
        }
        for (word, long) in words.iter_mut().zip(long.iter().cycle()).take(63) {
            *word = *long;
        }
        machine.rewrite(0, &words);
        machine.run(PC0, 200);
        assert_eq!(machine.stats.get().refused, 0);
    });
    run.unwrap().join().unwrap();
}

/// 溢れると、テストのプロセスごと終わる。スレッド自体が使う分も入る
const STACK: usize = 48 << 10;

/// X0 を `value` にする MOVZ
const fn movz(value: u32) -> u32 {
    0xd280_0000 | value << 5
}
/// BR X1
const BR: u32 = 0xd61f_0020;

impl Machine {
    fn x0(&self) -> u64 {
        self.guest().regs(0)
    }

    /// 仮想ページ `at` に、`page` 番目のページを置く。
    fn map(&self, at: u64, page: u64, flags: u64) {
        let entry = (PAGES + 4096 * page) >> 12 << 10 | flags;
        self.put(TABLES + 12288 + 8 * at, entry);
    }

    /// 表どうしが食い違っていないか。
    fn assert_consistent(&mut self) {
        let guest = self.guest();
        let Engine {
            area,
            blocks,
            versions,
            tlb,
            ..
        } = &mut self.engine;
        let whole: Vec<_> = blocks.whole().collect();
        let leads = |pc, version, code| {
            let found = whole.contains(&(pc, version, code));
            assert!(found, "{pc:#x} の版 {version} のブロックではない");
        };
        let state = area.state();
        for (index, epoch) in state.epochs.iter().enumerate() {
            if *epoch == 0 {
                continue;
            }
            assert_eq!(epoch << 16, 0);
            let number = (epoch >> 48) as u16;
            let page = versions.page_of(number);
            assert_eq!(state::epoch_entry(page), index);
            // フラッシュしない変更はしないため、今の項目と同じ
            let linear = guest.code_page(page << 12).expect("実行できる");
            assert!(tlb.is_executed(linear), "印のないページが分かっている");
            assert!(versions.knows_any());
        }
        for entry in state.jump_cache.iter().filter(|entry| entry.code != 0) {
            leads(
                entry.tag & ((1 << 48) - 1),
                (entry.tag >> 48) as u16,
                entry.code,
            );
        }
        for entry in state
            .tlb
            .iter()
            .flatten()
            .filter(|entry| entry.write_page != 0)
        {
            let linear = entry.write_page - guest.identity().0;
            assert!(!tlb.is_executed(linear), "実行したページに書ける");
        }
        let known: Vec<_> = area
            .links()
            .filter(|(_, _, linked)| *linked)
            .map(|(link, far, _)| (link, far))
            .collect();
        for (link, far) in known {
            if far {
                let version = versions.known(area.state(), link.pc >> 12);
                leads(
                    link.pc,
                    version.expect("分からないページへの連結"),
                    link.code,
                );
            } else {
                assert!(
                    whole
                        .iter()
                        .any(|block| (block.0, block.2) == (link.pc, link.code))
                );
            }
        }
    }
}

/// 連結とジャンプキャッシュで、機械語のまま進む。前方、後方、別のページへの、直接と間接の分岐がある。
#[test]
fn chained_blocks_do_not_return() {
    let mut machine = Machine::new(3, Limits::DEFAULT);
    // ページ 0 → 1 (前方) → 1 の中 → 2 (BR) → 0
    machine.code(0, &[NOP, b(1023)]);
    machine.code(1024, &[NOP, b(2), SVC, BR]);
    machine.code(2048, &[NOP, NOP, b(-2050)]);
    machine.put(REGS + 8, PC0 + 8192);
    // 始めは 1 つずつ見つけ、次の周に、直接の分岐をつなぐ
    machine.counted(PC0, 80);
    for budget in [8, 100, 1001, 1_000_000] {
        let (end, stats) = machine.counted(PC0, budget);
        assert_eq!((end.kind, end.left, stats.kwemu), (KIND_BUDGET, 0, 0));
        // 終わりの 1 ブロックだけは、1 命令ごとに引く版に入り直す
        assert!(stats.entered <= 2, "{budget}: {stats:?}");
        machine.assert_consistent();
    }
    // 直接の分岐は 3 か所。間接の分岐は、連結の表を使わない
    let linked = machine.engine.area.links().filter(|link| link.2);
    assert_eq!(linked.count(), 3);
    assert_eq!(machine.stats.get().linked, 3);
}

/// つないだ輪も、命令数がどこで尽きても、その命令で止まる。
#[test]
fn chained_loops_end_at_any_instruction() {
    let mut machine = Machine::new(2, Limits::DEFAULT);
    machine.code(0, &[NOP, NOP, b(1022)]);
    machine.code(1024, &[NOP, BR]);
    machine.put(REGS + 8, PC0);
    machine.counted(PC0, 100);
    let order = [0, 1, 2, 1024, 1025];
    for budget in 0..60 {
        let (actual, stats) = machine.counted(PC0, budget);
        let pc = PC0 + 4 * order[budget as usize % 5];
        assert_eq!(actual, end(KIND_BUDGET, pc, 0, budget));
        assert_eq!(stats.kwemu, 0);
        assert!(stats.entered <= 2);
    }
}

/// つないだ輪は、別のスレッドの割り込みで止まる。
#[test]
fn chained_loops_see_interrupts() {
    let far = [(0, vec![NOP, b(1023)]), (1024, vec![NOP, b(-1025)])];
    let near = [(0, vec![NOP, b(9)]), (10, vec![NOP, b(-11)])];
    let indirect = [(0, vec![NOP, b(9)]), (10, vec![NOP, BR])];
    for blocks in [far, near, indirect] {
        let mut machine = Machine::new(2, Limits::DEFAULT);
        for (index, words) in blocks {
            machine.code(index, &words);
        }
        machine.put(REGS + 8, PC0);
        machine.counted(PC0, 100);
        let word = {
            let mut memory = machine.memory.borrow_mut();
            memory[INTERRUPT as usize..].as_mut_ptr() as usize
        };
        let raise = move |value| {
            // SAFETY: 揃った 4 バイトで、メモリは動く間、動かない
            unsafe { AtomicU32::from_ptr(word as *mut u32) }.store(value, Ordering::SeqCst);
        };
        let (end, stats) = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(20));
                raise(1);
            });
            ends(|| machine.counted(PC0, 1 << 50))
        });
        assert_eq!((end.kind, stats.kwemu), (6, 0));
        assert!(stats.entered <= 2, "{stats:?}");
        raise(0);
        assert_eq!(machine.run(end.pc, 100).left, 0);
    }
}

/// TLB の組の 2 つ目にばかり当たる輪は、少し後で 1 つ目に当たるようになる。x86_64 では、入れた順のままにする。
#[test]
fn hot_pages_move_to_the_first_way() {
    let mut machine = Machine::new(3, Limits::DEFAULT);
    machine.map(1, 1, LEAF);
    machine.code(0, &[LOAD, b(-1)]);
    machine.code(1024, &[7]);
    machine.put(REGS + 8 * 8, PC0 + 4096);
    machine.run(PC0, 100);
    let page = (PC0 >> 12) + 1;
    let set = &mut machine.engine.area.state().tlb[state::tlb_set(page)];
    assert_eq!(set[0].read_tag, page);
    set.swap(0, 1);
    let (end, stats) = machine.counted(PC0, 10_000);
    assert_eq!(
        (end.kind, end.retired, stats.kwemu),
        (KIND_BUDGET, 10_000, 0)
    );
    let way = usize::from(cfg!(not(target_arch = "aarch64")));
    let set = machine.engine.area.state().tlb[state::tlb_set(page)];
    assert_eq!(set[way].read_tag, page);
    assert!(stats.entered <= 4, "{stats:?}");
}

/// 元に戻った内容は、1 ページにつき 1 度戻るだけで、変換し直さずに使える。
#[test]
fn contents_come_back_without_translation() {
    const BLOCKS: u64 = 8;
    let mut machine = Machine::new(3, Limits::DEFAULT);
    for page in 1..3_u32 {
        for block in 0..BLOCKS as usize {
            machine.code(1024 * page as usize + 16 * block, &[NOP, b(15)]);
        }
        let last = 1024 * page as usize + 16 * BLOCKS as usize;
        machine.code(last, &[movz(page), SVC]);
    }
    let mut used = 0;
    for round in 0..5 {
        for page in 1..3 {
            machine.map(0, page, LEAF);
            machine.engine.flush(Flush::AddressSpace(TABLES));
            let (end, stats) = machine.counted(PC0, 100);
            assert_eq!((end.kind, machine.x0()), (KIND_SYSCALL, page));
            // 3 周目には、全てつながっている
            assert!(round < 2 || stats.entered == 1, "{round}: {stats:?}");
            machine.assert_consistent();
        }
        assert!(round == 0 || machine.engine.area.next() == used);
        used = machine.engine.area.next();
    }
}

/// カーネルがフラッシュせずに書いても、進み続ける。前の命令が外れた番地ではなく、今の内容で判断しても終わる。
#[test]
fn unannounced_changes_still_progress() {
    let mut machine = Machine::new(3, Limits::DEFAULT);
    machine.map(1, 1, LEAF);
    machine.code(0, &[LOAD, SVC]);
    machine.put(REGS + 8 * 8, PC0 + 4096);
    machine.run(PC0, 9);
    // ldr x6, [x9]。TLB にないため、前の機械語は外れる
    machine.code(0, &[0xf940_0126]);
    machine.put(REGS + 8 * 8, PC0 + 8192);
    machine.put(REGS + 8 * 9, PC0 + 4096);
    let expected = end(KIND_SYSCALL, PC0 + 8, 7, 2);
    assert_eq!(machine.run(PC0, 9), expected);
    machine.engine.flush(Flush::All);
    assert_eq!(machine.run(PC0, 9), expected);
}

/// 貼り替え、書き換え、一杯になった後の作り直しを乱数で混ぜ、単純なモデルと比べる。1 歩ごとに、表の食い違いも調べる。
#[test]
fn random_changes_match_a_model() {
    const PLACES: u64 = 6;
    const CONTENTS: u64 = 8;
    let limits = Limits {
        blocks: 60,
        versions: 14,
        sites: 200,
        sets: 8,
        counters: 8,
    };
    for limits in [limits, Limits::DEFAULT] {
        let mut machine = Machine::new(CONTENTS, limits);
        let mut seed = 0x55_u64;
        let mut random = move |limit: u64| {
            seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            (seed >> 33) % limit
        };
        let fill = |machine: &Machine, page: u64, value: u64| {
            let start = 1024 * page as usize;
            // 値を返す、次のページへ進む、X1 へ進む、同じページの中を通って次のページへ進む
            machine.code(start, &[movz(value as u32), SVC]);
            machine.code(start + 8, &[NOP, b(1024 - 9)]);
            machine.code(start + 16, &[NOP, NOP, BR]);
            machine.code(start + 24, &[b(4), 0, 0, 0, NOP, b(-21)]);
        };
        let mut values: Vec<_> = (0..CONTENTS).collect();
        let mut pages: Vec<_> = (0..PLACES).map(Some).collect();
        for page in 0..CONTENTS {
            fill(&machine, page, page);
            machine.map(page, page, if page < PLACES { LEAF } else { 0 });
        }
        machine.engine.flush(Flush::All);
        let (mut resets, mut last) = (0, 0);
        for step in 0..4000 {
            let at = random(PLACES);
            let flush = match random(3) {
                0 => Flush::All,
                1 => Flush::AddressSpace(TABLES),
                _ => Flush::Range {
                    start: PC0 + 4096 * at,
                    end: PC0 + 4096 * at + 1,
                },
            };
            match random(8) {
                0 => {
                    let page = random(CONTENTS);
                    pages[at as usize] = Some(page);
                    machine.map(at, page, LEAF);
                    machine.engine.flush(flush);
                }
                1 => {
                    // 実行の権限を外すか、項目を消す
                    pages[at as usize] = None;
                    let flags = [0, LEAF ^ PTE_EXECUTE][random(2) as usize];
                    machine.map(at, random(CONTENTS), flags);
                    machine.engine.flush(flush);
                }
                2 => {
                    let (page, value) = (random(CONTENTS), random(20));
                    values[page as usize] = value;
                    fill(&machine, page, value);
                    machine.engine.flush(flush);
                }
                _ => {}
            }
            let (at, target) = (random(PLACES), random(PLACES + 1));
            machine.put(REGS + 8, PC0 + 4096 * target);
            let entry = random(4);
            let pc = PC0 + 4096 * at + 32 * entry;
            // 進む順。途中のページがなければ、そこでフォールトする
            let route = match entry {
                0 => vec![at],
                1 | 3 => vec![at, at + 1],
                _ => vec![at, target],
            };
            let page_of = |at: u64| pages.get(at as usize).copied().flatten();
            let end = machine.run(pc, 100);
            match route.iter().find(|at| page_of(**at).is_none()) {
                None => {
                    let value = values[page_of(*route.last().unwrap()).unwrap() as usize];
                    assert_eq!((end.kind, machine.x0()), (KIND_SYSCALL, value), "{step}");
                }
                Some(missing) => {
                    assert_eq!(end.kind, KIND_FAULT, "{step}");
                    assert_eq!(end.pc >> 12, (PC0 >> 12) + missing);
                }
            }
            machine.assert_consistent();
            let next = machine.engine.area.next();
            resets += u32::from(next < last);
            last = next;
        }
        let stats = machine.stats.get();
        assert_eq!((stats.kwemu, stats.refused), (0, 0));
        assert!(stats.linked > 300, "{stats:?}");
        assert_eq!(resets > 10, limits.versions < 100, "{resets}");
    }
}

/// 別のメモリに移ると、同じ番地の、別のコードを動かす。
#[test]
fn another_memory_is_not_mixed_up() {
    let mut machines = [1, 2].map(|value| {
        let machine = Machine::new(2, Limits::DEFAULT);
        machine.code(0, &[NOP, b(1023)]);
        machine.code(1024, &[movz(value), SVC]);
        machine
    });
    for round in 0..4 {
        for value in [1, 2] {
            let machine = &mut machines[value - 1];
            for _ in 0..3 {
                machine.run(PC0, 100);
                assert_eq!(machine.x0(), value as u64, "{round}");
            }
            machine.assert_consistent();
            let [first, second] = &mut machines;
            std::mem::swap(&mut first.engine, &mut second.engine);
        }
    }
}

/// フラッシュせずに書かれた命令を、書かれる前の内容の版に入れない。入れると、元に戻した後に動く。
#[test]
fn unannounced_code_is_not_kept() {
    let mut machine = Machine::new(1, Limits::DEFAULT);
    machine.code(0, &[NOP, SVC, movz(1), SVC]);
    machine.engine.flush(Flush::All);
    machine.run(PC0, 100);
    machine.code(2, &[movz(2)]);
    machine.run(PC0 + 8, 100);
    machine.code(2, &[movz(1)]);
    machine.engine.flush(Flush::All);
    machine.run(PC0 + 8, 100);
    assert_eq!(machine.x0(), 1);
}

/// 拒否したブロックは、間接分岐でも見つからない。記録の番地には、次に置いた別のブロックがある。
#[test]
fn refused_blocks_are_not_reached_by_branches() {
    let mut machine = Machine::new(1, Limits::DEFAULT);
    machine.engine.sabotage = Some(|translation| {
        if translation.insns == 3 {
            translation.code.push(0);
        }
    });
    machine.code(0, &[NOP, BR]);
    machine.code(16, &[NOP, NOP, SVC]); // 拒否する
    machine.code(32, &[movz(9), SVC]); // 直後に置かれる
    machine.put(REGS + 8, PC0 + 64);
    for pc in [PC0 + 64, PC0 + 128, PC0 + 64] {
        machine.run(pc, 9);
    }
    machine.put(REGS, 0);
    for _ in 0..3 {
        let (actual, stats) = machine.counted(PC0, 9);
        assert_eq!(actual, end(KIND_SYSCALL, PC0 + 76, 4, 5));
        assert_eq!((stats.translated, stats.kwemu), (2, 3));
        assert_eq!(machine.x0(), 0);
    }
}

/// 拒否したブロックの所が、フラッシュせずにストアに変わっても、そのストアが書き換えるコードを見落とさない。
#[test]
fn stores_put_over_refused_blocks_are_followed() {
    let mut machine = Machine::new(2, Limits::DEFAULT);
    machine.map(1, 1, LEAF | PTE_WRITE | PTE_DIRTY);
    machine.engine.sabotage = Some(|translation| {
        if translation.insns == 3 {
            translation.code.push(0);
        }
    });
    let target = PC0 + 4096;
    machine.code(0, &[NOP, NOP, SVC]); // 拒否する
    machine.code(1024, &[movz(1), SVC]);
    machine.put(REGS + 8 * 6, u64::from(SVC) << 32 | u64::from(movz(5)));
    machine.put(REGS + 8 * 8, target);
    assert_eq!(machine.counted(PC0, 9).1.refused, 1);
    assert_eq!(machine.counted(target, 9).1.translated, 2);
    assert_eq!(machine.x0(), 1);
    machine.code(0, &[STORE]);
    let (actual, stats) = machine.counted(PC0, 9);
    assert_eq!(actual, end(KIND_SYSCALL, PC0 + 12, 6, 3));
    assert_eq!(stats.refused, 0);
    machine.run(target, 9);
    assert_eq!(machine.x0(), 5);
}
