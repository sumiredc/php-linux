use super::*;
use crate::block::{Site, Stub, StubRef};
use crate::host::asm::Assembler;
use crate::host::registers::{ARGUMENT, BUDGET as BUDGET_REGISTER};

/// `insns` を課金し、足りなければ飛ぶ。飛び先の決まっていない分岐の位置を返す
#[cfg(target_arch = "x86_64")]
fn charge(asm: &mut Assembler, insns: usize) -> usize {
    use crate::x86::{AluOp, Cond, Inst, Width};
    asm.emit(Inst::AluImmediate {
        width: Width::W64,
        op: AluOp::Sub,
        dst: BUDGET_REGISTER,
        imm: insns as i32,
    });
    asm.jump_if(Cond::Sign)
}

#[cfg(target_arch = "aarch64")]
fn charge(asm: &mut Assembler, insns: usize) -> usize {
    use crate::insn::{Insn, Operand};
    let insns = Operand::Immediate(insns as u64);
    asm.add_sub(true, BUDGET_REGISTER, BUDGET_REGISTER, insns);
    asm.open(Insn::TestBranch {
        nonzero: true,
        rt: BUDGET_REGISTER,
        bit: 63,
        offset: 0,
    })
}

/// 必ず飛ぶが、検証器には続きもあるように見える分岐
#[cfg(target_arch = "x86_64")]
fn always(asm: &mut Assembler) -> usize {
    use crate::x86::{AluOp, Cond, Inst, Width};
    asm.emit(Inst::Alu {
        width: Width::W32,
        op: AluOp::Xor,
        dst: ARGUMENT,
        src: ARGUMENT,
    });
    asm.jump_if(Cond::Equal)
}

#[cfg(target_arch = "aarch64")]
fn always(asm: &mut Assembler) -> usize {
    use crate::insn::{Insn, Reg};
    asm.open(Insn::CompareBranch {
        sf: true,
        nonzero: false,
        rt: Reg::Zr,
        offset: 0,
    })
}

/// 全て課金した後、`insn` 番目の命令から `stub` で戻るブロック
///
/// 検証器は、1 命令ごとに引く版に、全ての命令の課金を求める。そのため、動かない残りの課金も置く。
fn leaving(insns: usize, metered: bool, insn: usize, stub: Stub) -> Translation {
    let mut asm = Assembler::default();
    let mut sites = Vec::new();
    let mut budget = Vec::new();
    let mut out = None;
    let mut site = 0;
    for number in 0..if metered { insns } else { 1 } {
        let start = asm.position();
        if metered {
            sites.push(Site {
                at: start,
                insn: number,
            });
        }
        budget.push((start, charge(&mut asm, if metered { 1 } else { insns })));
        if !metered || number == insn {
            site = asm.position();
            sites.push(Site { at: site, insn });
            if metered && insn + 1 < insns {
                out = Some(always(&mut asm));
            }
            if out.is_none() {
                break;
            }
        }
    }
    let mut stubs = Vec::new();
    let mut leave = |asm: &mut Assembler, start, stub| {
        let address = asm.code_address(ARGUMENT);
        asm.patch(address, start);
        let at = asm.jump();
        stubs.push(StubRef { at, stub });
    };
    if let Some(out) = out {
        let (last, _) = budget[insns - 1];
        leave(&mut asm, last, stub);
        asm.patch(out, asm.position());
    }
    leave(&mut asm, site, stub);
    for (start, jump) in budget {
        asm.patch(jump, asm.position());
        leave(&mut asm, start, Stub::Budget);
    }
    Translation {
        code: asm.finish(),
        insns,
        metered,
        stubs,
        sites,
        links: Vec::new(),
    }
}

/// 途中で戻るブロックは、終えた命令だけを数え、その命令を kwemu が進める。1 つも進まずに戻る物ばかりでも、
/// 命令数の上限で止まる。
#[test]
fn blocks_that_leave_early_still_progress() {
    for (insn, stub) in [
        (0, Stub::Miss),
        (0, Stub::Step),
        (1, Stub::Miss),
        (2, Stub::Step),
    ] {
        let mut machine = Machine::new(1, Limits::DEFAULT);
        machine.engine.sabotage = Some(match (insn, stub) {
            (0, Stub::Miss) => |t| *t = leaving(t.insns, t.metered, 0, Stub::Miss),
            (0, _) => |t| *t = leaving(t.insns, t.metered, 0, Stub::Step),
            (1, _) => |t| *t = leaving(t.insns, t.metered, 1.min(t.insns - 1), Stub::Miss),
            _ => |t| *t = leaving(t.insns, t.metered, 2.min(t.insns - 1), Stub::Step),
        });
        machine.code(0, &[NOP, NOP, NOP, b(-3)]);
        for budget in 1..50 {
            let expected = end(KIND_BUDGET, PC0 + 4 * (budget % 4), 0, budget);
            let (actual, stats) = machine.counted(PC0, budget);
            assert_eq!(actual, expected, "{insn} {stub:?}");
            assert_eq!(stats.refused, 0);
            assert_eq!(stats.kwemu > 0, budget > insn);
        }
    }
}

/// 補充しても外れ続けるブロックは、同じ所を繰り返さず、1 命令ずつ進む。
#[test]
fn repeated_misses_still_progress() {
    let mut machine = Machine::new(1, Limits::DEFAULT);
    machine.engine.sabotage = Some(|t| *t = leaving(t.insns, t.metered, 0, Stub::Miss));
    machine.code(0, &[LOAD, LOAD, LOAD, b(-3)]);
    machine.put(REGS + 8 * 8, PC0);
    let (actual, stats) = ends(|| machine.counted(PC0, 50));
    assert_eq!(actual, end(KIND_BUDGET, PC0 + 4 * (50 % 4), 0, 50));
    assert_eq!((stats.translated, stats.kwemu, stats.refused), (0, 50, 0));
}
