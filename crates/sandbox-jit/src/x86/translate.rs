//! 変換器。続いたゲストの命令から、[`crate::block`] の形の機械語を作る。
//!
//! go-linux の `internal/translate/x86translate.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 命令を足すときは、[`supports`] と [`Builder::insn`] に加える。ホストのフラグの扱いは、`flags.rs` の `flags_use` に
//! 足す (足さなければ、保留したフラグを先に状態に書く)。ブロックの始まりと終わり、命令数の課金、側出口は
//! [`Builder`] が受け持ち、命令ごとの処理は、[`Builder::side_exit`] などを呼ぶだけでよい。
//!
//! 実行ループ ([`crate::engine`]) が使うのは、このファイルの公開関数と [`crate::code::CodeArea`] だけ。ホストの CPU を
//! 足すときは、同じ形の物を用意する。

use std::collections::VecDeque;

use super::asm::Assembler;
use super::processor::Processor;
use super::registers::{ARGUMENT, BUDGET, REASON, STATE};
use super::stubs::{field, indexed, pointed};
use super::*;
use crate::block::{ExitReason, LinkRef, MAX_INSNS, Site, Stub, StubRef, Translation};
use crate::insn::{FPCR_MASK, FPSR_MASK, Insn, Reg, SystemRegister, SystemValue};
use crate::state;

mod arithmetic;
mod atomic;
mod crypto;
mod flags;
mod float;
mod float_vector;
mod integer;
mod memory;
mod pins;
mod structure;
mod vector;

use flags::{Kind, Test};
#[cfg_attr(
    not(target_arch = "x86_64"),
    allow(unused_imports, reason = "実行ループだけが使う")
)]
pub use flags::{pack_flags, unpack_flags};
#[cfg_attr(
    not(target_arch = "x86_64"),
    allow(unused_imports, reason = "実行ループだけが使う")
)]
pub use float::{collect_float_flags, detect_processor, set_rounding};

/// この命令を変換できるか。できなければ、kwemu に任せる。拡張が有効かは、解読のときに決まっている
pub fn supports(insn: &Insn) -> bool {
    match insn {
        Insn::Float(float) => Processor::current().supports(float),
        Insn::Vector(vector) => Processor::current().supports_vector(vector),
        Insn::FloatVector(float) => Processor::current().supports_float_vector(float),
        Insn::Crypto(crypto) => Processor::current().supports_crypto(crypto),
        Insn::Data(_)
        | Insn::Address { .. }
        | Insn::Branch { .. }
        | Insn::BranchIf { .. }
        | Insn::CompareBranch { .. }
        | Insn::TestBranch { .. }
        | Insn::BranchRegister { .. }
        | Insn::Syscall
        | Insn::Nop
        | Insn::Access(_)
        | Insn::Structure(_)
        | Insn::ZeroBlock { .. }
        | Insn::Exclusive { .. }
        | Insn::ClearExclusive
        | Insn::Atomic { .. }
        | Insn::CompareSwap { .. }
        | Insn::ReadSystem { .. }
        | Insn::WriteSystem { .. } => true,
    }
}

/// `pc` から続く命令を変換する。`metered` なら、1 命令ごとに課金する。
///
/// # Panics
///
/// `insns` の数が 1〜[`MAX_INSNS`] でないとき、[`supports`] でない命令があるとき、
/// [`Insn::ends_block`] の命令が途中にあるとき。
pub fn translate(pc: u64, insns: &[Insn], metered: bool) -> Translation {
    assert!((1..=MAX_INSNS).contains(&insns.len()));
    let mut builder = Builder::new(pc, insns.len(), metered);
    for (index, insn) in insns.iter().enumerate() {
        if let Insn::BranchIf { offset, .. }
        | Insn::CompareBranch { offset, .. }
        | Insn::TestBranch { offset, .. } = insn
        {
            let target = pc.wrapping_add(4 * index as u64);
            let target = target.wrapping_add_signed(*offset);
            if let Some(target) = builder.inside(index, target) {
                builder.targets[target] = true;
            }
        }
    }
    for (index, insn) in insns.iter().enumerate() {
        assert!(index + 1 == insns.len() || !insn.ends_block());
        builder.begin(index);
        builder.settle_flags_for(&insns[index..]);
        builder.insn(insn);
    }
    if !insns.last().is_some_and(Insn::ends_block) {
        builder.flush();
        builder.jump_to(pc.wrapping_add(4 * insns.len() as u64));
    }
    builder.finish()
}

/// 命令の列の後ろに置く、めったに通らない部分。`jump` は、そこへ飛ぶ分岐の飛び先の位置
enum Cold {
    /// `start` での課金で、残りが足りなかった
    Budget { jump: usize, start: usize },
    /// `insn` 番目の命令から `target` へ分岐する。`pending` は、そこで保留していたフラグ
    SideExit {
        jump: usize,
        insn: usize,
        target: u64,
        pending: Option<Kind>,
    },
    /// 割り込みがあった。`pc` へ、共通コードを通って進む (そこで戻る)
    Dispatch { jump: usize, pc: u64 },
    /// TLB の組の 1 つ目が外れた。2 つ目が合えば `found` に戻る。`tag` は、組の先頭から数えた 1 つ目のタグの位置
    SecondWay {
        jump: usize,
        site: usize,
        found: usize,
        tag: i32,
    },
    /// 揃っていない番地や NaN などで、kwemu に [`Site`] の命令を任せる
    Step { jump: usize, site: usize },
}

pub(super) struct Builder {
    asm: Assembler,
    pc: u64,
    insns: usize,
    metered: bool,
    /// 今の命令の番号
    current: usize,
    /// 各命令の機械語の始まり
    starts: Vec<usize>,
    /// ブロックの中の条件分岐の飛び先か
    targets: Vec<bool>,
    /// ゲストの NZCV が、状態ではなくホストのフラグにある。その意味
    pending: Option<Kind>,
    /// ここに来るなら、0 だと確かめてある FPCR のビット
    known_clear: i32,
    cold: VecDeque<Cold>,
    stubs: Vec<StubRef>,
    sites: Vec<Site>,
    links: Vec<LinkRef>,
}

impl Builder {
    pub(super) fn new(pc: u64, insns: usize, metered: bool) -> Self {
        Self {
            asm: Assembler::default(),
            pc,
            insns,
            metered,
            current: 0,
            starts: Vec::with_capacity(insns),
            targets: vec![false; insns],
            pending: None,
            known_clear: 0,
            cold: VecDeque::new(),
            stubs: Vec::new(),
            sites: Vec::new(),
            links: Vec::new(),
        }
    }

    /// `index` 番目の命令を始める。先頭では全ての、1 命令ごとに引く版では 1 つ分の課金を置く。
    pub(super) fn begin(&mut self, index: usize) {
        assert_eq!(index, self.starts.len());
        self.current = index;
        // 他から飛んでくる所では、フラグは状態にある
        if self.targets[index] {
            self.flush();
            self.known_clear = 0;
        }
        let start = self.asm.position();
        self.starts.push(start);
        let charge = if self.metered {
            self.sites.push(Site {
                at: start,
                insn: index,
            });
            1
        } else if index == 0 {
            self.insns
        } else {
            return;
        };
        self.asm.alu_immediate(AluOp::Sub, BUDGET, charge);
        let jump = self.asm.jump_if(Cond::Sign);
        self.cold.push_back(Cold::Budget { jump, start });
    }

    /// 今の命令を変換する。
    fn insn(&mut self, insn: &Insn) {
        let pc = self.current_pc();
        let next = pc.wrapping_add(4);
        match *insn {
            Insn::Nop => {}
            Insn::Data(data) => self.data(data),
            Insn::Float(float) => self.float(float),
            Insn::Vector(vector) => self.vector(vector),
            Insn::FloatVector(float) => self.float_vector(float),
            Insn::Crypto(crypto) => self.crypto(crypto),
            Insn::Address { rd, page, offset } => {
                let from = if page { pc & !0xfff } else { pc };
                self.constant(rd, from.wrapping_add_signed(offset));
            }
            Insn::Branch { link, offset } => {
                if link {
                    self.constant(Reg::X(30), next);
                }
                self.jump_to(pc.wrapping_add_signed(offset));
            }
            Insn::BranchIf { condition, offset } => {
                let target = pc.wrapping_add_signed(offset);
                match self.test(condition) {
                    Test::If(cond) => self.side_exit(cond, target),
                    Test::Always => self.side_jump(target),
                    Test::Never => {}
                }
            }
            Insn::CompareBranch {
                sf,
                nonzero,
                rt,
                offset,
            } => {
                let value = self.held(Gpr::Rax, rt);
                self.asm.emit(Inst::Test {
                    width: integer::width(sf),
                    a: value,
                    b: value,
                });
                let cond = if nonzero { Cond::NotEqual } else { Cond::Equal };
                self.side_exit(cond, pc.wrapping_add_signed(offset));
            }
            Insn::TestBranch {
                nonzero,
                rt,
                bit,
                offset,
            } => {
                let reg = self.held(Gpr::Rax, rt);
                self.asm.emit(Inst::BitTest { reg, bit });
                let cond = if nonzero {
                    Cond::Below
                } else {
                    Cond::AboveOrEqual
                };
                self.side_exit(cond, pc.wrapping_add_signed(offset));
            }
            Insn::BranchRegister { link, rn } => {
                // BLR X30 のために、X30 を書く前に読む
                self.read(ARGUMENT, rn);
                if link {
                    self.constant(Reg::X(30), next);
                }
                self.jump_stub(Stub::Dispatch);
            }
            Insn::Syscall => self.exit(ExitReason::Syscall, next),
            Insn::Access(access) => self.access(access),
            Insn::Structure(structure) => self.structure(structure),
            Insn::ZeroBlock { address } => self.zero_block(address),
            Insn::ReadSystem { rt, value } => self.read_system(rt, value),
            Insn::WriteSystem { rt, register } => {
                self.read(Gpr::Rax, rt);
                match register {
                    SystemRegister::ThreadPointer => {
                        self.asm.store(field(state::THREAD_POINTER), Gpr::Rax);
                    }
                    SystemRegister::Flags => self.write_nzcv(),
                    // ない機能のビットは、書いても 0 のまま
                    SystemRegister::Fpcr => {
                        self.asm
                            .alu_immediate_32(AluOp::And, Gpr::Rax, FPCR_MASK as i32);
                        self.asm.store(field(state::FP_CONTROL), Gpr::Rax);
                        self.exit(ExitReason::Control, next);
                    }
                    SystemRegister::Fpsr => {
                        self.asm
                            .alu_immediate_32(AluOp::And, Gpr::Rax, FPSR_MASK as i32);
                        self.asm.store(field(state::FP_STATUS), Gpr::Rax);
                        self.exit(ExitReason::Status, next);
                    }
                }
            }
            Insn::Exclusive {
                op,
                size,
                data,
                base,
            } => self.exclusive(op, size, data, base),
            Insn::ClearExclusive => self.close_monitor(),
            Insn::Atomic {
                op,
                size,
                rs,
                rt,
                base,
            } => self.atomic(op, size, (rs, rt), base),
            Insn::CompareSwap {
                size,
                expected,
                new,
                base,
            } => self.compare_swap(size, (expected, new), base),
        }
    }

    fn read_system(&mut self, rt: Reg, value: SystemValue) {
        if rt == Reg::Zr {
            return;
        }
        match value {
            SystemValue::Constant(value) => return self.constant(rt, value),
            SystemValue::Counter => {
                self.asm.load(Gpr::Rax, field(state::COUNTER));
                self.asm.alu(AluOp::Sub, Gpr::Rax, BUDGET);
                // 課金したが、まだ終えていない命令。この命令も含む
                let unfinished = if self.metered {
                    1
                } else {
                    self.insns - self.current
                };
                self.asm.alu_immediate(AluOp::Sub, Gpr::Rax, unfinished);
            }
            SystemValue::Register(SystemRegister::ThreadPointer) => {
                self.asm.load(Gpr::Rax, field(state::THREAD_POINTER));
            }
            SystemValue::Register(SystemRegister::Flags) => self.read_nzcv(),
            SystemValue::Register(SystemRegister::Fpcr) => {
                self.asm.load(Gpr::Rax, field(state::FP_CONTROL));
            }
            SystemValue::Register(SystemRegister::Fpsr) => self.read_fpsr(),
        }
        self.write(rt, Gpr::Rax);
    }

    /// `rd` を `value` にする。フラグは変えない
    fn constant(&mut self, rd: Reg, value: u64) {
        if rd != Reg::Zr {
            let result = self.result(Gpr::Rax, rd);
            self.asm.set(result, value);
            self.write(rd, result);
        }
    }

    fn current_pc(&self) -> u64 {
        self.pc.wrapping_add(4 * self.current as u64)
    }

    /// `reason` を渡して実行ループに戻り、`next` から続ける。
    fn exit(&mut self, reason: ExitReason, next: u64) {
        self.asm.set(ARGUMENT, next);
        self.asm.set(REASON, reason as u64);
        self.jump_stub(Stub::Exit);
    }

    fn jump_stub(&mut self, stub: Stub) {
        let at = self.asm.jump();
        self.stubs.push(StubRef { at, stub });
    }

    /// `start` にある機械語の番地を渡して戻る。
    fn leave_at(&mut self, start: usize, stub: Stub) {
        let at = self.asm.code_address(ARGUMENT);
        self.asm.patch(at, start);
        self.jump_stub(stub);
    }

    /// 割り込みがなければ ZF が立つ。
    fn test_interrupt(&mut self) {
        self.asm.load(Gpr::Rax, field(state::INTERRUPT_WORD));
        self.asm.emit(Inst::Load {
            size: Size::B4,
            extend: Extend::Zero,
            dst: Gpr::Rax,
            mem: pointed(Gpr::Rax, 0),
        });
        self.asm.emit(Inst::Test {
            width: Width::W32,
            a: Gpr::Rax,
            b: Gpr::Rax,
        });
    }

    /// ゲストの `pc` へ進んで、終わる。
    fn jump_to(&mut self, pc: u64) {
        if pc == self.pc {
            self.test_interrupt();
            let again = self.asm.jump_if(Cond::Equal);
            self.asm.patch(again, 0);
            return self.leave_at(0, Stub::LoopInterrupt);
        }
        // 同じページの前方へは、確かめずに進める (`crate::block::MAX_INSNS`)
        if pc < self.pc || pc >> 12 != self.pc >> 12 {
            self.test_interrupt();
            let jump = self.asm.jump_if(Cond::NotEqual);
            self.cold.push_back(Cold::Dispatch { jump, pc });
        }
        // 番号は、置くときに書き込む。何番でも同じ 5 バイトの命令になる
        let slot = u64::from(state::link_index(self.links.len() as u32));
        self.asm.set(ARGUMENT, slot);
        let at = self.asm.position() - 4;
        self.links.push(LinkRef { at, pc });
        self.asm.jump_indirect(Inst::JumpMemory {
            mem: Mem {
                base: STATE,
                index: Some((ARGUMENT, Scale::Eight)),
                displacement: 0,
            },
        });
    }

    /// `target` が、`insn` 番目より後ろの、このブロックの命令なら、その番号
    fn inside(&self, insn: usize, target: u64) -> Option<usize> {
        let distance = target.wrapping_sub(self.pc);
        let index = usize::try_from(distance / 4).ok()?;
        (distance.is_multiple_of(4) && (insn + 1..self.insns).contains(&index)).then_some(index)
    }

    /// 条件分岐の側出口。`cond` が成り立てば、今の命令からゲストの `target` へ進む。
    ///
    /// 課金したまま動かさない命令の分は、出た先で戻す。保留したフラグも、出た先で状態に書く。
    pub(super) fn side_exit(&mut self, cond: Cond, target: u64) {
        let jump = self.asm.jump_if(cond);
        self.side(jump, target);
    }

    /// 必ず `target` へ進む側出口。この後の命令には、このブロックの他の分岐からだけ届く
    fn side_jump(&mut self, target: u64) {
        let jump = self.asm.jump();
        self.side(jump, target);
    }

    fn side(&mut self, jump: usize, target: u64) {
        self.cold.push_back(Cold::SideExit {
            jump,
            insn: self.current,
            target,
            pending: self.pending,
        });
    }

    fn leave_side(&mut self, insn: usize, target: u64) {
        let inside = self.inside(insn, target);
        let skipped = inside.unwrap_or(self.insns) - insn - 1;
        if skipped > 0 && !self.metered {
            self.asm.alu_immediate(AluOp::Add, BUDGET, skipped);
        }
        if let Some(index) = inside {
            let jump = self.asm.jump();
            self.asm.patch(jump, self.starts[index]);
        } else {
            self.jump_to(target);
        }
    }

    pub(super) fn finish(mut self) -> Translation {
        assert_eq!(self.starts.len(), self.insns);
        while let Some(cold) = self.cold.pop_front() {
            let (Cold::Budget { jump, .. }
            | Cold::SideExit { jump, .. }
            | Cold::Dispatch { jump, .. }
            | Cold::SecondWay { jump, .. }
            | Cold::Step { jump, .. }) = cold;
            self.asm.patch_here(jump);
            match cold {
                Cold::Budget { start, .. } => self.leave_at(start, Stub::Budget),
                Cold::SideExit {
                    insn,
                    target,
                    pending,
                    ..
                } => {
                    // 払い戻しが、ホストのフラグを壊す
                    self.pending = pending;
                    self.flush();
                    self.leave_side(insn, target);
                }
                Cold::Dispatch { pc, .. } => {
                    self.asm.set(ARGUMENT, pc);
                    self.jump_stub(Stub::Dispatch);
                }
                Cold::SecondWay {
                    site, found, tag, ..
                } => self.second_way(site, found, tag),
                Cold::Step { site, .. } => self.leave_at(site, Stub::Step),
            }
        }
        Translation {
            code: self.asm.finish(),
            insns: self.insns,
            metered: self.metered,
            stubs: self.stubs,
            sites: self.sites,
            links: self.links,
        }
    }
}

#[cfg(test)]
pub mod tests;
