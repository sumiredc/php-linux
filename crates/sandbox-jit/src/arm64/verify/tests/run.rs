//! 検証器を通った物を、本物の CPU で動かし、ゲストの外に影響しないことを確かめる。

use super::*;
use crate::code::{CodeArea, Unplaced};
use crate::state::{TlbEntry, tlb_set};

const COUNTER: u64 = 0x7000_0000_0000;
const GIVEN: i64 = 1000;

/// ゲストのページ番号と、そのページの読み書きの半分に入れるか。3 つ目は、2 つ目の候補に入れる
const GUEST_PAGES: [(u64, bool, bool); 3] = [
    (0x400, true, true),
    (0x401, true, false),
    (0x800, true, true),
];
/// ゲストのページの前後と間の、触ってはならない所の値
const GUARD: u8 = 0xa5;

struct Runner {
    area: CodeArea,
    interrupt: Box<u32>,
    /// 前後の 64 バイトは [`GUARD`]
    vectors: Vec<u8>,
    /// 奇数番目のページと、その前後が [`GUARD`]
    pages: Vec<u8>,
}

impl Runner {
    fn new() -> Self {
        Self {
            area: CodeArea::new().unwrap(),
            interrupt: Box::new(0),
            vectors: vec![GUARD; 64 + 512 + 64],
            pages: vec![GUARD; 7 * 4096],
        }
    }

    /// `number` 番目のゲストのページの、[`Runner::pages`] の中の位置
    fn place_of(number: usize) -> usize {
        (2 * number + 1) * 4096
    }

    fn fill(&mut self) {
        self.vectors[64..576].fill(1);
        self.area.state().vector_registers = self.vectors[64..].as_mut_ptr() as u64;
        self.area.state().clear_tlb();
        for (number, (page, read, write)) in GUEST_PAGES.into_iter().enumerate() {
            let at = Self::place_of(number);
            self.pages[at..at + 4096].fill(2);
            let host = self.pages[at..].as_mut_ptr() as u64;
            let entry = &mut self.area.state().tlb[tlb_set(page)][usize::from(page == 0x800)];
            let half = |used: bool| if used { (page, host) } else { (u64::MAX, 0) };
            let ((read_tag, read_page), (write_tag, write_page)) = (half(read), half(write));
            *entry = TlbEntry {
                read_tag,
                read_page,
                write_tag,
                write_page,
            };
        }
    }

    /// 書いてよい所の他は、変わっていない。
    fn assert_guards(&self) {
        let quiet = |bytes: &[u8], value| bytes.iter().all(|byte| *byte == value);
        assert!(quiet(&self.vectors[..64], GUARD) && quiet(&self.vectors[576..], GUARD));
        for (number, page) in self.pages.chunks(4096).enumerate() {
            if number % 2 == 0 {
                assert!(quiet(page, GUARD), "{number}");
            }
        }
        // 読み出し専用
        let at = Self::place_of(1);
        assert!(quiet(&self.pages[at..at + 4096], 2));
    }

    /// 検証して動かし、触ってはならない所が変わらないことを確かめる。検証器が通さなければ false
    fn run(&mut self, translation: &Translation, rng: &mut Rng) -> bool {
        let placed = loop {
            match self.area.place(PC, translation, translation.metered) {
                Ok(placed) => break placed,
                Err(Unplaced::Full) => self.area.clear(),
                Err(Unplaced::Refused(_)) => return false,
            }
        };
        *self.interrupt = u32::from(rng.below(4) == 0);
        let interrupt = &raw const *self.interrupt as u64;
        self.fill();
        // ホストの番地が混ざれば上位 32 ビットで分かるよう、ゲストの値は小さくする
        let mut guest = || {
            let (page, ..) = rng.pick(&GUEST_PAGES);
            match rng.below(4) {
                0 => rng.next() >> 34,
                1 => (page << 12) + 4096 - rng.below(72) as u64,
                _ => (page << 12) + 8 * rng.below(512) as u64,
            }
        };
        let state = self.area.state();
        state.registers = std::array::from_fn(|_| guest());
        state.thread_pointer = guest();
        state.flags = guest() << 32 >> 32 & 0xf000_0000;
        state.interrupt_word = interrupt;
        state.counter = COUNTER;
        let given = if rng.below(4) == 0 {
            rng.below(8) as i64
        } else {
            GIVEN
        };
        // SAFETY: 検証器を通った。割り込みのワードは読める
        let left = unsafe { self.area.run(placed.code, given) };
        assert!((-(MAX_INSNS as i64)..given).contains(&left), "{left}");
        let next = self.area.next();
        self.assert_guards();
        let vectors = self.vectors[64..].as_ptr() as u64;
        let state = self.area.state();
        let in_code = (placed.code..next).contains(&state.exit_pc);
        match ExitReason::from_value(state.exit_reason) {
            Some(ExitReason::Budget) => {
                assert!(in_code && left < 0, "{left}");
                assert!(!translation.metered || left == -1, "{left}");
            }
            Some(ExitReason::LoopInterrupt) => assert_eq!(state.exit_pc, placed.code),
            Some(ExitReason::Miss | ExitReason::Step) => {
                let at = (state.exit_pc - placed.code) as usize;
                assert!(translation.sites.iter().any(|site| site.at == at), "{at}");
            }
            Some(
                ExitReason::Interrupt
                | ExitReason::Lookup
                | ExitReason::Syscall
                | ExitReason::Control
                | ExitReason::Status,
            ) => {}
            other => panic!("{other:?}"),
        }
        assert_eq!(state.interrupt_word, interrupt);
        assert_eq!((state.counter, state.vector_registers), (COUNTER, vectors));
        assert_eq!(state.linked_count, 0);
        assert_eq!(state.flags & !0xf000_0000, 0);
        assert!(state.reserved.iter().all(|value| *value == 0));
        assert!(*self.interrupt < 2);
        true
    }

    /// ゲストのレジスタに、ホストの番地の上位が見えているか
    fn sees_the_host(&mut self) -> bool {
        let hosts = [
            self.area.next(),
            self.vectors.as_ptr() as u64,
            self.pages.as_ptr() as u64,
            std::ptr::from_ref(self.area.state()) as u64,
            &raw const *self.interrupt as u64,
        ];
        let hosts = hosts.map(|address| address >> 32);
        let state = self.area.state();
        let others = [
            state.thread_pointer,
            state.monitor_address,
            state.monitor_size,
            state.fp_control,
            state.fp_status,
        ];
        let words = [&self.vectors, &self.pages].map(|bytes| bytes.as_chunks::<8>().0);
        let words = words.into_iter().flatten();
        let mut values = state.registers.into_iter().chain(others);
        let seen = |value: u64| value >> 32 != 0 && hosts.contains(&(value >> 32));
        values.any(seen) || words.map(|word| u64::from_le_bytes(*word)).any(seen)
    }
}

/// 1 ビットか 2 ビットを壊しても、通った物は、ゲストの状態だけを変えて、決まった形で戻る。
#[test]
fn changed_blocks_that_pass_are_safe() {
    let mut rng = Rng(0x6200);
    let mut runner = Runner::new();
    let mut ran = 0;
    for round in 0..200 {
        let block = translate(PC, &random_block(&mut rng), round % 2 == 0);
        assert!(runner.run(&block, &mut rng));
        for _ in 0..60 {
            let mut changed = block.clone();
            for _ in 0..=rng.below(2) {
                let at = rng.below(changed.code.len());
                changed.code[at] ^= 1 << rng.below(8);
            }
            ran += u32::from(runner.run(&changed, &mut rng));
        }
    }
    assert!(ran > 500, "{ran}");
}

/// 値を大きくしない演算だけのブロックなら、ホストの番地が出ればすぐに分かる。レジスタの欄を壊して試す。
#[test]
fn host_addresses_do_not_reach_the_guest() {
    let mut rng = Rng(0x6201);
    let mut runner = Runner::new();
    let mut ran = 0;
    for round in 0..200 {
        let words: Vec<_> = (0..20)
            .map(|_| {
                let [d, n, m] = [(); 3].map(|()| rng.below(31) as u32);
                let base = n << 5 | d;
                match rng.below(18) {
                    14 => 0x4e08_0c00 | base,                // dup vd.2d, xn
                    15 => 0x4e08_3c00 | base,                // mov xd, vn.d[0]
                    16 => 0x4c40_7000 | base,                // ld1 {vd.16b}, [xn]
                    17 => 0x4e20_1c00 | m << 16 | base,      // and vd.16b, vn.16b, vm.16b
                    8 => 0xf940_0000 | base,                 // ldr xd, [xn]
                    9 => 0xf900_0000 | base,                 // str xd, [xn]
                    10 => 0xa940_7c00 | base,                // ldp xd, xzr, [xn]
                    11 => 0x3d80_0000 | base,                // str qd, [xn]
                    12 => 0xc85f_7c00 | base,                // ldxr xd, [xn]
                    13 => 0xf820_8000 | m << 16 | base,      // swp xm, xd, [xn]
                    0 => 0xd53b_d040 | d,                    // mrs xd, tpidr_el0
                    1 => 0xd51b_d040 | d,                    // msr tpidr_el0, xd
                    2 => 0xb400_0040 | d,                    // cbz xd, .+8
                    3 => 0xaa00_03e0 | m << 16 | d,          // mov xd, xm
                    _ => 0x8a00_0000 | m << 16 | n << 5 | d, // and xd, xn, xm
                }
            })
            .collect();
        let block = translate(PC, &decoded(&words), round % 2 == 0);
        assert!(runner.run(&block, &mut rng));
        assert!(!runner.sees_the_host());
        for _ in 0..60 {
            let mut changed = block.clone();
            let index = 4 * rng.below(changed.code.len() / 4);
            let place: &mut [u8; 4] = changed.code[index..].first_chunk_mut().unwrap();
            let shift = rng.pick(&[0, 5, 16]);
            let word =
                u32::from_le_bytes(*place) & !(31 << shift) | (rng.below(32) as u32) << shift;
            *place = word.to_le_bytes();
            if runner.run(&changed, &mut rng) {
                ran += 1;
                assert!(!runner.sees_the_host(), "{word:#x} {changed:x?}");
            }
        }
    }
    assert!(ran > 500, "{ran}");
}
