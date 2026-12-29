use super::*;
use crate::block::{Site, Stub, StubRef};
use crate::x86::asm::Assembler;
use crate::x86::registers::{ARGUMENT, BUDGET as BUDGET_REGISTER};
use crate::x86::{AluOp, Cond, Inst, Width};

/// 全て課金した後、`insn` 番目の命令から `stub` で戻るブロック
fn leaving(insns: usize, metered: bool, insn: usize, stub: Stub) -> Translation {
    let mut asm = Assembler::default();
    let mut sites = Vec::new();
    let mut budget = Vec::new();
    let charges = if metered { insn + 1 } else { 1 };
    for number in 0..charges {
        if metered {
            let at = asm.position();
            sites.push(Site { at, insn: number });
        }
        budget.push((asm.position(), 0));
        asm.emit(Inst::AluImmediate {
            width: Width::W64,
            op: AluOp::Sub,
            dst: BUDGET_REGISTER,
            imm: if metered { 1 } else { insns as i32 },
        });
        budget[number].1 = asm.jump_if(Cond::Sign);
    }
    let mut stubs = Vec::new();
    let mut leave = |asm: &mut Assembler, start, stub| {
        let address = asm.code_address(ARGUMENT);
        asm.patch(address, start);
        let at = asm.jump();
        stubs.push(StubRef { at, stub });
    };
    let site = asm.position();
    sites.push(Site { at: site, insn });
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
