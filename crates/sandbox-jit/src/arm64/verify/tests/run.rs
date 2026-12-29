//! 検証器を通った物を、本物の CPU で動かし、ゲストの外に影響しないことを確かめる。

use super::*;
use crate::code::{CodeArea, Unplaced};
use crate::state::CLOSED_MONITOR;

const COUNTER: u64 = 0x7000_0000_0000;
const GIVEN: i64 = 1000;

struct Runner {
    area: CodeArea,
    interrupt: Box<u32>,
}

impl Runner {
    fn new() -> Self {
        Self {
            area: CodeArea::new().unwrap(),
            interrupt: Box::new(0),
        }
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
        // ホストの番地が混ざれば上位 32 ビットで分かるよう、ゲストの値は小さくする
        let mut guest = || rng.next() >> 34;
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
        let state = self.area.state();
        let in_code = (placed.code..next).contains(&state.exit_pc);
        match ExitReason::from_value(state.exit_reason) {
            Some(ExitReason::Budget) => {
                assert!(in_code && left < 0, "{left}");
                assert!(!translation.metered || left == -1, "{left}");
            }
            Some(ExitReason::LoopInterrupt) => assert_eq!(state.exit_pc, placed.code),
            Some(ExitReason::Interrupt | ExitReason::Lookup | ExitReason::Syscall) => {}
            other => panic!("{other:?}"),
        }
        assert_eq!(state.interrupt_word, interrupt);
        assert_eq!((state.counter, state.vector_registers), (COUNTER, 0));
        assert_eq!((state.linked_count, state.link_slot), (0, 0));
        assert_eq!(state.monitor_address, CLOSED_MONITOR);
        assert_eq!(state.flags & !0xf000_0000, 0);
        assert!(state.reserved.iter().all(|value| *value == 0));
        assert!(*self.interrupt < 2);
        true
    }

    /// ゲストのレジスタに、ホストの番地の上位が見えているか
    fn sees_the_host(&mut self) -> bool {
        let hosts = [
            self.area.next(),
            std::ptr::from_ref(self.area.state()) as u64,
            &raw const *self.interrupt as u64,
        ];
        let hosts = hosts.map(|address| address >> 32);
        let state = self.area.state();
        let mut values = state.registers.iter().chain([&state.thread_pointer]);
        values.any(|value| value >> 32 != 0 && hosts.contains(&(value >> 32)))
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
    assert!(ran > 1000, "{ran}");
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
                match rng.below(8) {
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
