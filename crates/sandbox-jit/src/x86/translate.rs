//! 変換器。続いたゲストの命令から、[`crate::block`] の形の機械語を作る。
//!
//! go-linux の `internal/translate/x86translate.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 命令を足すときは、[`supports`] と [`Builder::insn`] に加える。ブロックの始まりと終わり、命令数の課金、側出口は
//! [`Builder`] が受け持ち、命令ごとの処理は、[`Builder::side_exit`] などを呼ぶだけでよい。
//!
//! 実行ループ ([`crate::engine`]) が使うのは、このファイルの公開関数と [`crate::code::CodeArea`] だけ。ホストの CPU を
//! 足すときは、同じ形の物を用意する。

use std::collections::VecDeque;

use super::asm::Assembler;
use super::registers::{ARGUMENT, BUDGET, REASON, STATE};
use super::stubs::{field, pointed};
use super::*;
use crate::block::{ExitReason, LinkRef, MAX_INSNS, Site, Stub, StubRef, Translation};
use crate::insn::Insn;
use crate::state;

/// この命令を変換できるか。できなければ、kwemu に任せる
pub fn supports(insn: &Insn) -> bool {
    matches!(
        insn,
        Insn::Nop | Insn::Branch { link: false, .. } | Insn::Syscall
    )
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
        assert!(index + 1 == insns.len() || !insn.ends_block());
        builder.begin(index);
        builder.insn(insn);
    }
    if !insns.last().is_some_and(Insn::ends_block) {
        builder.jump_to(pc.wrapping_add(4 * insns.len() as u64));
    }
    builder.finish()
}

// 状態の欄に置く NZCV。LAHF と SETO AL の結果と同じ場所に置き、C は x86 の引き算の CF (ARM の逆) で持つ
const HOST_N: u32 = 15;
const HOST_Z: u32 = 14;
const HOST_C: u32 = 8;
const HOST_V: u32 = 0;

/// `kw_regs` の NZCV を、[`state::FLAGS`] の形にする。
pub fn pack_flags(nzcv: u32) -> u64 {
    let bit = |from: u32, to: u32| u64::from(nzcv >> from & 1) << to;
    bit(31, HOST_N) | bit(30, HOST_Z) | bit(29, HOST_C) ^ 1 << HOST_C | bit(28, HOST_V)
}

/// [`pack_flags`] の逆。NZCV の他のビットは 0 になる
pub fn unpack_flags(flags: u64) -> u32 {
    let bit = |from: u32, to: u32| ((flags >> from & 1) as u32) << to;
    bit(HOST_N, 31) | bit(HOST_Z, 30) | bit(HOST_C, 29) ^ 1 << 29 | bit(HOST_V, 28)
}

/// 命令の列の後ろに置く、めったに通らない部分。`jump` は、そこへ飛ぶ分岐の飛び先の位置
enum Cold {
    /// `start` での課金で、残りが足りなかった
    Budget { jump: usize, start: usize },
    /// `insn` 番目の命令から `target` へ分岐する
    SideExit {
        jump: usize,
        insn: usize,
        target: u64,
    },
    /// 割り込みがあった。`pc` へ、共通コードを通って進む (そこで戻る)
    Dispatch { jump: usize, pc: u64 },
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
        match *insn {
            Insn::Nop => {}
            Insn::Branch {
                link: false,
                offset,
            } => self.jump_to(self.current_pc().wrapping_add_signed(offset)),
            Insn::Syscall => {
                self.asm.set(ARGUMENT, self.current_pc().wrapping_add(4));
                self.asm.set(REASON, ExitReason::Syscall as u64);
                self.jump_stub(Stub::Exit);
            }
            _ => panic!("変換できない命令: {insn:?}"),
        }
    }

    fn current_pc(&self) -> u64 {
        self.pc.wrapping_add(4 * self.current as u64)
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

    /// 条件分岐の側出口。`cond` が成り立てば、今の命令からゲストの `target` へ進む。
    ///
    /// 課金したまま動かさない命令の分は、出た先で戻す。
    pub(super) fn side_exit(&mut self, cond: Cond, target: u64) {
        let jump = self.asm.jump_if(cond);
        let insn = self.current;
        self.cold.push_back(Cold::SideExit { jump, insn, target });
    }

    fn leave_side(&mut self, insn: usize, target: u64) {
        let distance = target.wrapping_sub(self.pc);
        let index = (distance / 4) as usize;
        let inside = distance.is_multiple_of(4) && (insn + 1..self.insns).contains(&index);
        let next = if inside { index } else { self.insns };
        let skipped = next - insn - 1;
        if skipped > 0 && !self.metered {
            self.asm.alu_immediate(AluOp::Add, BUDGET, skipped);
        }
        if inside {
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
            | Cold::Dispatch { jump, .. }) = cold;
            self.asm.patch_here(jump);
            match cold {
                Cold::Budget { start, .. } => self.leave_at(start, Stub::Budget),
                Cold::SideExit { insn, target, .. } => self.leave_side(insn, target),
                Cold::Dispatch { pc, .. } => {
                    self.asm.set(ARGUMENT, pc);
                    self.jump_stub(Stub::Dispatch);
                }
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
