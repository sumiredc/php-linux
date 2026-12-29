//! 整数のデータ処理。
//!
//! go-linux の `internal/translate/x86dp.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 作業用のレジスタは RAX、RCX、RDX、RSI、RDI。結果は、[`crate::insn`] の決まりどおり、読む物を全て読んだ後に書く。
//! 固定したレジスタで直接計算するときは、他のオペランドと重ならないことを確かめる。

use super::*;
use crate::insn::{
    BitfieldOp, Data, Extend as GuestExtend, LogicOp, Operand, Shift, UnaryOp as Bits,
};
use Gpr::{Rax, Rcx, Rdi, Rdx, Rsi};

pub(super) fn width(sf: bool) -> Width {
    if sf { Width::W64 } else { Width::W32 }
}

fn width_bits(sf: bool) -> u8 {
    if sf { 64 } else { 32 }
}

fn shift_op(shift: Shift) -> ShiftOp {
    match shift {
        Shift::Left => ShiftOp::Left,
        Shift::LogicalRight => ShiftOp::LogicalRight,
        Shift::ArithmeticRight => ShiftOp::ArithmeticRight,
        Shift::RotateRight => ShiftOp::RotateRight,
    }
}

/// x86 の命令の即値にできる値。64 ビットの演算では、32 ビットから符号拡張される
fn immediate(sf: bool, operand: Operand) -> Option<i32> {
    match operand {
        Operand::Immediate(value) if !sf => Some(value as u32 as i32),
        Operand::Immediate(value) => i32::try_from(value as i64).ok(),
        Operand::Shifted { .. } | Operand::Extended { .. } => None,
    }
}

/// `rd = rn op operand` の形の演算
struct Binary {
    sf: bool,
    op: AluOp,
    rd: Reg,
    rn: Reg,
    operand: Operand,
    /// `operand` を反転する
    invert: bool,
}

impl Assembler {
    /// 0 ビットなら何もしない。x86 の回数 0 は、別の意味になる
    pub(super) fn shift_by(&mut self, width: Width, op: ShiftOp, dst: Gpr, count: u8) {
        if count > 0 {
            self.emit(Inst::Shift {
                width,
                op,
                dst,
                count,
            });
        }
    }

    pub(super) fn alu_width(&mut self, width: Width, op: AluOp, dst: Gpr, src: Gpr) {
        self.emit(Inst::Alu {
            width,
            op,
            dst,
            src,
        });
    }

    fn alu_width_immediate(&mut self, width: Width, op: AluOp, dst: Gpr, imm: i32) {
        self.emit(Inst::AluImmediate {
            width,
            op,
            dst,
            imm,
        });
    }

    pub(super) fn unary(&mut self, width: Width, op: UnaryOp, reg: Gpr) {
        self.emit(Inst::Unary { width, op, reg });
    }

    /// `reg` の下位を、その場で 64 ビットに広げる。
    pub(super) fn extend(&mut self, reg: Gpr, extend: GuestExtend) {
        let size = match extend.size {
            0 => Size::B1,
            1 => Size::B2,
            2 => Size::B4,
            _ => return,
        };
        self.emit(if size == Size::B4 && !extend.signed {
            Inst::Move {
                width: Width::W32,
                dst: reg,
                src: reg,
            }
        } else {
            Inst::ExtendRegister {
                size,
                extend: if extend.signed {
                    Extend::Sign64
                } else {
                    Extend::Zero
                },
                dst: reg,
                src: reg,
            }
        });
    }
}

impl Builder {
    pub(super) fn data(&mut self, data: Data) {
        match data {
            Data::AddSub {
                sf,
                sub,
                set_flags,
                rd,
                rn,
                operand,
            } => {
                let (op, kind) = if sub {
                    (AluOp::Sub, Kind::Sub)
                } else {
                    (AluOp::Add, Kind::Add)
                };
                self.binary(&Binary {
                    sf,
                    op,
                    rd,
                    rn,
                    operand,
                    invert: false,
                });
                if set_flags {
                    self.set_flags(kind);
                }
            }
            Data::Logic {
                sf,
                op,
                invert,
                set_flags,
                rd,
                rn,
                operand,
            } => {
                let op = match op {
                    LogicOp::And => AluOp::And,
                    LogicOp::Or => AluOp::Or,
                    LogicOp::Xor => AluOp::Xor,
                };
                if op == AluOp::Or && rn == Reg::Zr {
                    return self.move_operand(sf, rd, operand, invert); // MOV、MVN
                }
                self.binary(&Binary {
                    sf,
                    op,
                    rd,
                    rn,
                    operand,
                    invert,
                });
                if set_flags {
                    self.set_flags(Kind::Logic);
                }
            }
            Data::Move { rd, value } => self.constant(rd, value),
            Data::MoveKeep {
                sf,
                rd,
                value,
                shift,
            } => {
                self.read(Rax, rd);
                self.asm.set(Rcx, !(0xffff << shift));
                self.asm.alu(AluOp::And, Rax, Rcx);
                self.asm.set(Rcx, u64::from(value) << shift);
                self.asm.alu(AluOp::Or, Rax, Rcx);
                self.write_width(width(sf), rd, Rax);
            }
            Data::Bitfield {
                sf,
                op,
                rd,
                rn,
                rotate,
                last,
            } => self.bitfield(sf, op, (rd, rn), rotate, last),
            Data::Extract {
                sf,
                rd,
                rn,
                rm,
                lsb,
            } => {
                self.read(Rax, rm);
                if lsb > 0 {
                    let high = self.held(Rcx, rn);
                    self.asm.emit(Inst::ShiftRightDouble {
                        width: width(sf),
                        dst: Rax,
                        high,
                        count: lsb,
                    });
                }
                self.write_width(width(sf), rd, Rax);
            }
            Data::AddSubCarry {
                sf,
                sub,
                set_flags,
                rd,
                rn,
                rm,
            } => {
                self.read(Rax, rn);
                let right = self.held(Rcx, rm);
                self.carry_in(sub);
                let (op, kind) = if sub {
                    (AluOp::Sbb, Kind::Sub)
                } else {
                    (AluOp::Adc, Kind::Add)
                };
                self.asm.alu_width(width(sf), op, Rax, right);
                self.write_width(width(sf), rd, Rax);
                if set_flags {
                    self.set_flags(kind);
                }
            }
            Data::CompareIf {
                sf,
                sub,
                condition,
                otherwise,
                rn,
                operand,
            } => self.set_flags_if(condition, otherwise, |builder| {
                builder.read(Rax, rn);
                let right = builder.operand(sf, operand, false);
                let op = if sub { AluOp::Cmp } else { AluOp::Add };
                builder.asm.alu_width(width(sf), op, Rax, right);
                if !sub {
                    builder.asm.emit(Inst::ComplementCarry);
                }
            }),
            Data::Select {
                sf,
                condition,
                invert,
                increment,
                rd,
                rn,
                rm,
            } => {
                let holds = self.held(Rsi, rn);
                self.read(Rdi, rm);
                // どれも、保留したフラグを変えない
                if invert {
                    self.asm.unary(width(sf), UnaryOp::Not, Rdi);
                }
                if increment {
                    self.asm.emit(Inst::Address {
                        dst: Rdi,
                        mem: pointed(Rdi, 1),
                    });
                }
                match self.test(condition) {
                    Test::If(cond) => self.asm.emit(Inst::MoveIf {
                        width: width(sf),
                        cond,
                        dst: Rdi,
                        src: holds,
                    }),
                    Test::Always => self.asm.copy(Rdi, holds),
                    Test::Never => {}
                }
                self.write_width(width(sf), rd, Rdi);
            }
            Data::Unary { sf, op, rd, rn } => {
                self.read(Rax, rn);
                self.bits(sf, op);
                self.write_width(width(sf), rd, Rax);
            }
            Data::Divide {
                sf,
                signed,
                rd,
                rn,
                rm,
            } => {
                self.read(Rax, rn);
                self.read(Rcx, rm);
                self.divide(width(sf), signed);
                self.write_width(width(sf), rd, Rax);
            }
            Data::ShiftBy {
                sf,
                shift,
                rd,
                rn,
                rm,
            } => {
                self.read(Rax, rn);
                self.read(Rcx, rm);
                // CL も、レジスタのビット数で割った余りだけずらす
                self.asm.emit(Inst::ShiftByCl {
                    width: width(sf),
                    op: shift_op(shift),
                    dst: Rax,
                });
                self.write_width(width(sf), rd, Rax);
            }
            Data::Multiply {
                sf,
                sub,
                rd,
                rn,
                rm,
                ra,
            } => {
                self.read(Rax, rn);
                let right = self.held(Rcx, rm);
                self.accumulate(sf, sub, right, rd, ra);
            }
            Data::MultiplyLong {
                signed,
                sub,
                rd,
                rn,
                rm,
                ra,
            } => {
                let word = GuestExtend { signed, size: 2 };
                self.read(Rax, rn);
                self.read(Rcx, rm);
                self.asm.extend(Rax, word);
                self.asm.extend(Rcx, word);
                self.accumulate(true, sub, Rcx, rd, ra);
            }
            Data::MultiplyHigh { signed, rd, rn, rm } => {
                self.read(Rax, rn);
                let operand = self.held(Rcx, rm);
                self.asm.emit(Inst::Wide {
                    width: Width::W64,
                    op: if signed { WideOp::Imul } else { WideOp::Mul },
                    operand,
                });
                self.write(rd, Rdx);
            }
            Data::Crc32 {
                castagnoli,
                size,
                rd,
                rn,
                rm,
            } => {
                self.read(Rax, rn);
                self.asm.extend(
                    Rax,
                    GuestExtend {
                        signed: false,
                        size: 2,
                    },
                );
                self.read(Rcx, rm);
                self.asm.extend(
                    Rcx,
                    GuestExtend {
                        signed: false,
                        size,
                    },
                );
                self.asm.alu(AluOp::Xor, Rax, Rcx);
                self.crc32(castagnoli, 8 << size);
                self.write(rd, Rsi);
            }
        }
    }

    /// `operand` の値を持つレジスタ。RCX か、固定したレジスタで、読むだけにする
    fn operand(&mut self, sf: bool, operand: Operand, invert: bool) -> Gpr {
        match operand {
            Operand::Shifted { rm, amount: 0, .. } if !invert => return self.held(Rcx, rm),
            Operand::Immediate(value) => self.asm.set(Rcx, value),
            Operand::Shifted { rm, shift, amount } => {
                self.read(Rcx, rm);
                self.asm.shift_by(width(sf), shift_op(shift), Rcx, amount);
            }
            Operand::Extended { rm, extend, amount } => {
                self.read(Rcx, rm);
                self.asm.extend(Rcx, extend);
                self.asm.shift_by(Width::W64, ShiftOp::Left, Rcx, amount);
            }
        }
        if invert {
            self.asm.unary(width(sf), UnaryOp::Not, Rcx);
        }
        Rcx
    }

    fn move_operand(&mut self, sf: bool, rd: Reg, operand: Operand, invert: bool) {
        let value = self.operand(sf, operand, invert);
        let result = self.result(Rcx, rd);
        if result != value || !sf {
            self.asm.emit(Inst::Move {
                width: width(sf),
                dst: result,
                src: value,
            });
        }
        self.write(rd, result);
    }

    fn binary(&mut self, binary: &Binary) {
        let Binary {
            sf,
            op,
            rd,
            rn,
            operand,
            invert,
        } = *binary;
        let width = width(sf);
        let imm = immediate(sf, operand).filter(|_| !invert);
        let right = match imm {
            Some(_) => Rcx, // 使わない
            None => self.operand(sf, operand, invert),
        };
        let left = self.held(Rax, rn);
        // CMP、TST。書く先がなければ、左を写さない
        match (rd, op, imm) {
            (Reg::Zr, AluOp::Sub, Some(imm)) => {
                return self.asm.alu_width_immediate(width, AluOp::Cmp, left, imm);
            }
            (Reg::Zr, AluOp::Sub, None) => {
                return self.asm.alu_width(width, AluOp::Cmp, left, right);
            }
            (Reg::Zr, AluOp::And, Some(imm)) => {
                return self.asm.emit(Inst::TestImmediate {
                    width,
                    reg: left,
                    imm,
                });
            }
            (Reg::Zr, AluOp::And, None) => {
                return self.asm.emit(Inst::Test {
                    width,
                    a: left,
                    b: right,
                });
            }
            _ => {}
        }
        let mut result = self.result(Rax, rd);
        if imm.is_none() && result == right && result != left {
            result = Rax; // rd が右のオペランドなので、左を写すと壊れる
        }
        if result != left {
            self.asm.copy(result, left);
        }
        match imm {
            Some(imm) => self.asm.alu_width_immediate(width, op, result, imm),
            None => self.asm.alu_width(width, op, result, right),
        }
        self.write(rd, result); // 32 ビットの演算は、上位を 0 にする
    }

    /// 取り出すビットを、左にずらして一番上に寄せ、右にずらして置く所まで下ろす。
    fn bitfield(&mut self, sf: bool, op: BitfieldOp, (rd, rn): (Reg, Reg), rotate: u8, last: u8) {
        let bits = width_bits(sf);
        let width = width(sf);
        let up = bits - 1 - last;
        // 取り出す数と、置く位置
        let (count, at) = if last >= rotate {
            (last - rotate + 1, 0)
        } else {
            (last + 1, bits - rotate)
        };
        let down = bits - count - at;
        self.read(Rax, rn);
        self.asm.shift_by(width, ShiftOp::Left, Rax, up);
        let right = match op {
            BitfieldOp::Signed => ShiftOp::ArithmeticRight,
            BitfieldOp::Insert | BitfieldOp::Unsigned => ShiftOp::LogicalRight,
        };
        self.asm.shift_by(width, right, Rax, down);
        if op == BitfieldOp::Insert {
            let mask = u64::MAX >> (64 - count) << at;
            self.read(Rcx, rd);
            self.asm.set(Rdx, !mask);
            self.asm.alu(AluOp::And, Rcx, Rdx);
            self.asm.alu(AluOp::Or, Rax, Rcx);
        }
        self.write_width(width, rd, Rax);
    }

    /// RAX のビットを数えるか、並べ替える。
    fn bits(&mut self, sf: bool, op: Bits) {
        let width = width(sf);
        match op {
            Bits::ReverseBits => {
                self.swap_bits(sf, 1, 0x5555_5555_5555_5555);
                self.swap_bits(sf, 2, 0x3333_3333_3333_3333);
                self.swap_bits(sf, 4, 0x0f0f_0f0f_0f0f_0f0f);
                self.asm.emit(Inst::ReverseBytes { width, reg: Rax });
            }
            Bits::ReverseBytes { size: 1 } => self.swap_bits(sf, 8, 0x00ff_00ff_00ff_00ff),
            Bits::ReverseBytes { size } => {
                self.asm.emit(Inst::ReverseBytes { width, reg: Rax });
                if sf && size == 2 {
                    self.asm.shift_by(width, ShiftOp::RotateRight, Rax, 32);
                }
            }
            Bits::LeadingZeros => self.leading_zeros(sf),
            Bits::LeadingSigns => {
                // 符号と違うビットを 1 にし、符号ビットを追い出す。残りの一番下は、全て同じときの番人
                self.asm.copy(Rcx, Rax);
                let sign = width_bits(sf) - 1;
                self.asm
                    .shift_by(width, ShiftOp::ArithmeticRight, Rcx, sign);
                self.asm.alu_width(width, AluOp::Xor, Rax, Rcx);
                self.asm.shift_by(width, ShiftOp::Left, Rax, 1);
                self.asm.alu_width_immediate(width, AluOp::Or, Rax, 1);
                self.leading_zeros(sf);
            }
        }
    }

    /// RAX の、`mask` のビットと、その `count` だけ上のビットを入れ替える。
    pub(super) fn swap_bits(&mut self, sf: bool, count: u8, mask: u64) {
        let width = width(sf);
        self.asm.set(Rdx, mask);
        self.asm.copy(Rcx, Rax);
        self.asm.shift_by(width, ShiftOp::LogicalRight, Rcx, count);
        self.asm.alu_width(width, AluOp::And, Rcx, Rdx);
        self.asm.alu_width(width, AluOp::And, Rax, Rdx);
        self.asm.shift_by(width, ShiftOp::Left, Rax, count);
        self.asm.alu_width(width, AluOp::Or, Rax, Rcx);
    }

    /// LZCNT のない CPU でも動くように、BSR を使う。0 のときは、代わりの値から同じ計算で幅になる。
    fn leading_zeros(&mut self, sf: bool) {
        let bits = u64::from(width_bits(sf));
        self.asm.set(Rdx, 2 * bits - 1);
        self.asm.copy(Rcx, Rdx); // 0 のとき、BSR は RCX の前の値を残しうる
        self.asm.emit(Inst::HighestBit {
            width: width(sf),
            dst: Rcx,
            src: Rax,
        });
        self.asm.emit(Inst::MoveIf {
            width: Width::W64,
            cond: Cond::Equal,
            dst: Rcx,
            src: Rdx,
        });
        self.asm
            .alu_immediate_32(AluOp::Xor, Rcx, i32::from(width_bits(sf)) - 1);
        self.asm.copy(Rax, Rcx);
    }

    /// RAX = RAX ÷ RCX。x86 で例外になる 0 と、符号付きの -1 での除算を分ける。
    fn divide(&mut self, width: Width, signed: bool) {
        self.asm.emit(Inst::Test {
            width,
            a: Rcx,
            b: Rcx,
        });
        let zero = self.asm.jump_if(Cond::Equal);
        let mut done = Vec::with_capacity(2);
        let mut minus_one = None;
        let op = if signed {
            self.asm.alu_width_immediate(width, AluOp::Cmp, Rcx, -1);
            minus_one = Some(self.asm.jump_if(Cond::Equal));
            self.asm.emit(Inst::SignOfRax { width });
            WideOp::Idiv
        } else {
            self.asm.set(Rdx, 0);
            WideOp::Div
        };
        self.asm.emit(Inst::Wide {
            width,
            op,
            operand: Rcx,
        });
        done.push(self.asm.jump());
        if let Some(minus_one) = minus_one {
            self.asm.patch_here(minus_one);
            self.asm.unary(width, UnaryOp::Neg, Rax);
            done.push(self.asm.jump());
        }
        self.asm.patch_here(zero);
        self.asm.set(Rax, 0);
        for jump in done {
            self.asm.patch_here(jump);
        }
    }

    /// `rd = ra ± RAX * right`
    fn accumulate(&mut self, sf: bool, sub: bool, right: Gpr, rd: Reg, ra: Reg) {
        let width = width(sf);
        self.asm.emit(Inst::Multiply {
            width,
            dst: Rax,
            src: right,
        });
        if ra == Reg::Zr && !sub {
            return self.write_width(width, rd, Rax); // MUL
        }
        self.read(Rcx, ra);
        let op = if sub { AluOp::Sub } else { AluOp::Add };
        self.asm.alu_width(width, op, Rcx, Rax);
        self.write_width(width, rd, Rcx);
    }

    /// RAX の下位 `bits` ビットを 1 ビットずつ割った余りと、残りの上位を足して、RSI に入れる。RCX、RDX、RDI も使う。
    ///
    /// 余りは、立っているビットごとに決まる値の XOR になる。値を先に求めておくと、1 ビットごとの計算が前の結果を待たない。
    fn crc32(&mut self, castagnoli: bool, bits: u32) {
        let polynomial: u32 = if castagnoli { 0x82f6_3b78 } else { 0xedb8_8320 };
        // 一番下のビットから順に並べる。後のビットほど、割られる回数が少ない
        let mut remainders: Vec<u32> = std::iter::successors(Some(polynomial), |last| {
            Some(last >> 1 ^ if last & 1 == 1 { polynomial } else { 0 })
        })
        .take(bits as usize)
        .collect();
        remainders.reverse();
        let width = width(bits == 64);
        // 前の値を待たせないように、順に使う
        let masks = [Rcx, Rdx, Rdi];
        for mask in masks {
            self.asm.set(mask, 0);
        }
        self.asm.set(Rsi, 0);
        if bits < 32 {
            self.asm.copy(Rsi, Rax);
            self.asm
                .shift_by(Width::W32, ShiftOp::LogicalRight, Rsi, bits as u8);
        }
        for (remainder, mask) in remainders.into_iter().zip(masks.into_iter().cycle()) {
            self.asm.shift_by(width, ShiftOp::LogicalRight, Rax, 1);
            self.asm.alu_width(Width::W32, AluOp::Sbb, mask, mask);
            self.asm
                .alu_width_immediate(Width::W32, AluOp::And, mask, remainder as i32);
            self.asm.alu_width(Width::W32, AluOp::Xor, Rsi, mask);
        }
    }
}
