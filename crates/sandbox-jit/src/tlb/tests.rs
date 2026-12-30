use std::alloc::{Layout, alloc_zeroed};
use std::ptr::NonNull;

use super::*;
use crate::contract::*;

const CPU: u64 = 4096;
const TABLES: u64 = CPU + CPU_SIZE;
/// 使えるページ
const PAGES: u64 = TABLES + 5 * 4096;
const SIZE: u64 = PAGES + 8 * 4096;
const LOW: u64 = 0x40_0000;
/// TLB の同じ組に入る、次の番地
const NEXT: u64 = (TLB_SETS as u64) << PAGE_BITS;
const RW: u64 = PTE_VALID | PTE_READ | PTE_WRITE | PTE_USER | PTE_ACCESSED | PTE_DIRTY;

/// 実行ループのテストも使う
impl Tlb {
    pub fn is_executed(&self, linear: u64) -> bool {
        self.executed.contains(linear >> PAGE_BITS)
    }
}

struct Lab {
    memory: Vec<u8>,
    state: &'static mut State,
    tlb: Tlb,
}

impl Lab {
    fn new() -> Self {
        // SAFETY: 大きさは 0 でない。0 で埋めた領域を、他から触らず、解放もしない
        let state = unsafe {
            State::init(NonNull::new(alloc_zeroed(Layout::new::<State>()).cast()).unwrap())
        };
        let mut lab = Self {
            memory: vec![0; SIZE as usize],
            state,
            tlb: Tlb::default(),
        };
        lab.put(CPU + PGD, TABLES);
        let link = |table: u64| (TABLES + 4096 * table) >> 12 << 10 | PTE_VALID;
        lab.put(TABLES, link(1));
        lab.put(TABLES + 4096, link(2));
        // LOW から 2 MiB と、4 MiB ずつ先は、同じ表を使う
        for index in [2, 4, 6] {
            lab.put(TABLES + 2 * 4096 + 8 * index, link(3));
        }
        for page in 0..8 {
            lab.map(page, page, RW);
        }
        let guest = lab.guest();
        lab.tlb.enter(lab.state, &guest);
        lab
    }

    fn put(&mut self, address: u64, value: u64) {
        let at = address as usize;
        self.memory[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    /// `LOW` から `at` 番目に、`page` 番目のページを置く。
    fn map(&mut self, at: u64, page: u64, flags: u64) {
        let entry = (PAGES + 4096 * page) >> 12 << 10 | flags;
        self.put(TABLES + 3 * 4096 + 8 * at, entry);
    }

    fn guest(&mut self) -> Guest {
        // SAFETY: 大きさは変えない。使う間は、この Guest だけを通して触る
        unsafe { Guest::new(self.memory.as_mut_ptr(), SIZE, CPU, 0) }
    }

    fn fill(&mut self, address: u64, bytes: u64, write: bool) -> bool {
        let guest = self.guest();
        let target = Target {
            address,
            bytes,
            write,
        };
        self.tlb.fill(self.state, &guest, target)
    }

    /// 機械語と同じ手順で引く。届くホストの番地を、`PAGES` からの位置で返す
    fn find(&self, address: u64, bytes: u64, write: bool) -> Option<u64> {
        let tag = address.wrapping_add(bytes - 1) >> PAGE_BITS;
        let set = &self.state.tlb[state::tlb_set(address >> PAGE_BITS)];
        let pages = self.memory.as_ptr() as u64 + PAGES;
        set.iter()
            .map(|entry| match write {
                false => (entry.read_tag, entry.read_page),
                true => (entry.write_tag, entry.write_page),
            })
            .find(|(found, _)| *found == tag)
            .map(|(_, page)| page - pages + address % PAGE)
    }

    fn found(&self, address: u64) -> [bool; 2] {
        [false, true].map(|write| self.find(address, 1, write).is_some())
    }
}

/// 許した向きだけを入れ、空きのページは 0 のままにする。
#[test]
fn only_permitted_directions_are_filled() {
    for (flags, read, write) in [
        (RW, true, true),
        (RW | PTE_EXECUTE, true, true),
        (RW ^ PTE_WRITE, true, false),
        (RW ^ PTE_DIRTY, true, false),
        (RW ^ PTE_ACCESSED, false, false),
        (RW ^ PTE_USER, false, false),
        (RW ^ PTE_VALID, false, false),
        (RW ^ PTE_READ, false, false),
    ] {
        for wanted in [false, true] {
            let mut lab = Lab::new();
            lab.map(1, 1, flags);
            let done = if wanted { write } else { read };
            assert_eq!(lab.fill(LOW + 4096, 8, wanted), done, "{flags:#x}");
            assert_eq!(lab.found(LOW + 4096), [read && done, write && done]);
            for entry in lab.state.tlb.iter().flatten() {
                assert_eq!(entry.read_tag == state::INVALID_TAG, entry.read_page == 0);
                assert_eq!(entry.write_tag == state::INVALID_TAG, entry.write_page == 0);
            }
        }
    }
}

#[test]
fn addresses_that_do_not_fit_are_left_to_kwemu() {
    let mut lab = Lab::new();
    for (address, bytes, filled) in [
        (LOW + 4096 - 8, 8, true),
        (LOW + 4096 - 7, 8, false),
        (LOW + 4096 - 32, 32, true),
        (LOW + 4096 - 31, 32, false),
        (LOW + 4032, 64, true),
        (1 << 56 | LOW, 8, false),
        (1 << 48 | LOW, 8, false),
        ((1 << 48) - 4, 8, false),
        (u64::MAX, 1, false),
        (u64::MAX - 3, 8, false),
        (0, 1, false),
    ] {
        assert_eq!(
            lab.fill(address, bytes, false),
            filled,
            "{address:#x} {bytes}"
        );
        assert_eq!(lab.find(address, bytes, false).is_some(), filled);
    }
    // 補充したページでも、またぐアクセスと、上位の違う番地は当たらない
    for (address, bytes) in [(LOW + 4090, 8), (1 << 56 | LOW, 8), (LOW - 1, 8)] {
        assert_eq!(lab.find(address, bytes, false), None);
    }
}

/// 物理アドレス 0 がページの境界になければ、どのページも使わない。
#[test]
fn pages_off_their_boundary_are_not_filled() {
    let mut lab = Lab::new();
    assert!(lab.fill(LOW, 8, false));
    // 表も 0x800 だけずらす
    let tables = TABLES as usize..PAGES as usize - 4096;
    lab.memory.copy_within(tables, TABLES as usize + 0x800);
    lab.put(CPU + PHYS_BASE, 0x800);
    assert!(lab.guest().page(LOW + 4096).is_some());
    assert!(!lab.fill(LOW + 4096, 8, false));
}

/// 同じ組には 2 つ入る。同じ番地を入れ直しても、他は追い出さず、古い物も残さない。
#[test]
fn sets_hold_two_pages() {
    let mut lab = Lab::new();
    assert!(lab.fill(LOW, 8, false));
    lab.map(0, 5, RW);
    assert!(lab.fill(LOW + NEXT, 8, false));
    assert_eq!(lab.find(LOW + 8, 8, false), Some(8));
    assert_eq!(lab.find(LOW + NEXT + 8, 8, false), Some(5 * 4096 + 8));
    // 2 つ目にある物と、1 つ目にある物の入れ直し
    assert!(lab.fill(LOW, 8, true));
    assert_eq!(lab.find(LOW, 8, true), Some(5 * 4096));
    lab.map(0, 6, RW ^ PTE_WRITE);
    assert!(lab.fill(LOW + NEXT, 8, false));
    assert_eq!(lab.find(LOW + NEXT, 8, false), Some(6 * 4096));
    assert_eq!(lab.find(LOW + NEXT, 8, true), None);
    assert_eq!(lab.find(LOW, 8, false), Some(5 * 4096));
    // 3 つ目は、先に入れた物を追い出す
    assert!(lab.fill(LOW + 2 * NEXT, 8, false));
    assert_eq!(lab.found(LOW), [false; 2]);
    assert_eq!(lab.found(LOW + NEXT), [true, false]);
    assert_eq!(lab.found(LOW + 2 * NEXT), [true, false]);
}

/// 当たる物をもう一度入れようとすると、2 つ目なら順だけを変え、次に戻るまでの数を入れ直す。
#[test]
fn hot_second_ways_come_first() {
    let mut lab = Lab::new();
    let set = state::tlb_set(LOW >> PAGE_BITS);
    assert!(lab.fill(LOW, 8, true));
    assert!(lab.fill(LOW + NEXT, 8, true));
    let [first, second] = lab.state.tlb[set];
    for (address, write, expected) in [
        (LOW, false, [second, first]),
        (LOW, true, [second, first]),
        (LOW + NEXT, true, [first, second]),
    ] {
        lab.state.second_hits = u64::MAX;
        assert!(lab.fill(address, 8, write));
        assert_eq!(lab.state.tlb[set], expected);
        assert_eq!(lab.state.second_hits, SECOND_HITS);
    }
    // 触れる向きが違えば、順を変えるだけでは済まない
    lab.map(0, 0, RW ^ PTE_WRITE);
    lab.tlb.flush(lab.state, Flush::All);
    assert!(lab.fill(LOW, 8, false) && lab.fill(LOW + 1, 1, false));
    lab.state.tlb[set].swap(0, 1);
    assert!(!lab.fill(LOW, 8, true));
    assert_eq!(lab.found(LOW), [true, false]);
}

#[test]
fn flushes_drop_what_they_cover() {
    let page = |at: u64| LOW + 4096 * at;
    let range = |start, end| Flush::Range { start, end };
    let all = [false; 4];
    for (flush, left) in [
        (Flush::All, all),
        (Flush::AddressSpace(0), all),
        (range(page(1), page(2)), [true, false, true, true]),
        (range(page(1), page(3)), [true, false, false, true]),
        // 一部だけが入るページ
        (
            range(page(1) + 4095, page(2) + 1),
            [true, false, false, true],
        ),
        (range(page(0), u64::MAX), all),
        (range(0, 1 << 48), all),
        // 組の番号が一致するだけの範囲
        (range(page(1) + NEXT, page(2) + NEXT), [true; 4]),
        // 空か、逆の範囲は、全て捨てる
        (range(page(1), page(1)), all),
        (range(page(3), page(1)), all),
        (range(0, 0), all),
    ] {
        let mut lab = Lab::new();
        for at in 0..4 {
            assert!(lab.fill(page(at), 8, true));
        }
        lab.tlb.flush(lab.state, flush);
        let found = [0, 1, 2, 3].map(|at| lab.found(page(at)) == [true; 2]);
        assert_eq!(found, left, "{flush:?}");
        let none = [0, 1, 2, 3].map(|at| lab.found(page(at)) == [false; 2]);
        assert_eq!(none, left.map(|left| !left), "{flush:?}");
    }
}

/// 実行したページには、どの番地からも書けない。
#[test]
fn executed_pages_are_not_writable() {
    let mut lab = Lab::new();
    lab.map(1, 0, RW); // 0 の別名
    let other = LOW + 2 * 4096;
    for address in [LOW, LOW + 4096, other] {
        assert!(lab.fill(address, 8, true));
    }
    // 書いていないページなら、他の表を捨てない
    lab.tlb.execute(lab.state, PAGES + 7 * 4096);
    assert_eq!(lab.found(LOW), [true; 2]);
    lab.tlb.execute(lab.state, PAGES);
    for address in [LOW, LOW + 4096] {
        assert_eq!(lab.found(address), [true, false]);
        assert!(!lab.fill(address, 8, true));
        assert!(lab.fill(address, 8, false));
        assert_eq!(lab.found(address), [true, false]);
    }
    assert!(lab.fill(other, 8, true));
    // 今の項目で届く先が分からなければ、コードに届くと見なす
    lab.map(6, 0, 0);
    let guest = lab.guest();
    for (address, reaches) in [(LOW + 4096, true), (other, false), (LOW + 6 * 4096, true)] {
        let target = Target {
            address,
            bytes: 8,
            write: true,
        };
        assert_eq!(lab.tlb.reaches_code(&guest, target), reaches);
    }
    // 範囲のフラッシュでは、別名のコードが kwemu に残る
    lab.tlb.flush(
        lab.state,
        Flush::Range {
            start: LOW,
            end: LOW + 4096,
        },
    );
    assert!(!lab.fill(LOW, 8, true));
    lab.tlb.flush(lab.state, Flush::All);
    assert!(lab.fill(LOW, 8, true));
}

#[test]
fn unknown_execution_stops_all_writes() {
    let mut lab = Lab::new();
    assert!(lab.fill(LOW, 8, true));
    lab.tlb.lose(lab.state);
    assert_eq!(lab.found(LOW), [true, false]);
    assert!(!lab.fill(LOW + 4096, 8, true));
    assert!(lab.fill(LOW + 4096, 8, false));
    lab.tlb.flush(lab.state, Flush::All);
    assert!(lab.fill(LOW, 8, true));
}

/// 別のメモリに移ると、前のホストの番地は残らない。
#[test]
fn another_memory_starts_empty() {
    let mut lab = Lab::new();
    assert!(lab.fill(LOW, 8, true));
    let mut other = Lab::new();
    let guest = other.guest();
    lab.tlb.enter(lab.state, &guest);
    assert!(
        lab.state
            .tlb
            .iter()
            .flatten()
            .all(|entry| *entry == TlbEntry::EMPTY)
    );
    let target = Target {
        address: LOW,
        bytes: 8,
        write: true,
    };
    assert!(!lab.tlb.fill(lab.state, &guest, target));
}

/// 番地の計算は、機械語と別に書いている。値は手で計算した物。
#[test]
fn targets_are_computed_from_the_registers() {
    let lab = Lab::new();
    lab.state.registers[1] = 0x1000;
    lab.state.registers[2] = 0xffff_ffff_8000_0001;
    lab.state.registers[31] = 0x2000;
    let target = |word| {
        let insn = crate::decode::decode(word, crate::features::Features::LSE).unwrap();
        super::target(&lab.state.registers, 0x40_0000, &insn)
    };
    let at = |address, bytes, write| {
        Some(Target {
            address,
            bytes,
            write,
        })
    };
    for (word, expected) in [
        (0xf940_0420, at(0x1008, 8, false)),      // ldr x0, [x1, #8]
        (0xf81f_83e0, at(0x1ff8, 8, true)),       // stur x0, [sp, #-8]
        (0xa9bf_07e0, at(0x1ff0, 16, true)),      // stp x0, x1, [sp, #-16]!
        (0xacc1_07e0, at(0x2000, 32, false)),     // ldp q0, q1, [sp], #32
        (0x7862_4820, at(0x8000_1001, 2, false)), // ldrh w0, [x1, w2, uxtw]
        (0xf862_d820, at(0xffff_fffc_0000_1008, 8, false)), // ldr x0, [x1, w2, sxtw #3]
        (0x3ca2_7820, at(0xffff_fff8_0000_1010, 16, true)), // str q0, [x1, x2, lsl #4]
        (0x5800_0040, at(0x40_0008, 8, false)),   // ldr x0, .+8
        (0xd50b_7422, at(0xffff_ffff_8000_0000, 64, true)), // dc zva, x2
        (0xc85f_7c22, at(0x1000, 8, false)),      // ldxr x2, [x1]
        (0x887f_0fe2, at(0x2000, 8, false)),      // ldxp w2, w3, [sp]
        (0x0805_7c22, at(0x1000, 1, true)),       // stxrb w5, w2, [x1]
        (0xc825_0c22, at(0x1000, 16, true)),      // stxp w5, x2, x3, [x1]
        (0x7825_0022, at(0x1000, 2, true)),       // ldaddh w5, w2, [x1]
        (0x88a5_7c22, at(0x1000, 4, true)),       // cas w5, w2, [x1]
        (0x4826_7c22, at(0x1000, 16, true)),      // casp x6, x7, x2, x3, [x1]
        (0xd503_3f5f, None),                      // clrex
        (0xd503_201f, None),                      // nop
    ] {
        assert_eq!(target(word), expected, "{word:#x}");
    }
}

/// 項目が RAM の外を指すページは、どの向きにも入れない。検証器はこれを前提にし、自分では確かめない。
#[test]
fn pages_outside_the_memory_are_not_filled() {
    let end = SIZE >> 12;
    for (page, inside) in [
        (end - 1, true),
        (end, false),
        (end + 1, false),
        (1 << 20, false),
        ((1 << 44) - 1, false),
    ] {
        for write in [false, true] {
            let mut lab = Lab::new();
            lab.put(TABLES + 3 * 4096 + 8, page << 10 | RW);
            assert_eq!(lab.fill(LOW + 4096, 8, write), inside, "{page:#x}");
            assert_eq!(lab.found(LOW + 4096), [inside; 2], "{page:#x}");
        }
    }
}

/// 外した書き込み用の項目は、投機実行でも元のページに届かない。
#[test]
fn dropped_writes_leave_no_page() {
    let mut lab = Lab::new();
    assert!(lab.fill(LOW, 8, true));
    lab.tlb.execute(lab.state, PAGES);
    let mut entries = lab.state.tlb.iter().flatten();
    assert!(entries.all(|entry| entry.write_page == 0));
}

/// 組の 2 つ目に移った物も、フラッシュと実行で外れる。
#[test]
fn second_ways_are_dropped_too() {
    let range = Flush::Range {
        start: LOW,
        end: LOW + 4096,
    };
    for flush in [Some(range), None] {
        let mut lab = Lab::new();
        for address in [LOW, LOW + NEXT] {
            assert!(lab.fill(address, 8, true));
        }
        let executed = flush.is_none();
        match flush {
            Some(flush) => lab.tlb.flush(lab.state, flush),
            None => lab.tlb.execute(lab.state, PAGES),
        }
        assert_eq!(lab.found(LOW), [executed, false], "実行: {executed}");
    }
}
