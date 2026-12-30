//! 変換器。続いたゲストの命令から、[`crate::block`] の形の機械語を作る。
//!
//! go-linux の `internal/translate/translate.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 命令を足すときは、[`supports`] と [`Builder::insn`] に加える。ブロックの始まりと終わり、命令数の課金、側出口は
//! [`Builder`] が受け持ち、命令ごとの処理は、[`Builder::side_exit`] などを呼ぶだけでよい。
//!
//! 整数の命令は、レジスタだけを [`registers`] の割り当てに読み替えて、同じ命令にする。ゲストの NZCV はホストの NZCV に
//! 置いたままなので、他の処理は、フラグを変えない命令だけを使う。
//!
//! メモリの読み書きは [`memory`]、排他アクセスとアトミックは [`atomic`] にある。

use std::collections::VecDeque;

use super::asm::{Assembler, shifted};
use super::registers::{ARGUMENT, BUDGET, REASON, SCRATCH, STATE, home};
use super::*;
use crate::block::{ExitReason, LinkRef, MAX_INSNS, Site, Stub, StubRef, Translation};
use crate::insn::{
    AccessOp, BitfieldOp, Condition, Data, Operand, Shift, SystemRegister, SystemValue,
};
use crate::state::{self, State};

mod atomic;
mod memory;
#[cfg(test)]
pub mod tests;

/// ホストのフラグに使う NZCV のビット
const NZCV: u32 = 0xf000_0000;

/// ゲストの NZCV を、[`crate::state::State::flags`] の形にする。aarch64 では、そのまま使える
pub fn pack_flags(nzcv: u32) -> u64 {
    (nzcv & NZCV).into()
}

pub fn unpack_flags(flags: u64) -> u32 {
    flags as u32 & NZCV
}

/// 浮動小数点を足すとき (#64) に、CPU の機能を調べる
pub fn detect_processor() {}

/// 浮動小数点は変換しないため、FPCR を使わない
pub fn set_rounding(_: &mut State) {}

/// 浮動小数点は変換しないため、例外は起きない
pub fn collect_float_flags(_: &mut State) {}

/// この命令を変換できるか。できなければ、kwemu に任せる
pub fn supports(insn: &Insn) -> bool {
    match insn {
        // CRC32 は、ホストにもあるときだけ、ゲストの拡張に残る ([`extensions`])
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
        | Insn::ZeroBlock { .. }
        | Insn::Exclusive { .. }
        | Insn::ClearExclusive
        | Insn::Atomic { .. }
        | Insn::CompareSwap { .. } => true,
        // FPCR と FPSR は、浮動小数点の演算と一緒に足す (#64)
        Insn::ReadSystem { value, .. } => !matches!(
            value,
            SystemValue::Register(SystemRegister::Fpcr | SystemRegister::Fpsr)
        ),
        Insn::WriteSystem { register, .. } => {
            !matches!(register, SystemRegister::Fpcr | SystemRegister::Fpsr)
        }
        // #64 で足す
        Insn::Float(_)
        | Insn::Vector(_)
        | Insn::FloatVector(_)
        | Insn::Crypto(_)
        | Insn::Structure(_) => false,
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
        assert!(index + 1 == insns.len() || !insn.ends_block());
        builder.begin(index);
        builder.insn(insn);
    }
    if !insns.last().is_some_and(Insn::ends_block) {
        builder.jump_to(pc.wrapping_add(4 * insns.len() as u64));
    }
    builder.finish()
}

/// 命令の列の後ろに置く、めったに通らない部分。`jump` は、そこへ飛ぶ分岐の位置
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
    /// TLB の組の 1 つ目が外れた。2 つ目が合えば `site` に戻る
    SecondWay {
        jump: usize,
        check: memory::Check,
        site: usize,
    },
    /// 番地が揃っていなかった。kwemu に [`Site`] の命令を任せる
    Misaligned { jump: usize, site: usize },
}

struct Builder {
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
    fn new(pc: u64, insns: usize, metered: bool) -> Self {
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
    fn begin(&mut self, index: usize) {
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
        let charge = Operand::Immediate(charge as u64);
        self.asm.add_sub(true, BUDGET, BUDGET, charge);
        let jump = self.asm.jump_if_exhausted();
        self.cold.push_back(Cold::Budget { jump, start });
    }

    /// 今の命令の pc
    fn current_pc(&self) -> u64 {
        self.pc.wrapping_add(4 * self.current as u64)
    }

    /// 今の命令を変換する。
    fn insn(&mut self, insn: &Insn) {
        let pc = self.current_pc();
        let next = pc.wrapping_add(4);
        match *insn {
            Insn::Nop => {}
            Insn::Data(data) => self.data(data),
            Insn::Float(_)
            | Insn::Vector(_)
            | Insn::FloatVector(_)
            | Insn::Crypto(_)
            | Insn::Structure(_) => {
                panic!("変換できない命令: {insn:?}")
            }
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
                self.branch_if(condition, pc.wrapping_add_signed(offset));
            }
            Insn::CompareBranch {
                sf,
                nonzero,
                rt,
                offset,
            } => {
                let rt = self.held(SCRATCH[0], rt);
                let branch = Insn::CompareBranch {
                    sf,
                    nonzero,
                    rt,
                    offset: 0,
                };
                self.side_exit(branch, pc.wrapping_add_signed(offset));
            }
            Insn::TestBranch {
                nonzero,
                rt,
                bit,
                offset,
            } => {
                let rt = self.held(SCRATCH[0], rt);
                let branch = Insn::TestBranch {
                    nonzero,
                    rt,
                    bit,
                    offset: 0,
                };
                self.side_exit(branch, pc.wrapping_add_signed(offset));
            }
            Insn::BranchRegister { link, rn } => {
                // BLR X30 のために、X30 を書く前に読む
                let target = self.held(ARGUMENT, rn);
                if target != ARGUMENT {
                    self.asm.copy(ARGUMENT, target);
                }
                if link {
                    self.constant(Reg::X(30), next);
                }
                self.jump_stub(Stub::Dispatch);
            }
            Insn::Syscall => {
                self.asm.set(ARGUMENT, next);
                self.asm.set(REASON, ExitReason::Syscall as u64);
                self.jump_stub(Stub::Exit);
            }
            Insn::ReadSystem { rt, value } => self.read_system(rt, value),
            Insn::WriteSystem { rt, register } => {
                let value = self.held(SCRATCH[0], rt);
                match register {
                    SystemRegister::ThreadPointer => {
                        self.asm.store(value, STATE, state::THREAD_POINTER);
                    }
                    SystemRegister::Flags => self.asm.emit(Insn::WriteSystem {
                        rt: value,
                        register,
                    }),
                    SystemRegister::Fpcr | SystemRegister::Fpsr => {
                        panic!("変換できない命令: {insn:?}")
                    }
                }
            }
            Insn::Access(access) => self.access(access),
            Insn::ZeroBlock { address } => self.zero_block(address),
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

    fn branch_if(&mut self, condition: Condition, target: u64) {
        let branch = Insn::BranchIf {
            condition,
            offset: 0,
        };
        self.side_exit(branch, target);
    }

    fn read_system(&mut self, rt: Reg, value: SystemValue) {
        if rt == Reg::Zr {
            return;
        }
        let result = self.result(rt);
        match value {
            SystemValue::Constant(value) => self.asm.set(result, value),
            SystemValue::Counter => {
                // 課金したが、まだ終えていない命令。この命令も含む
                let unfinished = if self.metered {
                    1
                } else {
                    self.insns - self.current
                };
                let counter = SCRATCH[0];
                self.asm.load(counter, STATE, state::COUNTER);
                let left = shifted(BUDGET, Shift::Left, 0);
                self.asm.add_sub(true, counter, counter, left);
                let unfinished = Operand::Immediate(unfinished as u64);
                self.asm.add_sub(true, result, counter, unfinished);
            }
            SystemValue::Register(SystemRegister::ThreadPointer) => {
                self.asm.load(result, STATE, state::THREAD_POINTER);
            }
            SystemValue::Register(SystemRegister::Flags) => {
                self.asm.emit(Insn::ReadSystem { rt: result, value });
            }
            SystemValue::Register(SystemRegister::Fpcr | SystemRegister::Fpsr) => {
                panic!("変換できない値: {value:?}")
            }
        }
        self.write(rt, result);
    }

    /// `rd` を `value` にする。
    fn constant(&mut self, rd: Reg, value: u64) {
        self.read_system(rd, SystemValue::Constant(value));
    }

    /// `guest` の値を持つホストのレジスタ。状態にあれば、`scratch` に読む
    fn held(&mut self, scratch: Reg, guest: Reg) -> Reg {
        if stays(guest) {
            return guest;
        }
        self.asm.load(scratch, STATE, slot(guest));
        scratch
    }

    /// `guest` に書く値を作るホストのレジスタ。作った後に [`Builder::write`] を呼ぶ
    fn result(&self, guest: Reg) -> Reg {
        if stays(guest) { guest } else { SCRATCH[0] }
    }

    fn write(&mut self, guest: Reg, result: Reg) {
        // 番号が同じでも、作業用のレジスタはゲストの X16 などではない
        if !stays(guest) {
            self.asm.store(result, STATE, slot(guest));
        }
    }

    /// `guest` を、ホストのレジスタ `value` の値にする。
    fn put(&mut self, guest: Reg, value: Reg) {
        if home(guest) {
            self.asm.copy(guest, value);
        } else {
            self.write(guest, value);
        }
    }

    /// 整数の命令を、ホストのレジスタを使う同じ命令にする。
    fn data(&mut self, mut data: Data) {
        let Registers {
            rd,
            keeps_rd,
            mut sources,
        } = registers_of(&mut data);
        // 読むレジスタは、書き込み先と重なることがある。ホストの命令も、書く前に全て読む
        let mut loaded: [Option<(Reg, Reg)>; 3] = [None; 3];
        let mut read = |asm: &mut Assembler, guest: Reg| {
            if stays(guest) {
                return guest;
            }
            for (place, scratch) in loaded.iter_mut().zip(SCRATCH) {
                match *place {
                    Some((held, host)) if held == guest => return host,
                    Some(_) => {}
                    None => {
                        asm.load(scratch, STATE, slot(guest));
                        *place = Some((guest, scratch));
                        return scratch;
                    }
                }
            }
            unreachable!("読むレジスタは 3 つまで")
        };
        for source in sources.iter_mut().flatten() {
            **source = read(&mut self.asm, **source);
        }
        let written = rd.map(|rd| {
            let guest = *rd;
            *rd = if keeps_rd {
                read(&mut self.asm, guest)
            } else {
                self.result(guest)
            };
            (guest, *rd)
        });
        self.asm.data(data);
        if let Some((guest, host)) = written {
            self.write(guest, host);
        }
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

    /// ゲストの `pc` へ進んで、終わる。
    fn jump_to(&mut self, pc: u64) {
        if pc == self.pc {
            let interrupt = SCRATCH[0];
            self.asm.read_interrupt(interrupt);
            let again = self.asm.open(Insn::CompareBranch {
                sf: false,
                nonzero: false,
                rt: interrupt,
                offset: 0,
            });
            self.asm.patch(again, 0);
            return self.leave_at(0, Stub::LoopInterrupt);
        }
        // 同じページの前方へは、確かめずに進める (`crate::block::MAX_INSNS`)
        if pc < self.pc || pc >> 12 != self.pc >> 12 {
            let interrupt = SCRATCH[0];
            self.asm.read_interrupt(interrupt);
            let jump = self.asm.jump_if_set(false, interrupt);
            self.cold.push_back(Cold::Dispatch { jump, pc });
        }
        // 番号は、置くときに書き込む ([`super::stubs::number_link`])。機械語は、その後は変えない
        let index = state::link_index(self.links.len() as u32);
        let at = self.asm.link_number(ARGUMENT, index);
        self.links.push(LinkRef { at, pc });
        let target = SCRATCH[0];
        self.asm
            .indexed(AccessOp::Load, 3, target, (STATE, ARGUMENT), 3);
        self.asm.jump_register(target);
    }

    /// `target` が、`insn` 番目より後ろの、このブロックの命令なら、その番号
    fn inside(&self, insn: usize, target: u64) -> Option<usize> {
        let distance = target.wrapping_sub(self.pc);
        let index = usize::try_from(distance / 4).ok()?;
        (distance.is_multiple_of(4) && (insn + 1..self.insns).contains(&index)).then_some(index)
    }

    /// 条件分岐の側出口。`branch` が分岐すれば、今の命令からゲストの `target` へ進む。
    ///
    /// 課金したまま動かさない命令の分は、出た先で戻す。
    fn side_exit(&mut self, branch: Insn, target: u64) {
        let jump = self.asm.open(branch);
        self.cold.push_back(Cold::SideExit {
            jump,
            insn: self.current,
            target,
        });
    }

    fn leave_side(&mut self, insn: usize, target: u64) {
        let inside = self.inside(insn, target);
        let skipped = inside.unwrap_or(self.insns) - insn - 1;
        if skipped > 0 && !self.metered {
            let skipped = Operand::Immediate(skipped as u64);
            self.asm.add_sub(false, BUDGET, BUDGET, skipped);
        }
        if let Some(index) = inside {
            let jump = self.asm.jump();
            self.asm.patch(jump, self.starts[index]);
        } else {
            self.jump_to(target);
        }
    }

    fn finish(mut self) -> Translation {
        assert_eq!(self.starts.len(), self.insns);
        while let Some(cold) = self.cold.pop_front() {
            let (Cold::Budget { jump, .. }
            | Cold::SideExit { jump, .. }
            | Cold::Dispatch { jump, .. }
            | Cold::SecondWay { jump, .. }
            | Cold::Misaligned { jump, .. }) = cold;
            self.asm.patch_here(jump);
            match cold {
                Cold::Budget { start, .. } => self.leave_at(start, Stub::Budget),
                Cold::SideExit { insn, target, .. } => self.leave_side(insn, target),
                Cold::Dispatch { pc, .. } => {
                    self.asm.set(ARGUMENT, pc);
                    self.jump_stub(Stub::Dispatch);
                }
                Cold::SecondWay { check, site, .. } => self.second_way(check, site),
                Cold::Misaligned { site, .. } => self.leave_at(site, Stub::Step),
            }
        }
        // 実行ループは、位置の順に並んでいる物から探す。1 命令ごとに引く版では、課金の場所もここに入る
        debug_assert!(self.sites.is_sorted_by_key(|site| site.at));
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

/// ホストの命令でも、同じ番号のまま使えるか
fn stays(guest: Reg) -> bool {
    guest == Reg::Zr || home(guest)
}

fn slot(guest: Reg) -> i32 {
    state::register(guest).expect("XZR ではない")
}

/// 命令が使うレジスタの欄
struct Registers<'a> {
    rd: Option<&'a mut Reg>,
    /// `rd` の前の値も使う
    keeps_rd: bool,
    sources: [Option<&'a mut Reg>; 3],
}

fn register_of(operand: &mut Operand) -> Option<&mut Reg> {
    match operand {
        Operand::Immediate(_) => None,
        Operand::Shifted { rm, .. } | Operand::Extended { rm, .. } => Some(rm),
    }
}

fn registers_of(data: &mut Data) -> Registers<'_> {
    let keeps_rd = matches!(
        data,
        Data::MoveKeep { .. }
            | Data::Bitfield {
                op: BitfieldOp::Insert,
                ..
            }
    );
    let (rd, sources) = match data {
        Data::AddSub {
            rd, rn, operand, ..
        }
        | Data::Logic {
            rd, rn, operand, ..
        } => (Some(rd), [Some(rn), register_of(operand), None]),
        Data::Move { rd, .. } | Data::MoveKeep { rd, .. } => (Some(rd), [None, None, None]),
        Data::Bitfield { rd, rn, .. } | Data::Unary { rd, rn, .. } => {
            (Some(rd), [Some(rn), None, None])
        }
        Data::Extract { rd, rn, rm, .. }
        | Data::AddSubCarry { rd, rn, rm, .. }
        | Data::Select { rd, rn, rm, .. }
        | Data::Divide { rd, rn, rm, .. }
        | Data::ShiftBy { rd, rn, rm, .. }
        | Data::MultiplyHigh { rd, rn, rm, .. }
        | Data::Crc32 { rd, rn, rm, .. } => (Some(rd), [Some(rn), Some(rm), None]),
        Data::CompareIf { rn, operand, .. } => (None, [Some(rn), register_of(operand), None]),
        Data::Multiply { rd, rn, rm, ra, .. } | Data::MultiplyLong { rd, rn, rm, ra, .. } => {
            (Some(rd), [Some(rn), Some(rm), Some(ra)])
        }
    };
    Registers {
        rd,
        keeps_rd,
        sources,
    }
}
