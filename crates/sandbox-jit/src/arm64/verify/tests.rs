//! 拒否の例は、go-linux の `verify_test.go` のうち、浮動小数点に依らない物を全て移した (`LICENSE-go-linux`)。メモリの形は
//! [`memory`]、連結と付随情報は [`links`] にある。通した変種が安全なことは、[`machine`] で確かめる。

use super::super::asm::{encode, shifted};
use super::super::stubs::jump_to;
use super::super::translate::tests::{Rng, decoded, random_block, with_side_exit};
use super::super::translate::translate;
use super::*;
use crate::block::{LinkRef, Site, StubRef};
use crate::features::Features;
use crate::insn::{LogicOp, UnaryOp};

mod links;
mod machine;
mod memory;
#[cfg(target_arch = "aarch64")]
mod run;
mod vector;

const PC: u64 = 0x40_1000;
const NOP: u32 = 0xd503_201f;
const SVC: u32 = 0xd400_0001;
const BRANCH: u32 = 0x1400_0000;

const X0: Reg = Reg::X(0);
const X1: Reg = Reg::X(1);
const X3: Reg = Reg::X(3);

/// 語の番号で編集できるブロック
#[derive(Clone)]
struct Edit {
    words: Vec<u32>,
    translation: Translation,
}

impl Edit {
    fn new(translation: Translation) -> Self {
        let words = translation.code.as_chunks::<4>().0.iter();
        Self {
            words: words.map(|word| u32::from_le_bytes(*word)).collect(),
            translation,
        }
    }

    fn of(words: &[u32], metered: bool) -> Self {
        let edit = Self::new(translate(PC, &decoded(words), metered));
        assert_eq!(edit.check(), Ok(()));
        edit
    }

    fn check(&self) -> Result<(), Refusal> {
        self.check_as(self.translation.metered)
    }

    fn check_as(&self, metered: bool) -> Result<(), Refusal> {
        // 変換器は、最初の番号から入れておく
        verify(PC, &self.finish(), metered, 0..self.links())
    }

    fn links(&self) -> u32 {
        self.translation.links.len() as u32
    }

    fn finish(&self) -> Translation {
        Translation {
            code: self.words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            ..self.translation.clone()
        }
    }

    /// 変えた物は、`reason` で断られる。
    #[track_caller]
    fn refused(&self, name: &str, reason: Reason, change: impl FnOnce(&mut Self)) {
        let mut edit = self.clone();
        change(&mut edit);
        let result = edit.check().map_err(|refusal| refusal.reason);
        assert_eq!(result, Err(reason), "{name}: {:x?}", edit.words);
    }

    fn find(&self, from: usize, word: u32) -> usize {
        let found = self.words[from..].iter().position(|other| *other == word);
        from + found.expect("その語がある")
    }

    /// `stub` への分岐の位置
    fn stubs(&self, stub: Stub) -> Vec<usize> {
        let stubs = self.translation.stubs.iter();
        let stubs = stubs.filter(|reference| reference.stub == stub);
        stubs.map(|reference| reference.at / 4).collect()
    }

    fn stub(&self, stub: Stub) -> usize {
        self.stubs(stub)[0]
    }

    /// `insn` 番目の課金の位置
    fn meter(&self, insn: usize) -> usize {
        self.translation.sites[insn].at / 4
    }

    /// 課金の後に `insns` を挟んだ物。1 度に課金する、分岐のないブロックに使う
    fn with(&self, insns: &[Insn]) -> Self {
        let mut edit = self.clone();
        let words = insns.iter().map(encode);
        edit.words.splice(2..2, words);
        for stub in &mut edit.translation.stubs {
            stub.at += 4 * insns.len();
        }
        for link in &mut edit.translation.links {
            link.at += 4 * insns.len();
        }
        for site in &mut edit.translation.sites {
            site.at += 4 * insns.len();
        }
        let exit = edit.stub(Stub::Budget) - 1;
        edit.put(1, if_exhausted(1, exit));
        edit.put(exit, address(exit, 0));
        edit
    }

    fn put(&mut self, at: usize, insn: Insn) {
        self.words[at] = encode(&insn);
    }

    /// `at` に、`target` への B と、投機実行を止める物を書く。
    fn put_jump(&mut self, at: usize, target: usize) {
        self.put(at, jump(at, target));
        self.words[at + 1..at + 3].copy_from_slice(&SPECULATION_BARRIER);
    }
}

fn distance(at: usize, target: usize) -> i64 {
    4 * (target as i64 - at as i64)
}

fn jump(at: usize, target: usize) -> Insn {
    Insn::Branch {
        link: false,
        offset: distance(at, target),
    }
}

fn address(at: usize, target: usize) -> Insn {
    Insn::Address {
        rd: ARGUMENT,
        page: false,
        offset: distance(at, target),
    }
}

fn if_exhausted(at: usize, target: usize) -> Insn {
    Insn::TestBranch {
        nonzero: true,
        rt: BUDGET,
        bit: 63,
        offset: distance(at, target),
    }
}

fn if_zero(sf: bool, rt: Reg, at: usize, target: usize) -> Insn {
    Insn::CompareBranch {
        sf,
        nonzero: false,
        rt,
        offset: distance(at, target),
    }
}

fn add_sub(sub: bool, rd: Reg, rn: Reg, value: u64) -> Insn {
    Insn::Data(Data::AddSub {
        sf: true,
        sub,
        set_flags: false,
        rd,
        rn,
        operand: Operand::Immediate(value),
    })
}

fn copy(rd: Reg, rm: Reg) -> Insn {
    Insn::Data(Data::Logic {
        sf: true,
        op: LogicOp::Or,
        invert: false,
        set_flags: false,
        rd,
        rn: Reg::Zr,
        operand: Operand::Shifted {
            rm,
            shift: Shift::Left,
            amount: 0,
        },
    })
}

fn constant(rd: Reg, value: u64) -> Insn {
    Insn::Data(Data::Move { rd, value })
}

fn access(op: AccessOp, size: u8, rt: Reg, base: Reg, offset: i32) -> Insn {
    Insn::Access(Access {
        op,
        size,
        data: DataRegisters::General(rt),
        address: AddressMode::Offset {
            base,
            offset: offset.into(),
        },
        aligned: false,
    })
}

fn load(rt: Reg, offset: i32) -> Insn {
    access(AccessOp::Load, 3, rt, STATE, offset)
}

fn store(rt: Reg, offset: i32) -> Insn {
    access(AccessOp::Store, 3, rt, STATE, offset)
}

/// 手本の `TestVerifyRefuses`
#[test]
fn changes_of_the_model_are_refused() {
    // add x16, x17, x0; add x1, x1, x0; cbz x24, .+8; nop
    const ADD: u32 = 0x8b00_0021;
    let base = Edit::of(&[0x8b00_0230, ADD, 0xb400_0058, NOP], false);
    let add = base.find(2, ADD);
    let refused = |name, reason, insn: Insn| base.refused(name, reason, |e| e.put(add, insn));

    base.refused("課金しない", Reason::Charge, |e| {
        e.put(0, add_sub(true, BUDGET, BUDGET, 0));
    });
    base.refused("足りるときに戻る", Reason::BudgetTest, |e| {
        e.words[1] &= !(1 << 24);
    });
    refused(
        "状態のレジスタを計算に使う",
        Reason::ReservedRegister,
        { add_sub(false, X0, STATE, 1) },
    );
    for reg in [18, 28, 29].map(Reg::X).into_iter().chain([STATE]) {
        refused(
            "使わないレジスタに書く",
            Reason::ReservedRegister,
            { add_sub(false, reg, X0, 1) },
        );
        refused(
            "使わないレジスタを読む",
            Reason::ReservedRegister,
            copy(X0, reg),
        );
        refused("定数を書く", Reason::ReservedRegister, constant(reg, 0));
    }
    refused("SP に書く", Reason::ReservedRegister, {
        add_sub(false, Reg::Sp, X0, 0)
    });
    refused("SP を読む", Reason::ReservedRegister, {
        add_sub(false, X0, Reg::Sp, 0)
    });
    for offset in [
        state::EXIT_REASON,
        state::EXIT_PC,
        state::LINK_SLOT,
        state::LINKED_COUNT,
    ] {
        let insn = load(SCRATCH[3], offset);
        refused("状態の、許していない欄を読む", Reason::Access, insn);
    }
    base.refused(
        "課金の試験が、先頭へ飛ぶ",
        Reason::BudgetTest,
        |e| {
            e.put(1, if_exhausted(1, 0));
        },
    );
    base.refused(
        "課金の試験が、次の語へ飛ぶ",
        Reason::BudgetTest,
        |e| {
            e.put(1, if_exhausted(1, 2));
        },
    );
    refused("本体で課金する", Reason::Refund, {
        add_sub(true, BUDGET, BUDGET, 0xff_f000)
    });
    base.refused(
        "ブロックの命令の数と違う課金",
        Reason::Charge,
        |e| {
            e.put(0, add_sub(true, BUDGET, BUDGET, 1));
        },
    );
    refused("全て払い戻す", Reason::Refund, {
        add_sub(false, BUDGET, BUDGET, 4095)
    });
    refused("課金しない輪", Reason::UnchargedLoop, {
        if_zero(true, X0, add, 2)
    });
    let outside = base.words.len() + 10;
    refused("ブロックの外への分岐", Reason::Target, {
        if_zero(true, X0, add, outside)
    });
    base.refused("範囲の外の命令の site", Reason::Site, |e| {
        e.translation.sites = vec![Site { at: 0, insn: 4 }];
    });
    for (name, insn) in [
        ("別の番地を渡す budget の出口", address(0, 1)),
        ("番地のない budget の出口", constant(ARGUMENT, 0x1000)),
    ] {
        base.refused(name, Reason::BudgetExit, |e| {
            let at = e.stub(Stub::Budget);
            e.put(at - 1, insn);
        });
    }
    // br x0
    Edit::of(&[0xd61f_0000], false).refused(
        "ホストの値で次へ進む",
        Reason::ReservedRegister,
        |e| {
            let at = e.stub(Stub::Dispatch);
            e.put(at - 1, copy(ARGUMENT, STATE));
        },
    );
    base.refused("間接分岐", Reason::Barrier, |e| {
        e.put(
            2,
            Insn::BranchRegister {
                link: false,
                rn: X0,
            },
        );
    });
    base.refused("止めてある間接分岐", Reason::IndirectBranch, |e| {
        e.put(
            2,
            Insn::BranchRegister {
                link: false,
                rn: X0,
            },
        );
        e.words[3..5].copy_from_slice(&SPECULATION_BARRIER);
    });
}

/// ゲストの `add x16, x16, x17, lsl #4` は、手本の連結と同じ語になるが、ゲストの値の計算なので通る。
#[test]
fn a_guest_add_like_a_link_is_accepted() {
    Edit::of(&[0x8b11_1210, SVC], false);
}

/// 手本の `TestVerifyRefusesAnExitReasonOfTheGuest`
#[test]
fn exits_pass_what_the_run_loop_expects() {
    let base = Edit::of(&[NOP, SVC], false);
    let at = base.stub(Stub::Exit);
    for (name, insn) in [
        ("ゲストの値", copy(REASON, X0)),
        ("他の理由", constant(REASON, ExitReason::Miss as u64)),
        ("計算した値", add_sub(false, REASON, X0, 4)),
    ] {
        base.refused(name, Reason::StubArgument, |e| e.put(at - 1, insn));
    }
    base.refused("番地を pc として渡す", Reason::StubArgument, |e| {
        e.put(at - 2, address(at - 2, 0));
    });
    base.refused("値のない pc", Reason::StubArgument, |e| {
        e.put(at - 3, constant(X0, 0));
        e.put(at - 2, constant(X0, 0));
    });
    for stub in [Stub::Miss, Stub::Step, Stub::Unlinked] {
        base.refused(
            "番地のない共通コード",
            Reason::StubArgument,
            |e| {
                e.translation.stubs[0].stub = stub;
            },
        );
    }
    base.refused(
        "理由のない所から Budget へ",
        Reason::BudgetExit,
        |e| {
            e.translation.stubs[0].stub = Stub::Budget;
        },
    );
    base.refused(
        "確かめずに LoopInterrupt へ",
        Reason::StubArgument,
        |e| {
            e.translation.stubs[0].stub = Stub::LoopInterrupt;
            e.put(at - 1, address(at - 1, 0));
        },
    );
}

/// FPCR と FPSR に書いた後も、SVC と同じ形で戻る。値は、ゲストの物だけを欄に入れる。
#[test]
fn float_control_is_written_through_the_state() {
    // msr fpcr, x0; msr fpsr, x0
    for (word, at) in [
        (0xd51b_4400, state::FP_CONTROL),
        (0xd51b_4420, state::FP_STATUS),
    ] {
        for metered in [false, true] {
            let base = Edit::of(&[NOP, word], metered);
            let write = base.find(0, encode(&store(SCRATCH[0], at)));
            base.refused("番地を書く", Reason::HostValue, |e| {
                e.put(write - 1, load(SCRATCH[0], state::VECTOR_REGISTERS));
            });
            base.refused("ホストの欄に書く", Reason::Access, |e| {
                e.put(write, store(SCRATCH[0], state::FP_HOST));
            });
            base.refused("ホストの欄を読む", Reason::Access, |e| {
                e.put(write, load(SCRATCH[0], state::FP_HOST));
            });
        }
    }
}

/// 手本の `TestVerifyMeteredBlocks`
#[test]
fn metered_blocks_charge_each_instruction() {
    // nop; cbz x0, .+12; nop; add x1, x1, #1; svc #0
    let base = Edit::of(&[NOP, 0xb400_0060, NOP, 0x9100_0421, SVC], true);
    let charge = base.words[0];
    let count = base.words.iter().filter(|word| **word == charge).count();
    assert_eq!(count, 5);
    let budget = base.stubs(Stub::Budget);
    let last = budget[4];

    base.refused("課金の代わりの払い戻し", Reason::Site, |e| {
        e.put(e.meter(1), add_sub(false, BUDGET, BUDGET, 1));
    });
    base.refused("課金の列にない払い戻し", Reason::Refund, |e| {
        e.put(e.meter(3) + 2, add_sub(false, BUDGET, BUDGET, 1));
    });
    base.refused("始めに全てを課金する", Reason::Charge, |e| {
        e.put(0, add_sub(true, BUDGET, BUDGET, 5));
    });
    for (name, target) in [
        ("最後の出口が 2 つ目の課金を指す", base.meter(1)),
        ("出口が、課金でない所を指す", base.meter(3) + 2),
        ("出口が、課金の試験を指す", 1),
    ] {
        base.refused(name, Reason::BudgetExit, |e| {
            e.put(last - 1, address(last - 1, target));
        });
    }
    base.refused("課金を 1 つ省く", Reason::Site, |e| {
        let at = e.meter(2);
        e.words[at..at + 2].fill(0xd280_001f); // movz xzr, #0
    });
    base.refused(
        "別の所で作った番地で、出口に入る",
        Reason::Unreachable,
        |e| {
            let at = e.meter(3) + 2;
            e.put(at, address(at, 0));
            // 次の課金を潰さないよう、試験の飛び先を出口の途中にする
            e.put(1, if_exhausted(1, budget[0]));
        },
    );
    for (target, reason) in [(3, Reason::BudgetTest), (4, Reason::BudgetExit)] {
        base.refused("課金の試験が、後の課金へ飛ぶ", reason, |e| {
            let at = e.meter(2) + 1;
            e.put(at, if_exhausted(at, e.meter(target)));
        });
    }
    base.refused(
        "課金の試験を、2 つ目の課金に変える",
        Reason::BudgetTest,
        |e| {
            let at = e.meter(2);
            e.words[at + 1] = charge;
        },
    );
}

/// 手本の `TestVerifyRefundsAndBudgetExits`
#[test]
fn refunds_are_less_than_the_charge() {
    // cbz x0, .+8; nop; add x1, x1, #1; svc #0
    let base = Edit::of(&[0xb400_0040, NOP, 0x9100_0421, SVC], false);
    let refund = base.find(0, encode(&add_sub(false, BUDGET, BUDGET, 1)));
    let exit = base.stub(Stub::Budget) - 1;
    base.refused("課金と同じだけ戻す", Reason::Refund, |e| {
        e.put(refund, add_sub(false, BUDGET, BUDGET, 4));
    });
    base.refused("0 を戻す", Reason::Refund, |e| {
        e.put(refund, add_sub(false, BUDGET, BUDGET, 0));
    });
    // 合計で課金に届く。cbz の後の add を払い戻しに変える
    base.refused("2 度に分けて全て戻す", Reason::Refund, |e| {
        let add = e.find(0, 0x9100_0421);
        e.put(add, add_sub(false, BUDGET, BUDGET, 3));
    });
    base.refused(
        "払い戻してから、budget の出口へ",
        Reason::BudgetExit,
        |e| {
            e.put_jump(refund + 1, exit);
        },
    );
    base.refused(
        "本体から budget の出口へ",
        Reason::BudgetExit,
        |e| {
            e.put(3, if_zero(true, X0, 3, exit));
        },
    );
    // cbz x0, .+8; nop; add x1, x1, #1; add x1, x1, #1; svc #0
    let longer = Edit::of(&[0xb400_0040, NOP, 0x9100_0421, 0x9100_0421, SVC], false);
    longer.refused(
        "番地を作って、出口の分岐へ",
        Reason::BudgetExit,
        |e| {
            let at = e.find(0, 0x9100_0421);
            let exit = e.stub(Stub::Budget);
            e.put(at, address(at, 0));
            e.put(at + 1, if_zero(true, X0, at + 1, exit));
        },
    );
    base.refused(
        "終わりの出口を LoopInterrupt に変える",
        Reason::StubArgument,
        |e| {
            let at = e.stub(Stub::Exit);
            e.put(at - 1, address(at - 1, 0));
            let stubs = e.translation.stubs.iter_mut();
            stubs
                .filter(|reference| reference.stub == Stub::Exit)
                .for_each(|reference| reference.stub = Stub::LoopInterrupt);
        },
    );
    // 課金の試験の、分岐しない側が出口になる
    let mut through = Edit::new(jump_to(PC));
    through.words = vec![
        encode(&add_sub(true, BUDGET, BUDGET, 1)),
        encode(&if_exhausted(1, 6)),
        encode(&address(2, 0)),
        BRANCH,
        SPECULATION_BARRIER[0],
        SPECULATION_BARRIER[1],
        encode(&address(6, 0)),
        BRANCH,
        SPECULATION_BARRIER[0],
        SPECULATION_BARRIER[1],
    ];
    let stub = |at: usize, stub| StubRef { at: 4 * at, stub };
    through.translation.stubs = vec![stub(3, Stub::Budget), stub(7, Stub::Budget)];
    through.refused("試験の分岐しない側の出口", Reason::BudgetExit, |_| {});
}

/// 手本の `TestVerifyMeteredMeterListAndMode`
#[test]
fn metadata_is_not_trusted() {
    let metered = Edit::of(&[NOP, NOP, NOP, SVC], true);
    let whole = Edit::of(&[NOP, NOP, NOP, SVC], false);
    let shape = |at| {
        Err(Refusal {
            at,
            reason: Reason::Shape,
        })
    };
    assert_eq!(metered.check_as(false), shape(0));
    assert_eq!(whole.check_as(true), shape(0));

    metered.refused("始めの課金が site にない", Reason::Charge, |e| {
        e.translation.sites.remove(0);
        for site in &mut e.translation.sites {
            site.insn -= 1;
        }
        e.translation.insns -= 1;
    });
    metered.refused("命令の順でない", Reason::Site, |e| {
        e.translation.sites.swap(1, 2);
    });
    metered.refused("同じ場所", Reason::Site, |e| {
        e.translation.sites[2].at = e.translation.sites[1].at;
    });
    metered.refused("多すぎる", Reason::Site, |e| {
        e.translation.sites.push(Site { at: 40, insn: 4 });
    });
    metered.refused("命令の数が多い", Reason::StubArgument, |e| {
        e.translation.insns += 1
    });
    for at in [1, 2, 4 * metered.words.len(), usize::MAX, usize::MAX - 3] {
        metered.refused("範囲の外か、語の途中", Reason::Site, |e| {
            e.translation.sites[3].at = at;
        });
    }
    metered.refused("課金でない所", Reason::Charge, |e| {
        e.translation.sites[3].at += 8;
    });
    // 誰も指さない site は、害がない (x86_64 も通す)
    let mut unused = whole.clone();
    unused.translation.sites.push(Site { at: 8, insn: 0 });
    assert_eq!(unused.check(), Ok(()));
    for insns in [0, MAX_INSNS + 1] {
        whole.refused("命令の数", Reason::Shape, |e| {
            e.translation.insns = insns
        });
    }
    whole.refused("空", Reason::Shape, |e| {
        e.words.clear();
        e.translation.stubs.clear();
    });
    whole.refused("長すぎる", Reason::Shape, |e| {
        e.words.resize(MAX_CODE / 4 + 1, NOP);
    });
    let mut odd = whole.finish();
    odd.code.push(0);
    assert_eq!(verify(PC, &odd, false, 0..0), shape(0));

    whole.refused("連結", Reason::LinkRef, |e| {
        e.translation.links.push(LinkRef { at: 0, pc: PC });
    });

    let length = 4 * whole.words.len();
    for at in (0..length + 8).chain([usize::MAX - 3, usize::MAX]) {
        if at != whole.translation.stubs[0].at {
            whole.refused("分岐でない所の stub", Reason::StubRef, |e| {
                e.translation.stubs[0].at = at;
            });
        }
    }
    whole.refused("同じ所の 2 つの stub", Reason::StubRef, |e| {
        e.translation.stubs.push(e.translation.stubs[0]);
    });
    whole.refused("stub に数えていない B", Reason::UnchargedLoop, |e| {
        e.translation.stubs.remove(0);
    });
}

/// 手本の `TestVerifyExitsOnTheirTestsBranch`
#[test]
fn loops_check_the_interrupt() {
    // b .
    let base = Edit::of(&[BRANCH], false);
    // 0〜1 課金、2〜3 割り込みのワード、4 cbz → 0、5〜8 LoopInterrupt、9〜12 Budget
    assert_eq!(base.words.len(), 13);
    base.refused(
        "ゲストの値の試験で戻る",
        Reason::Interrupt,
        |e| {
            e.put(2, constant(REASON, 1));
            e.put(3, constant(REASON, 5));
        },
    );
    base.refused("番地の試験で戻る", Reason::HostValue, |e| {
        e.put(3, constant(X0, 0));
    });
    base.refused("64 ビットの試験", Reason::HostValue, |e| {
        e.put(4, if_zero(true, REASON, 4, 0));
    });
    base.refused("割り込みがあれば戻る", Reason::Interrupt, |e| {
        e.words[4] |= 1 << 24;
    });
    base.refused("試験せずに戻る", Reason::Interrupt, |e| {
        e.put_jump(4, 0);
        e.translation.stubs.remove(0);
        e.words.truncate(7);
        e.words.extend([encode(&address(7, 0)), BRANCH]);
        e.words.extend(SPECULATION_BARRIER);
        e.translation.stubs[0].at = 32;
        e.put(1, if_exhausted(1, 7));
    });
    base.refused("条件分岐で戻る", Reason::Interrupt, |e| {
        let offset = distance(4, 0);
        let condition = 0;
        e.put(4, Insn::BranchIf { condition, offset });
    });
    base.refused("別の番地を渡す", Reason::StubArgument, |e| {
        e.put(5, address(5, 1));
    });
    base.refused(
        "割り込みを確かめない側から出る",
        Reason::StubArgument,
        |e| {
            e.put(4, if_zero(false, REASON, 4, 5));
        },
    );
    base.refused(
        "他の番地の 4 バイトを読む",
        Reason::Access,
        |e| {
            e.put(3, access(AccessOp::Load, 2, REASON, REASON, 4));
        },
    );
    base.refused(
        "割り込みのワードの 8 バイトを読む",
        Reason::Access,
        |e| {
            e.put(3, access(AccessOp::Load, 3, REASON, REASON, 0));
        },
    );
    base.refused("割り込みのワードに書く", Reason::Access, |e| {
        e.put(3, access(AccessOp::Store, 2, Reg::Zr, REASON, 0));
    });
}

/// ホストの番地と残りは、ゲストに見える所へ出ない。
#[test]
fn host_values_stay_out_of_the_guest() {
    // nop; nop; svc
    let base = Edit::of(&[NOP, NOP, SVC], false);
    let first = SCRATCH[0];
    // 終わりの MOVZ 2 つの前に、語を挟む
    let with = |insns: &[Insn]| base.with(insns);
    let accepted = |name: &str, insns: &[Insn]| assert_eq!(with(insns).check(), Ok(()), "{name}");
    let refused = |name: &str, reason, insns: &[Insn]| with(insns).refused(name, reason, |_| {});
    let left = |rd, rn| {
        Insn::Data(Data::AddSub {
            sf: true,
            sub: true,
            set_flags: false,
            rd,
            rn,
            operand: Operand::Shifted {
                rm: BUDGET,
                shift: Shift::Left,
                amount: 0,
            },
        })
    };
    let pointer = load(first, state::INTERRUPT_WORD);
    let word = access(AccessOp::Load, 2, first, first, 0);
    let counter = load(first, state::COUNTER);
    let flags = |rt| Insn::WriteSystem {
        rt,
        register: SystemRegister::Flags,
    };
    let sp = state::register(Reg::Sp).unwrap();

    accepted(
        "状態のレジスタを読み書きする",
        &[load(first, sp), store(first, sp)],
    );
    accepted(
        "TPIDR",
        &[
            load(X0, state::THREAD_POINTER),
            store(X0, state::THREAD_POINTER),
        ],
    );
    accepted("CNTVCT", &[counter, left(X0, first)]);
    accepted("NZCV", &[flags(X0), flags(Reg::Zr)]);

    for (name, host) in [
        ("番地", &[pointer][..]),
        ("割り込みのワード", &[pointer, word]),
        ("数のまま", &[counter]),
        ("機械語の番地", &[address(2, 0), copy(first, ARGUMENT)]),
        ("不定", &[]),
    ] {
        for (place, insn) in [
            ("レジスタへ", copy(X0, first)),
            ("計算へ", add_sub(false, X0, first, 1)),
            ("状態へ", store(first, sp)),
            ("TPIDR へ", store(first, state::THREAD_POINTER)),
            ("フラグへ", flags(first)),
            (
                "一部だけ",
                Insn::Data(Data::MoveKeep {
                    sf: true,
                    rd: first,
                    value: 0,
                    shift: 0,
                }),
            ),
            (
                "CRC32 へ",
                Insn::Data(Data::Crc32 {
                    castagnoli: false,
                    size: 3,
                    rd: X0,
                    rn: X0,
                    rm: first,
                }),
            ),
            (
                "ビット列へ",
                Insn::Data(Data::Unary {
                    sf: true,
                    op: UnaryOp::ReverseBits,
                    rd: X0,
                    rn: first,
                }),
            ),
            (
                "条件へ",
                if_zero(true, first, 2 + host.len(), 3 + host.len()),
            ),
            (
                "ビットの条件へ",
                Insn::TestBranch {
                    nonzero: true,
                    rt: first,
                    bit: 5,
                    offset: 4,
                },
            ),
        ] {
            let insns = [host, &[insn]].concat();
            refused(&format!("{name}を{place}"), Reason::HostValue, &insns);
        }
    }
    refused(
        "番地を直接ゲストへ",
        Reason::HostValue,
        &[load(X0, state::INTERRUPT_WORD)],
    );
    refused(
        "数を直接ゲストへ",
        Reason::HostValue,
        &[load(X0, state::COUNTER)],
    );
    refused(
        "ゲストの値から残りを引く",
        Reason::HostValue,
        &[left(X0, X1)],
    );
    refused("残りを写す", Reason::ReservedRegister, &[copy(X0, BUDGET)]);
    refused(
        "残りの条件",
        Reason::ReservedRegister,
        &[if_zero(true, BUDGET, 2, 3)],
    );
    refused(
        "残りを足す",
        Reason::ReservedRegister,
        &[{
            Insn::Data(Data::AddSub {
                sf: true,
                sub: false,
                set_flags: false,
                rd: X0,
                rn: X1,
                operand: Operand::Shifted {
                    rm: BUDGET,
                    shift: Shift::Left,
                    amount: 0,
                },
            })
        }],
    );
    refused(
        "残りを書く",
        Reason::ReservedRegister,
        &[constant(BUDGET, 1)],
    );
    refused(
        "残りを保存する",
        Reason::ReservedRegister,
        &[store(BUDGET, sp)],
    );
    refused(
        "状態の番地を保存する",
        Reason::ReservedRegister,
        &[store(STATE, sp)],
    );

    // 合流では、両方の経路で成り立つことだけが残る
    refused(
        "片方の経路だけがゲストの値",
        Reason::HostValue,
        &[
            pointer,
            if_zero(true, X0, 3, 5),
            constant(first, 1),
            copy(X0, first),
        ],
    );
    accepted(
        "両方の経路がゲストの値",
        &[
            constant(first, 2),
            if_zero(true, X0, 3, 5),
            constant(first, 1),
            copy(X0, first),
        ],
    );
}

/// 整数の命令の、どの欄に使ってはならないレジスタを入れても通さない。検証器の表とは別に、欄を全て並べる。
#[test]
fn every_register_field_is_checked() {
    /// 欄の数 (書き込み先、読み込み元の順) と、書き込み先の前の値も読むか。形を足したら、下の表にも足す
    fn fields(data: &Data) -> (usize, bool) {
        let register = |operand: &Operand| usize::from(!matches!(operand, Operand::Immediate(_)));
        match data {
            Data::AddSub { operand, .. } | Data::Logic { operand, .. } => {
                (2 + register(operand), false)
            }
            Data::CompareIf { operand, .. } => (2 + register(operand), false),
            Data::Move { .. } => (1, false),
            Data::MoveKeep { .. } => (1, true),
            Data::Bitfield { op, .. } => (2, *op == BitfieldOp::Insert),
            Data::Unary { .. } => (2, false),
            Data::Extract { .. }
            | Data::AddSubCarry { .. }
            | Data::Select { .. }
            | Data::Divide { .. }
            | Data::ShiftBy { .. }
            | Data::MultiplyHigh { .. }
            | Data::Crc32 { .. } => (3, false),
            Data::Multiply { .. } | Data::MultiplyLong { .. } => (4, false),
        }
    }
    // rd、rn、rm、ra。CompareIf は rd を使わない
    const SF: bool = true;
    type Form = fn([Reg; 4]) -> Data;
    fn operands(rm: Reg) -> [Operand; 3] {
        let extend = crate::insn::Extend {
            signed: true,
            size: 2,
        };
        [
            Operand::Immediate(1),
            shifted(rm, Shift::LogicalRight, 3),
            Operand::Extended {
                rm,
                extend,
                amount: 1,
            },
        ]
    }
    let forms: &[Form] = &[
        |[rd, rn, rm, _]| add(rd, rn, operands(rm)[0]),
        |[rd, rn, rm, _]| add(rd, rn, operands(rm)[1]),
        |[rd, rn, rm, _]| add(rd, rn, operands(rm)[2]),
        |[rd, rn, rm, _]| and(rd, rn, operands(rm)[0]),
        |[rd, rn, rm, _]| and(rd, rn, operands(rm)[1]),
        |[_, rn, rm, _]| compare(rn, operands(rm)[0]),
        |[_, rn, rm, _]| compare(rn, shifted(rm, Shift::Left, 0)),
        |[rd, ..]| Data::Move { rd, value: 7 },
        |[rd, ..]| Data::MoveKeep {
            sf: SF,
            rd,
            value: 7,
            shift: 16,
        },
        |[rd, rn, ..]| bitfield(BitfieldOp::Signed, rd, rn),
        |[rd, rn, ..]| bitfield(BitfieldOp::Insert, rd, rn),
        |[rd, rn, ..]| bitfield(BitfieldOp::Unsigned, rd, rn),
        |[rd, rn, ..]| Data::Unary {
            sf: SF,
            op: UnaryOp::ReverseBits,
            rd,
            rn,
        },
        |[rd, rn, rm, _]| Data::Extract {
            sf: SF,
            rd,
            rn,
            rm,
            lsb: 9,
        },
        |[rd, rn, rm, _]| Data::AddSubCarry {
            sf: SF,
            sub: true,
            set_flags: true,
            rd,
            rn,
            rm,
        },
        |[rd, rn, rm, _]| Data::Select {
            sf: SF,
            condition: 3,
            invert: true,
            increment: true,
            rd,
            rn,
            rm,
        },
        |[rd, rn, rm, _]| Data::Divide {
            sf: SF,
            signed: true,
            rd,
            rn,
            rm,
        },
        |[rd, rn, rm, _]| Data::ShiftBy {
            sf: SF,
            shift: Shift::Left,
            rd,
            rn,
            rm,
        },
        |[rd, rn, rm, _]| Data::MultiplyHigh {
            signed: true,
            rd,
            rn,
            rm,
        },
        |[rd, rn, rm, ra]| Data::Multiply {
            sf: SF,
            sub: true,
            rd,
            rn,
            rm,
            ra,
        },
        |[rd, rn, rm, ra]| Data::MultiplyLong {
            signed: true,
            sub: true,
            rd,
            rn,
            rm,
            ra,
        },
    ];
    let base = Edit::of(&[NOP, NOP, SVC], false);
    let first = SCRATCH[0];
    let homes = [0, 1, 2, 3].map(Reg::X);
    for form in forms {
        let (count, keeps_rd) = fields(&form(homes));
        // 挟む所の 1 つ前で、作業用のレジスタに番地を入れておく
        let check = |registers| {
            let pointer = load(first, state::INTERRUPT_WORD);
            let edit = base.with(&[pointer, Insn::Data(form(registers))]);
            edit.check()
        };
        assert_eq!(check(homes), Ok(()), "{:?}", form(homes));
        let compares = matches!(form(homes), Data::CompareIf { .. });
        for field in usize::from(compares)..count {
            let mut wrong = [18, 25, 26, 28, 29].map(Reg::X).to_vec();
            if field > 0 || keeps_rd {
                wrong.push(first);
            }
            for reg in wrong {
                let mut registers = homes;
                registers[field] = reg;
                let data = form(registers);
                let refusal = check(registers).expect_err(&format!("{data:?}"));
                assert_eq!(refusal.at, 4 * 3, "{data:?} {refusal:?}");
                let reasons = [Reason::ReservedRegister, Reason::HostValue, Reason::Refund];
                assert!(reasons.contains(&refusal.reason), "{data:?} {refusal:?}");
            }
        }
    }

    fn add(rd: Reg, rn: Reg, operand: Operand) -> Data {
        Data::AddSub {
            sf: SF,
            sub: false,
            set_flags: false,
            rd,
            rn,
            operand,
        }
    }
    fn and(rd: Reg, rn: Reg, operand: Operand) -> Data {
        Data::Logic {
            sf: SF,
            op: LogicOp::And,
            invert: false,
            set_flags: false,
            rd,
            rn,
            operand,
        }
    }
    fn compare(rn: Reg, operand: Operand) -> Data {
        Data::CompareIf {
            sf: SF,
            sub: true,
            condition: 3,
            otherwise: 5,
            rn,
            operand,
        }
    }
    fn bitfield(op: BitfieldOp, rd: Reg, rn: Reg) -> Data {
        Data::Bitfield {
            sf: SF,
            op,
            rd,
            rn,
            rotate: 8,
            last: 7,
        }
    }
}

/// 1 命令ごとの版で、課金だけを続けて最後にだけ試すと、残りが -1 より減る。
#[test]
fn charges_in_a_row_are_refused() {
    for count in [2, 5, MAX_INSNS] {
        let mut edit = Edit::new(jump_to(PC));
        let charge = encode(&add_sub(true, BUDGET, BUDGET, 1));
        edit.words = vec![charge; count];
        let exit = count + 6;
        let end = [
            if_exhausted(count, exit),
            constant(ARGUMENT, 0x1000),
            constant(REASON, ExitReason::Syscall as u64),
        ];
        edit.words.extend(end.iter().map(encode));
        edit.words.push(BRANCH);
        edit.words.extend(SPECULATION_BARRIER);
        edit.words.push(encode(&address(exit, count - 1)));
        edit.words.push(BRANCH);
        edit.words.extend(SPECULATION_BARRIER);
        edit.translation.insns = count;
        edit.translation.metered = true;
        let sites = (0..count).map(|insn| Site { at: 4 * insn, insn });
        edit.translation.sites = sites.collect();
        let stub = |at: usize, stub| StubRef { at: 4 * at, stub };
        edit.translation.stubs = vec![stub(count + 3, Stub::Exit), stub(exit + 1, Stub::Budget)];
        let refusal = Refusal {
            at: 4,
            reason: Reason::BudgetTest,
        };
        assert_eq!(edit.check(), Err(refusal), "{count}");
    }
}

#[test]
fn only_the_listed_fields_are_accessed() {
    let base = Edit::of(&[NOP, 0x9100_0421, SVC], false);
    let at = base.find(0, 0x9100_0421);
    let refused = |name: &str, insn| base.refused(name, Reason::Access, |e| e.put(at, insn));
    for offset in -256..=255 {
        let slot = (offset + 256) / 8;
        let aligned = offset % 8 == 0;
        let homed = matches!(slot, 0..=15 | 19..=23 | 30);
        let others = [
            state::THREAD_POINTER,
            state::MONITOR_ADDRESS,
            state::MONITOR_SIZE,
            state::FP_CONTROL,
            state::FP_STATUS,
            state::SECOND_HITS,
        ];
        let guest = aligned && (slot < 32 && !homed || others.contains(&offset));
        let mut edit = base.clone();
        edit.put(at, store(X3, offset));
        assert_eq!(edit.check().is_ok(), guest, "{offset}");
        edit.put(at, load(SCRATCH[2], offset));
        let read_only = [
            state::COUNTER,
            state::INTERRUPT_WORD,
            state::VECTOR_REGISTERS,
        ]
        .contains(&offset);
        assert_eq!(edit.check().is_ok(), guest || read_only, "{offset}");
        for size in 0..3 {
            refused("一部だけ", access(AccessOp::Store, size, X3, STATE, offset));
            refused("一部だけ", access(AccessOp::Load, size, X3, STATE, offset));
        }
    }
    let sp = state::register(Reg::Sp).unwrap();
    for op in [AccessOp::Load, AccessOp::Store] {
        for size in 0..4 {
            base.refused(
                "ゲストの値を番地にする",
                Reason::GuestAccess,
                |e| {
                    e.put(at, access(op, size, X3, X1, 0));
                },
            );
        }
        let pair = DataRegisters::GeneralPair(X3, X1);
        let address = AddressMode::Offset {
            base: STATE,
            offset: (sp - 8).into(),
        };
        refused(
            "組",
            Insn::Access(Access {
                op,
                size: 3,
                data: pair,
                address,
                aligned: false,
            }),
        );
    }
    base.refused("SP を番地にする", Reason::ReservedRegister, |e| {
        e.put(at, access(AccessOp::Load, 2, X3, Reg::Sp, 0));
    });
}

/// 変換器が作らない語。ゲストの命令としては解読できる物も、ホストでは違う働きをする。
#[test]
fn other_words_are_refused() {
    let base = Edit::of(&[NOP, 0x9100_0421, SVC], false);
    let at = base.find(0, 0x9100_0421);
    for (word, reason) in [
        (0, Reason::Undecodable),
        (NOP, Reason::Undecodable),
        (SVC, Reason::Barrier),
        (0xd420_0000, Reason::Undecodable),      // brk #0
        (0xd503_3bbf, Reason::Undecodable),      // dmb ish
        (0xd503_207f, Reason::Undecodable),      // wfi
        (0xd503_233f, Reason::Undecodable),      // paciasp
        (0xd50b_7420, Reason::Undecodable),      // dc zva, x0
        (0xd50b_7520, Reason::Undecodable),      // ic ivau, x0
        (0xd53b_e040, Reason::Undecodable),      // mrs x0, cntvct_el0
        (0xd538_0000, Reason::Undecodable),      // mrs x0, midr_el1
        (0xd53b_d040, Reason::Undecodable),      // mrs x0, tpidr_el0
        (0xd51b_d040, Reason::Undecodable),      // msr tpidr_el0, x0
        (0xd53b_4400, Reason::Undecodable),      // mrs x0, fpcr
        (0xd51b_4400, Reason::Barrier),          // msr fpcr, x0
        (0x9000_0011, Reason::Undecodable),      // adrp x17, .
        (0x1000_0000, Reason::Undecodable),      // adr x0, .
        (0x1000_0011 | 1 << 29, Reason::Target), // adr x17, .+1
        (0xf820_0020, Reason::Undecodable),      // ldadd x0, x0, [x1]
        (0xc85f_7c20, Reason::Undecodable),      // ldxr x0, [x1]
        (0x9400_0001, Reason::Barrier),          // bl .+4
        (0xd65f_03c0, Reason::Barrier),          // ret
        (0x1e6e_1000, Reason::Undecodable),      // fmov d0, #1.0
        (0x4f00_e420, Reason::Undecodable),      // movi v0.16b, #1
        (0x4f00_1420, Reason::Undecodable),      // orr v0.4s, #1
        (0x4ee1_c820, Reason::Undecodable),      // frecpe など、kwemu に任せる物の符号
        (0x4ea1_d820, Reason::Undecodable),      // frecpe v0.4s, v1.4s
        (0x7e61_6820, Reason::Undecodable),      // fcvtxn s0, d1
        (0x1ee2_2820, Reason::Undecodable),      // fadd h0, h1, h2
        (0x6e82_8420, Reason::Undecodable),      // sqrdmlah v0.4s, v1.4s, v2.4s
        (0x3dc0_0320, Reason::Access),           // ldr q0, [x25]
        (0xf840_8721, Reason::Access),           // ldr x1, [x25], #8
        (0xc8df_ff21, Reason::Access),           // ldar x1, [x25]
        (SPECULATION_BARRIER[0], Reason::Undecodable),
        (SPECULATION_BARRIER[1], Reason::Undecodable),
    ] {
        base.refused(&format!("{word:#x}"), reason, |e| e.words[at] = word);
    }
    // CRC32 は、ホストにあれば通る。なければ、形の時点で断る
    let crc = [0x9ac3_4c20];
    assert!(read_words(&crc, &[None], Features::CRC32).is_ok());
    let refusal = read_words(&crc, &[None], Features::NONE).unwrap_err();
    assert_eq!(refusal.reason, Reason::Undecodable);
    let mut edit = base.clone();
    edit.words[at] = 0x9ac3_4c20; // crc32x w0, w1, x3
    assert_eq!(edit.check().is_ok(), extensions().contains(Features::CRC32));
    // FPCR と FPSR に書く命令も、止めてあっても通さない
    for word in [0xd51b_4400, 0xd51b_4420] {
        base.refused(&format!("{word:#x}"), Reason::Undecodable, |e| {
            e.words[2] = word;
            e.words[3..5].copy_from_slice(&SPECULATION_BARRIER);
        });
    }
    // BL は、止めてあっても通さない
    let jump = base.stub(Stub::Budget);
    base.refused("BL", Reason::Undecodable, |e| {
        e.translation.stubs.retain(|s| s.stub != Stub::Budget);
        e.words[jump] = 0x9400_0000;
    });
}

#[test]
fn speculation_past_a_jump_is_stopped() {
    let base = Edit::of(&[0xb400_0040, NOP, NOP], false);
    let jumps: Vec<_> = (0..base.words.len())
        .filter(|at| base.words[*at] >> 26 == 5 || base.words[*at] & !0x3e0 == 0xd61f_0000)
        .collect();
    assert_eq!(jumps.len(), 3);
    for at in jumps {
        for next in [1, 2] {
            for word in [encode(&constant(X0, 0)), encode(&copy(X0, X1))] {
                base.refused("止める物がない", Reason::Barrier, |e| {
                    e.words[at + next] = word;
                });
            }
        }
    }
    base.refused("終わりで切れている", Reason::Barrier, |e| {
        e.words.pop();
    });
    base.refused("届かない語", Reason::Unreachable, |e| {
        e.words.push(encode(&constant(X0, 0)));
        let at = e.words.len();
        e.put_end(at);
    });
    base.refused("終わりを越えて進む", Reason::Target, |e| {
        e.words.push(encode(&constant(X0, 0)));
    });
}

impl Edit {
    /// 終わりに、どこからも届かない分岐を足す。
    fn put_end(&mut self, at: usize) {
        self.words.push(encode(&jump(at, 2)));
        self.words.extend(SPECULATION_BARRIER);
    }
}

/// 1 ビットを変えた物も、乱数の物も、panic せずに答えを返す。通った物は、使わないレジスタの番号を持たない。
#[test]
fn any_input_is_refused_or_accepted() {
    let mut rng = Rng(9);
    let mut accepted = 0;
    for round in 0..200 {
        let block = translate(PC, &random_block(&mut rng), round % 2 == 0);
        for _ in 0..200 {
            let mut changed = block.clone();
            for _ in 0..=rng.below(2) {
                let at = rng.below(changed.code.len());
                changed.code[at] ^= 1 << rng.below(8);
            }
            let links = 0..changed.links.len() as u32;
            if verify(PC, &changed, changed.metered, links).is_ok() {
                accepted += 1;
                assert_forbidden_registers_are_unused(&changed);
            }
        }
        let mut noise = block;
        for word in noise.code.as_chunks_mut::<4>().0 {
            *word = (rng.next() as u32).to_le_bytes();
        }
        assert!(verify(PC, &noise, noise.metered, 0..0).is_err());
    }
    assert!(accepted > 1000, "{accepted}");
}

/// 検証器とは別の、欄だけを見る単純な調べ方
fn assert_forbidden_registers_are_unused(translation: &Translation) {
    for word in translation.code.as_chunks::<4>().0 {
        let word = u32::from_le_bytes(*word);
        let written = word & 31;
        let class = word >> 25 & 15;
        let is_data = matches!(class, 5 | 8 | 9 | 13);
        // CCMP の下位 4 ビットは NZCV
        let compares = word & 0x1fe0_0000 == 0x1a40_0000;
        let loads = word >> 22 & 0x3ff == 0b11_1110_0001;
        if is_data && !compares || loads {
            assert!(![18, 25, 28, 29].contains(&written), "{word:#x}");
        }
    }
}

#[test]
fn side_exits_with_too_large_refunds_are_refused() {
    let block = with_side_exit(PC, 6, 1, PC + 16, false);
    let base = Edit::new(block);
    assert_eq!(base.check(), Ok(()));
    let refund = base.find(0, encode(&add_sub(false, BUDGET, BUDGET, 2)));
    base.refused("課金と同じ", Reason::Refund, |e| {
        e.put(refund, add_sub(false, BUDGET, BUDGET, 6));
    });
}
