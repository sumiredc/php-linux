//! 排他アクセス、LSE のアトミック、CAS と CASP。
//!
//! ホストの LOCK も CMPXCHG も使わず、普通の読み書きを並べる。ゲストのメモリに触るのはこのスレッドだけで、ゲストの
//! CPU は 1 つしかなく、別のタスクに移るのも命令の間だけなので、途中は誰からも見えない (PRD §5.4)。
//!
//! 作業用のレジスタは `memory.rs` と同じ。照合の後は、RAX (番地)、RDI、R8 の他を自由に使う。

use super::integer::width;
use super::memory::{data, size_of_log2};
use super::*;
use crate::insn::{AccessOp, AtomicOp, DataRegisters, ExclusiveOp, Extend as GuestExtend};
use Gpr::{R9, Rax, Rcx, Rdx, Rsi};

/// 触るレジスタと、最初の番地からの距離
fn registers(size: u8, data: DataRegisters) -> impl Iterator<Item = (Reg, i32)> {
    let (first, second) = match data {
        DataRegisters::General(reg) => (reg, None),
        DataRegisters::GeneralPair(first, second) => (first, Some(second)),
        DataRegisters::Vector(_) | DataRegisters::VectorPair(..) => {
            panic!("アトミックは、ベクトルレジスタを使わない")
        }
    };
    [Some(first), second]
        .into_iter()
        .flatten()
        .zip((0..).step_by(1 << size))
}

fn total_bytes(size: u8, data: DataRegisters) -> i32 {
    registers(size, data).count() as i32 * (1 << size)
}

impl Builder {
    pub(super) fn exclusive(&mut self, op: ExclusiveOp, size: u8, data: DataRegisters, base: Reg) {
        let bytes = total_bytes(size, data);
        // 読み込み先が番地のレジスタと重なっても、モニタには前の値を入れる
        self.read(Rax, base);
        let misaligned = self.misaligned(Rax, bytes);
        let ExclusiveOp::Store { status } = op else {
            self.check_aligned(misaligned, Rax, bytes, false);
            for (reg, at) in registers(size, data) {
                self.transfer(AccessOp::Load, size, reg, at);
            }
            self.asm.store(field(state::MONITOR_ADDRESS), Rax);
            self.asm.set(Rax, bytes as u64);
            return self.asm.store(field(state::MONITOR_SIZE), Rax);
        };
        // モニタが合わなければ、メモリには触らず、フォールトにもしない
        self.asm.load(Rcx, field(state::MONITOR_ADDRESS));
        self.asm.alu(AluOp::Cmp, Rcx, Rax);
        let other_address = self.asm.jump_if(Cond::NotEqual);
        self.asm.load(Rcx, field(state::MONITOR_SIZE));
        self.asm.emit(Inst::AluImmediate {
            width: Width::W64,
            op: AluOp::Cmp,
            dst: Rcx,
            imm: bytes,
        });
        let other_size = self.asm.jump_if(Cond::NotEqual);
        self.check_aligned(misaligned, Rax, bytes, true);
        for (reg, at) in registers(size, data) {
            self.transfer(AccessOp::Store, size, reg, at);
        }
        self.asm.set(Rax, 0);
        let done = self.asm.jump();
        self.asm.patch_here(other_address);
        self.asm.patch_here(other_size);
        self.asm.set(Rax, 1);
        self.asm.patch_here(done);
        self.write(status, Rax);
        self.close_monitor();
    }

    /// 大きさは残す ([`state::State::monitor_size`])。フラグは変えない
    pub(super) fn close_monitor(&mut self) {
        self.asm.set(Rax, state::CLOSED_MONITOR);
        self.asm.store(field(state::MONITOR_ADDRESS), Rax);
    }

    /// `base` の番地を、読み書きの両方のために照合する。
    ///
    /// 書けるページは必ず読める ([`crate::tlb`]) ため、書き込みだけを照合する。CAS が何も書かないときも、書けない
    /// ページならフォールトになる。
    fn check_update(&mut self, bytes: i32, base: Reg) {
        let address = self.held(Rax, base);
        let misaligned = self.misaligned(address, bytes);
        self.check_aligned(misaligned, address, bytes, true);
    }

    /// 元の値を、ゼロ拡張して `dst` に読む。
    fn load_old(&mut self, size: u8, dst: Gpr, at: i32) {
        self.asm.emit(Inst::Load {
            size: size_of_log2(size),
            extend: Extend::Zero,
            dst,
            mem: data(at),
        });
    }

    fn store_new(&mut self, size: u8, src: Gpr, at: i32) {
        self.asm.emit(Inst::Store {
            size: size_of_log2(size),
            mem: data(at),
            src,
        });
    }

    pub(super) fn atomic(&mut self, op: AtomicOp, size: u8, (rs, rt): (Reg, Reg), base: Reg) {
        self.check_update(1 << size, base);
        let width = width(size == 3);
        self.load_old(size, Rdx, 0);
        self.read(Rcx, rs);
        let alu = match op {
            AtomicOp::Swap => None,
            AtomicOp::Add => Some(AluOp::Add),
            AtomicOp::Clear => {
                self.asm.unary(width, UnaryOp::Not, Rcx);
                Some(AluOp::And)
            }
            AtomicOp::Xor => Some(AluOp::Xor),
            AtomicOp::Or => Some(AluOp::Or),
            AtomicOp::SignedMax => return self.select(size, (rt, true), Cond::Less),
            AtomicOp::SignedMin => return self.select(size, (rt, true), Cond::Greater),
            AtomicOp::UnsignedMax => return self.select(size, (rt, false), Cond::Below),
            AtomicOp::UnsignedMin => return self.select(size, (rt, false), Cond::Above),
        };
        if let Some(op) = alu {
            self.asm.alu_width(width, op, Rcx, Rdx);
        }
        self.store_new(size, Rcx, 0);
        self.write(rt, Rdx);
    }

    /// 元の値 (RDX) と RCX のどちらかを書く。`old_if` は、RCX と元の値を比べて、元の値を残す条件
    fn select(&mut self, size: u8, (rt, signed): (Reg, bool), old_if: Cond) {
        let width = width(size == 3);
        self.asm.copy(Rsi, Rdx);
        self.asm.extend(Rsi, GuestExtend { signed, size });
        self.asm.extend(Rcx, GuestExtend { signed, size });
        self.asm.alu_width(width, AluOp::Cmp, Rcx, Rsi);
        self.asm.emit(Inst::MoveIf {
            width,
            cond: old_if,
            dst: Rcx,
            src: Rdx,
        });
        self.store_new(size, Rcx, 0);
        self.write(rt, Rdx);
    }

    /// 違っていたら、読んだ値をそのまま書き戻す。
    pub(super) fn compare_swap(
        &mut self,
        size: u8,
        (expected, new): (DataRegisters, DataRegisters),
        base: Reg,
    ) {
        self.check_update(total_bytes(size, expected), base);
        let width = width(size == 3);
        let old = [Rdx, Rcx];
        // 違うビットを RSI に集める
        for (number, ((reg, at), old)) in registers(size, expected).zip(old).enumerate() {
            self.load_old(size, old, at);
            let different = [Rsi, R9][number];
            self.read(different, reg);
            self.asm.extend(
                different,
                GuestExtend {
                    signed: false,
                    size,
                },
            );
            self.asm.alu_width(width, AluOp::Xor, different, old);
            if number > 0 {
                self.asm.alu_width(width, AluOp::Or, Rsi, different);
            }
        }
        for ((reg, at), old) in registers(size, new).zip(old) {
            self.read(Rsi, reg);
            self.asm.emit(Inst::MoveIf {
                width,
                cond: Cond::NotEqual,
                dst: Rsi,
                src: old,
            });
            self.store_new(size, Rsi, at);
        }
        for ((reg, _), old) in registers(size, expected).zip(old) {
            self.write(reg, old);
        }
    }
}
