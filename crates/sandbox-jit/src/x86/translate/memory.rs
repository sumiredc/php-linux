//! メモリの読み書き。
//!
//! go-linux の `internal/translate/x86dp.go` と `x86translate.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 1 命令の全ての範囲を、読み書きの前に 1 度で照合する。外れたら、何も変えずに [`Stub::Miss`] で戻る。そのため、
//! フォールトした命令は、レジスタもメモリも途中まで変えない。照合は決まった形で書く (検証器の `guest_access`)。
//!
//! 作業用のレジスタは RAX (番地)、RCX、RDX、RSI、RDI (ページ)、R8 (ページの中の位置)、R9 (V0 の番地)。
//!
//! ベクトルレジスタの値も、汎用レジスタで運ぶ。XMM は、計算する命令 (`float.rs`) と並べ替える命令 (`vector.rs`)
//! だけで使う。

use super::*;
use crate::insn::{Access, AccessOp, AddressMode, DataRegisters};
use crate::state::{TLB_SETS, TLB_WAYS, TlbEntry};
use Gpr::{R8, R9, Rax, Rcx, Rdi, Rdx, Rsi};

/// DC ZVA が 0 にする大きさ
const ZERO_BLOCK: i32 = 64;

pub(super) fn size_of_log2(size: u8) -> Size {
    match size {
        0 => Size::B1,
        1 => Size::B2,
        2 => Size::B4,
        3 => Size::B8,
        _ => panic!("汎用レジスタに収まらない大きさ: {size}"),
    }
}

/// 照合したページの、アクセスの先頭から `displacement` バイト目
pub(super) fn data(displacement: i32) -> Mem {
    Mem {
        base: Rdi,
        index: Some((R8, Scale::One)),
        displacement,
    }
}

impl Builder {
    pub(super) fn access(&mut self, access: Access) {
        let Access {
            op,
            size,
            data: registers,
            address,
            aligned,
        } = access;
        let base = self.access_address(address);
        let misaligned = aligned.then(|| self.misaligned(base, 1 << size)).flatten();
        let count = match registers {
            DataRegisters::General(_) | DataRegisters::Vector(_) => 1,
            DataRegisters::GeneralPair(..) | DataRegisters::VectorPair(..) => 2,
        };
        let bytes = 1 << size;
        let write = op == AccessOp::Store;
        self.check_aligned(misaligned, base, count * bytes, write);

        match registers {
            DataRegisters::General(reg) => self.transfer(op, size, reg, 0),
            DataRegisters::GeneralPair(first, second) => {
                self.transfer(op, size, first, 0);
                self.transfer(op, size, second, bytes);
            }
            DataRegisters::Vector(reg) => {
                self.asm.load(R9, field(state::VECTOR_REGISTERS));
                self.transfer_vector(write, size, reg, 0);
            }
            DataRegisters::VectorPair(first, second) => {
                self.asm.load(R9, field(state::VECTOR_REGISTERS));
                self.transfer_vector(write, size, first, 0);
                self.transfer_vector(write, size, second, bytes);
            }
        }
        match address {
            AddressMode::PreIndex { base: reg, .. } => self.write(reg, base),
            AddressMode::PostIndex { base: reg, offset } => {
                let result = self.result(Rax, reg);
                self.add(result, base, offset);
                self.write(reg, result);
            }
            AddressMode::Offset { .. }
            | AddressMode::Indexed { .. }
            | AddressMode::Literal { .. } => {}
        }
    }

    /// `address` が `bytes` に揃っていなければ飛ぶ分岐。[`Builder::check_aligned`] に渡す
    pub(super) fn misaligned(&mut self, address: Gpr, bytes: i32) -> Option<usize> {
        (bytes > 1).then(|| {
            self.asm.emit(Inst::TestImmediate {
                width: Width::W32,
                reg: address,
                imm: bytes - 1,
            });
            self.asm.jump_if(Cond::NotEqual)
        })
    }

    /// [`Builder::check`] をし、`misaligned` の飛び先を、その命令を kwemu に任せる所にする。
    pub(super) fn check_aligned(
        &mut self,
        misaligned: Option<usize>,
        address: Gpr,
        bytes: i32,
        write: bool,
    ) {
        let site = self.check(address, bytes, write);
        if let Some(jump) = misaligned {
            self.cold.push_back(Cold::Step { jump, site });
        }
    }

    /// DC ZVA
    pub(super) fn zero_block(&mut self, address: Reg) {
        self.read(Rax, address);
        self.asm.emit(Inst::AluImmediate {
            width: Width::W64,
            op: AluOp::And,
            dst: Rax,
            imm: -ZERO_BLOCK,
        });
        self.check(Rax, ZERO_BLOCK, true);
        self.asm.set(Rdx, 0);
        for at in (0..ZERO_BLOCK).step_by(8) {
            self.asm.store(data(at), Rdx);
        }
    }

    /// 最初のバイトの番地を持つレジスタ。固定したレジスタのこともあるため、読むだけにする
    fn access_address(&mut self, address: AddressMode) -> Gpr {
        match address {
            AddressMode::PostIndex { base, .. } => self.held(Rax, base),
            AddressMode::Offset { base, offset } | AddressMode::PreIndex { base, offset } => {
                let base = self.held(Rax, base);
                if offset == 0 {
                    return base;
                }
                self.add(Rax, base, offset);
                Rax
            }
            AddressMode::Indexed {
                base,
                index,
                extend,
                amount,
            } => {
                self.read(Rax, index);
                self.asm.extend(Rax, extend);
                self.asm.shift_by(Width::W64, ShiftOp::Left, Rax, amount);
                let base = self.held(Rcx, base);
                self.asm.alu(AluOp::Add, Rax, base);
                Rax
            }
            AddressMode::Literal { offset } => {
                let address = self.current_pc().wrapping_add_signed(offset);
                self.asm.set(Rax, address);
                Rax
            }
        }
    }

    /// `dst` = `src` + `offset`。フラグは変えない
    pub(super) fn add(&mut self, dst: Gpr, src: Gpr, offset: i64) {
        let displacement = i32::try_from(offset).expect("読み書きの即値は 32 ビットに収まる");
        self.asm.emit(Inst::Address {
            dst,
            mem: pointed(src, displacement),
        });
    }

    /// `address` から `bytes` バイトを TLB と照合し、[`data`] で触れるようにする。戻り値は [`Site`] の位置。
    ///
    /// 組は最初のバイト、タグは最後のバイトのページ番号なので、ページをまたげば必ず外れる。外れても次の組を見て、
    /// どちらにもなければ [`Stub::Miss`] へ出る。予測が外れて先へ進んでも、届くのは TLB にあるページ (空きなら 0) と、
    /// その後ろの `bytes` バイトまで。
    pub(super) fn check(&mut self, address: Gpr, bytes: i32, write: bool) -> usize {
        let half = if write {
            std::mem::offset_of!(TlbEntry, write_tag)
        } else {
            std::mem::offset_of!(TlbEntry, read_tag)
        };
        let tag = state::TLB + half as i32;
        self.asm.emit(Inst::Address {
            dst: Rdx,
            mem: pointed(address, bytes - 1),
        });
        self.asm
            .shift_by(Width::W64, ShiftOp::LogicalRight, Rdx, 12);
        self.asm.copy(Rsi, address);
        self.asm
            .shift_by(Width::W64, ShiftOp::LogicalRight, Rsi, 12);
        self.asm
            .alu_immediate_32(AluOp::And, Rsi, TLB_SETS as i32 - 1);
        let set_bytes = TLB_WAYS * size_of::<TlbEntry>();
        self.asm
            .shift_by(Width::W32, ShiftOp::Left, Rsi, set_bytes.ilog2() as u8);
        self.asm.emit(Inst::CompareMemory {
            reg: Rdx,
            mem: indexed(Rsi, Scale::One, tag),
        });
        let jump = self.asm.jump_if(Cond::NotEqual);
        let site = self.asm.position();
        self.sites.push(Site {
            at: site,
            insn: self.current,
        });
        self.asm.load(Rdi, indexed(Rsi, Scale::One, tag + 8));
        let found = self.asm.position();
        self.cold.push_back(Cold::SecondWay {
            jump,
            site,
            found,
            tag,
        });
        self.asm.emit(Inst::Move {
            width: Width::W32,
            dst: R8,
            src: address,
        });
        self.asm.alu_immediate_32(AluOp::And, R8, 0xfff);
        site
    }

    /// [`Cold::SecondWay`] の中身
    pub(super) fn second_way(&mut self, site: usize, found: usize, tag: i32) {
        let tag = tag + size_of::<TlbEntry>() as i32;
        self.asm.emit(Inst::CompareMemory {
            reg: Rdx,
            mem: indexed(Rsi, Scale::One, tag),
        });
        self.asm.load(Rdi, indexed(Rsi, Scale::One, tag + 8));
        let hit = self.asm.jump_if(Cond::Equal);
        self.asm.patch(hit, found);
        self.leave_at(site, Stub::Miss);
    }

    pub(super) fn transfer(&mut self, op: AccessOp, size: u8, reg: Reg, at: i32) {
        let size = size_of_log2(size);
        let extend = match op {
            AccessOp::Store => {
                let src = self.held(Rdx, reg);
                return self.asm.emit(Inst::Store {
                    size,
                    mem: data(at),
                    src,
                });
            }
            AccessOp::Load => Extend::Zero,
            AccessOp::LoadSigned32 => Extend::Sign32,
            AccessOp::LoadSigned64 => Extend::Sign64,
        };
        let result = self.result(Rdx, reg);
        self.asm.emit(Inst::Load {
            size,
            extend,
            dst: result,
            mem: data(at),
        });
        self.write(reg, result);
    }

    /// V0 の番地は R9 にある。読むときは、レジスタの残りの上位を 0 にする
    fn transfer_vector(&mut self, write: bool, size: u8, reg: u8, at: i32) {
        let register = |half| pointed(R9, 16 * i32::from(reg) + 8 * half);
        let whole = size == 4;
        let part = size_of_log2(if whole { 3 } else { size });
        for half in 0..=i32::from(whole) {
            let (from, to) = if write {
                (register(half), data(at + 8 * half))
            } else {
                (data(at + 8 * half), register(half))
            };
            self.asm.emit(Inst::Load {
                size: part,
                extend: Extend::Zero,
                dst: Rdx,
                mem: from,
            });
            self.asm.emit(Inst::Store {
                size: if write { part } else { Size::B8 },
                mem: to,
                src: Rdx,
            });
        }
        if !write && !whole {
            self.asm.set(Rdx, 0);
            self.asm.store(register(1), Rdx);
        }
    }
}
