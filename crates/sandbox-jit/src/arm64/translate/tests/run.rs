//! 変換した整数の命令を、本物の CPU で動かす。kwemu との比較は `sandbox-worker` の `jit/differential.rs` にある。

use super::*;
use crate::block::ExitReason;
use crate::code::CodeArea;

/// 命令の、レジスタの番号を `rename` で変える。
fn renamed(insn: &Insn, rename: &dyn Fn(Reg) -> Reg) -> Insn {
    let Insn::Data(mut data) = *insn else {
        panic!("{insn:?}");
    };
    let Registers {
        mut rd,
        mut sources,
        ..
    } = registers_of(&mut data);
    for reg in rd.iter_mut().chain(sources.iter_mut().flatten()) {
        **reg = rename(**reg);
    }
    Insn::Data(data)
}

/// 同じ命令は、レジスタがホストのレジスタにあっても、状態にあっても、同じ結果になる。
#[test]
fn the_place_of_a_register_does_not_matter() {
    let mut area = CodeArea::new().unwrap();
    let quiet = 0_u32;
    area.state().interrupt_word = &raw const quiet as u64;
    let mut run = |insn: Insn, registers: [u64; 32], flags: u64| {
        let block = translate(PC, &[insn, Insn::Syscall], false);
        let placed = area.place(PC, &block, false).unwrap();
        area.state().registers = registers;
        area.state().flags = flags;
        // SAFETY: 検証器を通った
        assert_eq!(unsafe { area.run(placed.code, 9) }, 7);
        let state = area.state();
        let end = (state.exit_reason, state.exit_pc);
        assert_eq!(end, (ExitReason::Syscall as u64, PC + 8));
        (state.registers, state.flags)
    };
    let mut rng = Rng(0x6202);
    let spilled = [16, 17, 18, 24, 25, 26, 27, 28, 29];
    let mut done = 0;
    while done < 20_000 {
        let insn = random_insn(&mut rng, false);
        let Insn::Data(_) = insn else {
            continue;
        };
        // X0〜X8 と、状態にある 9 つを入れ替える
        let homed = renamed(&insn, &|reg| match reg {
            Reg::X(n) => Reg::X(n % 9),
            reg => reg,
        });
        let away = renamed(&homed, &|reg| match reg {
            Reg::X(n) => Reg::X(spilled[usize::from(n)]),
            reg => reg,
        });
        let registers = std::array::from_fn(|_| match rng.below(4) {
            0 => rng.pick(&[0, 1, u64::MAX, 1 << 63, 1 << 31, 0xffff_ffff]),
            _ => rng.next() >> rng.below(64),
        });
        let mut moved = registers;
        for (from, to) in spilled.into_iter().enumerate() {
            moved.swap(from, usize::from(to));
        }
        let flags = (rng.next() & 15) << 28;
        let (near, near_flags) = run(homed, registers, flags);
        let (mut far, far_flags) = run(away, moved, flags);
        for (from, to) in spilled.into_iter().enumerate() {
            far.swap(from, usize::from(to));
        }
        assert_eq!((near, near_flags), (far, far_flags), "{homed:?}");
        done += 1;
    }
}
