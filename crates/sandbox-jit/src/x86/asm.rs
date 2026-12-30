//! 符号化。変換器と共通コードが使う。

use super::*;

/// 機械語を作る。
///
/// [`Inst`] の条件を外れた命令を渡すと panic する。値がゲストの命令から決まる所では、先に範囲を確かめる。
#[derive(Debug, Default)]
pub struct Assembler {
    code: Vec<u8>,
}

/// ModRM の reg の欄
enum Field {
    Reg(Gpr),
    /// レジスタの下位 8 ビット
    Byte(Gpr),
    /// 命令の種類
    Digit(u8),
    Xmm(Xmm),
}

/// ModRM の rm の欄
enum Rm {
    Reg(Gpr),
    /// レジスタの下位 8 ビット
    Byte(Gpr),
    Xmm(Xmm),
    Mem(Mem),
}

fn number(reg: Gpr) -> u8 {
    match reg {
        Gpr::Rax => 0,
        Gpr::Rcx => 1,
        Gpr::Rdx => 2,
        Gpr::Rbx => 3,
        Gpr::Rsp => 4,
        Gpr::Rbp => 5,
        Gpr::Rsi => 6,
        Gpr::Rdi => 7,
        Gpr::R8 => 8,
        Gpr::R9 => 9,
        Gpr::R10 => 10,
        Gpr::R11 => 11,
        Gpr::R12 => 12,
        Gpr::R13 => 13,
        Gpr::R14 => 14,
        Gpr::R15 => 15,
    }
}

fn xmm(reg: Xmm) -> u8 {
    match reg {
        Xmm::Xmm0 => 0,
        Xmm::Xmm1 => 1,
        Xmm::Xmm2 => 2,
    }
}

/// スカラーの演算の接頭辞
fn scalar(precision: Precision) -> u8 {
    match precision {
        Precision::Single => 0xf3,
        Precision::Double => 0xf2,
    }
}

fn condition(cond: Cond) -> u8 {
    match cond {
        Cond::Overflow => 0x0,
        Cond::NotOverflow => 0x1,
        Cond::Below => 0x2,
        Cond::AboveOrEqual => 0x3,
        Cond::Equal => 0x4,
        Cond::NotEqual => 0x5,
        Cond::BelowOrEqual => 0x6,
        Cond::Above => 0x7,
        Cond::Sign => 0x8,
        Cond::NotSign => 0x9,
        Cond::Parity => 0xa,
        Cond::NotParity => 0xb,
        Cond::Less => 0xc,
        Cond::GreaterOrEqual => 0xd,
        Cond::LessOrEqual => 0xe,
        Cond::Greater => 0xf,
    }
}

fn alu(op: AluOp) -> u8 {
    match op {
        AluOp::Add => 0,
        AluOp::Or => 1,
        AluOp::Adc => 2,
        AluOp::Sbb => 3,
        AluOp::And => 4,
        AluOp::Sub => 5,
        AluOp::Xor => 6,
        AluOp::Cmp => 7,
    }
}

fn shift(op: ShiftOp) -> u8 {
    match op {
        ShiftOp::RotateLeft => 0,
        ShiftOp::RotateRight => 1,
        ShiftOp::Left => 4,
        ShiftOp::LogicalRight => 5,
        ShiftOp::ArithmeticRight => 7,
    }
}

fn check_count(width: Width, count: u8) {
    let bits = match width {
        Width::W32 => 32,
        Width::W64 => 64,
    };
    assert!(
        (1..bits).contains(&count),
        "{bits} ビットの値を {count} ビットずらす"
    );
}

impl Assembler {
    /// 次の命令の位置
    pub fn position(&self) -> usize {
        self.code.len()
    }

    pub fn finish(self) -> Vec<u8> {
        self.code
    }

    /// 飛び先が後で決まる JMP と、その直後への投機実行を止める INT3。
    /// [`Assembler::patch`] と [`crate::block::StubRef`] に渡す位置を返す
    pub fn jump(&mut self) -> usize {
        self.emit(Inst::Jump { relative: 0 });
        let at = self.position() - 4;
        self.emit(Inst::Breakpoint);
        at
    }

    /// 間接分岐か RET と、その直後への投機実行を止める INT3
    pub fn jump_indirect(&mut self, inst: Inst) {
        self.emit(inst);
        self.emit(Inst::Breakpoint);
    }

    /// 飛び先が後で決まる Jcc
    pub fn jump_if(&mut self, cond: Cond) -> usize {
        self.emit(Inst::JumpIf { cond, relative: 0 });
        self.position() - 4
    }

    /// 後で決まる機械語の番地を `dst` に入れる
    pub fn code_address(&mut self, dst: Gpr) -> usize {
        self.emit(Inst::CodeAddress { dst, relative: 0 });
        self.position() - 4
    }

    /// `at` にある距離を、位置 `target` を指す値にする
    pub fn patch(&mut self, at: usize, target: usize) {
        let relative = i32::try_from(target as i64 - (at as i64 + 4)).expect("飛び先が遠すぎる");
        self.code[at..at + 4].copy_from_slice(&relative.to_le_bytes());
    }

    pub fn emit(&mut self, inst: Inst) {
        use Width::{W32, W64};
        match inst {
            Inst::Move { width, dst, src } => {
                self.op(width, &[0x89], Field::Reg(src), Rm::Reg(dst));
            }
            Inst::MoveImmediate { dst, value } => self.move_immediate(dst, value),
            Inst::Load {
                size,
                extend,
                dst,
                mem,
            } => {
                let (width, opcode): (_, &[u8]) = match (extend, size) {
                    (Extend::Zero, Size::B4) => (W32, &[0x8b]),
                    (Extend::Zero, Size::B8) => (W64, &[0x8b]),
                    _ => extending(size, extend),
                };
                self.op(width, opcode, Field::Reg(dst), Rm::Mem(mem));
            }
            Inst::ExtendRegister {
                size,
                extend,
                dst,
                src,
            } => {
                let (width, opcode) = extending(size, extend);
                let rm = if size == Size::B1 {
                    Rm::Byte(src)
                } else {
                    Rm::Reg(src)
                };
                self.op(width, opcode, Field::Reg(dst), rm);
            }
            Inst::Store { size, mem, src } => match size {
                Size::B1 => self.op(W32, &[0x88], Field::Byte(src), Rm::Mem(mem)),
                Size::B2 => {
                    self.code.push(0x66);
                    self.op(W32, &[0x89], Field::Reg(src), Rm::Mem(mem));
                }
                Size::B4 => self.op(W32, &[0x89], Field::Reg(src), Rm::Mem(mem)),
                Size::B8 => self.op(W64, &[0x89], Field::Reg(src), Rm::Mem(mem)),
            },
            Inst::Address { dst, mem } => self.op(W64, &[0x8d], Field::Reg(dst), Rm::Mem(mem)),
            Inst::CodeAddress { dst, relative } => {
                self.rex(W64, number(dst), 0, 0, false);
                self.code.extend([0x8d, (number(dst) & 7) << 3 | 5]);
                self.imm32(relative);
            }

            Inst::Alu {
                width,
                op,
                dst,
                src,
            } => self.op(width, &[alu(op) << 3 | 1], Field::Reg(src), Rm::Reg(dst)),
            Inst::AluImmediate {
                width,
                op,
                dst,
                imm,
            } => {
                let digit = Field::Digit(alu(op));
                if let Ok(imm) = i8::try_from(imm) {
                    self.op(width, &[0x83], digit, Rm::Reg(dst));
                    self.imm8(imm);
                } else {
                    self.op(width, &[0x81], digit, Rm::Reg(dst));
                    self.imm32(imm);
                }
            }
            Inst::CompareMemory { reg, mem } => {
                self.op(W64, &[0x3b], Field::Reg(reg), Rm::Mem(mem));
            }
            Inst::Test { width, a, b } => self.op(width, &[0x85], Field::Reg(b), Rm::Reg(a)),
            Inst::TestImmediate { width, reg, imm } => {
                self.op(width, &[0xf7], Field::Digit(0), Rm::Reg(reg));
                self.imm32(imm);
            }
            Inst::Shift {
                width,
                op,
                dst,
                count,
            } => {
                check_count(width, count);
                self.op(width, &[0xc1], Field::Digit(shift(op)), Rm::Reg(dst));
                self.code.push(count);
            }
            Inst::ShiftByCl { width, op, dst } => {
                self.op(width, &[0xd3], Field::Digit(shift(op)), Rm::Reg(dst));
            }
            Inst::ShiftRightDouble {
                width,
                dst,
                high,
                count,
            } => {
                check_count(width, count);
                self.op(width, &[0x0f, 0xac], Field::Reg(high), Rm::Reg(dst));
                self.code.push(count);
            }
            Inst::Unary { width, op, reg } => {
                let digit = match op {
                    UnaryOp::Not => 2,
                    UnaryOp::Neg => 3,
                };
                self.op(width, &[0xf7], Field::Digit(digit), Rm::Reg(reg));
            }
            Inst::Wide { width, op, operand } => {
                let digit = match op {
                    WideOp::Mul => 4,
                    WideOp::Imul => 5,
                    WideOp::Div => 6,
                    WideOp::Idiv => 7,
                };
                self.op(width, &[0xf7], Field::Digit(digit), Rm::Reg(operand));
            }
            Inst::Multiply { width, dst, src } => {
                self.op(width, &[0x0f, 0xaf], Field::Reg(dst), Rm::Reg(src));
            }
            Inst::SignOfRax { width } => {
                self.rex(width, 0, 0, 0, false);
                self.code.push(0x99);
            }
            Inst::ReverseBytes { width, reg } => {
                self.rex(width, 0, 0, number(reg), false);
                self.code.extend([0x0f, 0xc8 | number(reg) & 7]);
            }
            Inst::HighestBit { width, dst, src } => {
                self.op(width, &[0x0f, 0xbd], Field::Reg(dst), Rm::Reg(src));
            }

            Inst::MoveIf {
                width,
                cond,
                dst,
                src,
            } => {
                let opcode = [0x0f, 0x40 | condition(cond)];
                self.op(width, &opcode, Field::Reg(dst), Rm::Reg(src));
            }
            Inst::SetIf { cond, dst } => {
                let opcode = [0x0f, 0x90 | condition(cond)];
                self.op(W32, &opcode, Field::Digit(0), Rm::Byte(dst));
            }
            Inst::BitTest { reg, bit } => {
                assert!(bit < 64, "64 ビットの値のビット {bit}");
                self.op(W64, &[0x0f, 0xba], Field::Digit(4), Rm::Reg(reg));
                self.code.push(bit);
            }
            Inst::ComplementCarry => self.code.push(0xf5),
            Inst::FlagsToAh => self.code.push(0x9f),
            Inst::AhToFlags => self.code.push(0x9e),
            Inst::AddAl { imm } => {
                self.code.push(0x04);
                self.imm8(imm);
            }

            Inst::GprToXmm { width, dst, src } => {
                self.code.push(0x66);
                self.op(width, &[0x0f, 0x6e], Field::Xmm(dst), Rm::Reg(src));
            }
            Inst::XmmToGpr { width, dst, src } => {
                self.code.push(0x66);
                self.op(width, &[0x0f, 0x7e], Field::Xmm(src), Rm::Reg(dst));
            }
            Inst::ClearXmm { reg } => {
                self.op(W32, &[0x0f, 0x57], Field::Xmm(reg), Rm::Xmm(reg));
            }
            Inst::Float {
                precision,
                op,
                dst,
                src,
            } => {
                let opcode = match op {
                    FloatOp::Sqrt => 0x51,
                    FloatOp::Add => 0x58,
                    FloatOp::Mul => 0x59,
                    FloatOp::Sub => 0x5c,
                    FloatOp::Div => 0x5e,
                };
                self.code.push(scalar(precision));
                self.op(W32, &[0x0f, opcode], Field::Xmm(dst), Rm::Xmm(src));
            }
            Inst::MultiplyAdd {
                precision,
                negate_product,
                negate_addend,
                dst,
                a,
                b,
            } => {
                let opcode = match (negate_product, negate_addend) {
                    (false, false) => 0xb9,
                    (false, true) => 0xbb,
                    (true, false) => 0xbd,
                    (true, true) => 0xbf,
                };
                self.vex(2, precision == Precision::Double, a);
                self.code.push(opcode);
                self.code.push(0b11 << 6 | xmm(dst) << 3 | xmm(b));
            }
            Inst::CompareFloat {
                precision,
                signal,
                a,
                b,
            } => {
                if precision == Precision::Double {
                    self.code.push(0x66);
                }
                let opcode = if signal { 0x2f } else { 0x2e };
                self.op(W32, &[0x0f, opcode], Field::Xmm(a), Rm::Xmm(b));
            }
            Inst::ConvertFloat { from, dst, src } => {
                self.code.push(scalar(from));
                self.op(W32, &[0x0f, 0x5a], Field::Xmm(dst), Rm::Xmm(src));
            }
            Inst::RoundFloat {
                precision,
                to,
                inexact,
                dst,
                src,
            } => {
                let opcode = match precision {
                    Precision::Single => 0x0a,
                    Precision::Double => 0x0b,
                };
                let mode = match to {
                    RoundTo::Nearest => 0,
                    RoundTo::Down => 1,
                    RoundTo::Up => 2,
                    RoundTo::Zero => 3,
                    RoundTo::Current => 4,
                };
                self.code.push(0x66);
                let opcode = [0x0f, 0x3a, opcode];
                self.op(W32, &opcode, Field::Xmm(dst), Rm::Xmm(src));
                self.code.push(mode | if inexact { 0 } else { 8 });
            }
            Inst::DoubleToInteger { width, dst, src } => {
                self.code.push(0xf2);
                self.op(width, &[0x0f, 0x2c], Field::Reg(dst), Rm::Xmm(src));
            }
            Inst::IntegerToFloat {
                precision,
                dst,
                src,
            } => {
                self.code.push(scalar(precision));
                self.op(W64, &[0x0f, 0x2a], Field::Xmm(dst), Rm::Reg(src));
            }
            Inst::HalfToSingle { dst, src } => {
                self.vex(2, false, Xmm::Xmm0);
                self.code.push(0x13);
                self.code.push(0b11 << 6 | xmm(dst) << 3 | xmm(src));
            }
            Inst::SingleToHalf { dst, src } => {
                self.vex(3, false, Xmm::Xmm0);
                self.code.push(0x1d);
                self.code.push(0b11 << 6 | xmm(src) << 3 | xmm(dst));
                self.code.push(4); // MXCSR の丸め
            }
            Inst::Shuffle { op, dst, src } => {
                let opcode: &[u8] = match op {
                    ShuffleOp::InterleaveBytes => &[0x0f, 0x60],
                    ShuffleOp::InterleaveWords => &[0x0f, 0x61],
                    ShuffleOp::InterleaveDoublewords => &[0x0f, 0x62],
                    ShuffleOp::JoinLow => &[0x0f, 0x6c],
                    ShuffleOp::JoinHigh => &[0x0f, 0x6d],
                    ShuffleOp::Bytes => &[0x0f, 0x38, 0x00],
                };
                self.code.push(0x66);
                self.op(W32, opcode, Field::Xmm(dst), Rm::Xmm(src));
            }
            Inst::Packed { op, lane, dst, src } => {
                self.code.push(0x66);
                self.op(W32, packed(op, lane), Field::Xmm(dst), Rm::Xmm(src));
            }
            Inst::WidenPacked {
                signed,
                from,
                dst,
                src,
            } => {
                let opcode = match (signed, from) {
                    (true, Lane::Byte) => 0x20,
                    (true, Lane::Word) => 0x23,
                    (false, Lane::Byte) => 0x30,
                    (false, Lane::Word) => 0x33,
                    (_, Lane::Doubleword) => panic!("4 バイトの要素は広げられない"),
                };
                self.code.push(0x66);
                let opcode = [0x0f, 0x38, opcode];
                self.op(W32, &opcode, Field::Xmm(dst), Rm::Xmm(src));
            }
            Inst::Aes { op, dst, src } => {
                let opcode = match op {
                    AesOp::Encrypt => 0xdc,
                    AesOp::EncryptLast => 0xdd,
                    AesOp::DecryptLast => 0xdf,
                    AesOp::InverseMix => 0xdb,
                };
                self.code.push(0x66);
                let opcode = [0x0f, 0x38, opcode];
                self.op(W32, &opcode, Field::Xmm(dst), Rm::Xmm(src));
            }
            Inst::CarrylessMultiply { dst, src } => {
                self.code.push(0x66);
                self.op(W32, &[0x0f, 0x3a, 0x44], Field::Xmm(dst), Rm::Xmm(src));
                self.code.push(0); // どちらも下位の半分
            }
            Inst::Sha256 { op, dst, src } => {
                let opcode = match op {
                    Sha256Op::Rounds => 0xcb,
                    Sha256Op::Start => 0xcc,
                    Sha256Op::Finish => 0xcd,
                };
                let opcode = [0x0f, 0x38, opcode];
                self.op(W32, &opcode, Field::Xmm(dst), Rm::Xmm(src));
            }
            Inst::StoreControl { mem } => {
                self.op(W32, &[0x0f, 0xae], Field::Digit(3), Rm::Mem(mem));
            }

            Inst::Jump { relative } => {
                self.code.push(0xe9);
                self.imm32(relative);
            }
            Inst::JumpIf { cond, relative } => {
                self.code.extend([0x0f, 0x80 | condition(cond)]);
                self.imm32(relative);
            }
            // 分岐は REX.W なしで 64 ビットになる
            Inst::JumpRegister { reg } => self.op(W32, &[0xff], Field::Digit(4), Rm::Reg(reg)),
            Inst::JumpMemory { mem } => self.op(W32, &[0xff], Field::Digit(4), Rm::Mem(mem)),
            Inst::Return => self.code.push(0xc3),
            Inst::Breakpoint => self.code.push(0xcc),
        }
    }

    fn move_immediate(&mut self, dst: Gpr, value: u64) {
        let register = 0xb8 | number(dst) & 7;
        if let Ok(value) = u32::try_from(value) {
            self.rex(Width::W32, 0, 0, number(dst), false);
            self.code.push(register);
            self.code.extend(value.to_le_bytes());
        } else if let Ok(value) = i32::try_from(value as i64) {
            self.op(Width::W64, &[0xc7], Field::Digit(0), Rm::Reg(dst));
            self.imm32(value);
        } else {
            self.rex(Width::W64, 0, 0, number(dst), false);
            self.code.push(register);
            self.code.extend(value.to_le_bytes());
        }
    }

    fn imm8(&mut self, value: i8) {
        self.code.extend(value.to_le_bytes());
    }

    fn imm32(&mut self, value: i32) {
        self.code.extend(value.to_le_bytes());
    }

    /// 要るときだけ REX を置く。`low_byte` は、番号 4〜7 を AH などではなく SPL などにする
    fn rex(&mut self, width: Width, reg: u8, index: u8, base: u8, low_byte: bool) {
        let w = u8::from(width == Width::W64);
        let rex = 0x40 | w << 3 | reg >> 3 << 2 | index >> 3 << 1 | base >> 3;
        if rex != 0x40 || low_byte {
            self.code.push(rex);
        }
    }

    /// 3 バイトの VEX (L は 0、接頭辞は 66)。`map` は 2 なら 0F38、3 なら 0F3A。`second` は、使わないなら XMM0
    fn vex(&mut self, map: u8, w: bool, second: Xmm) {
        // R、X、B と second は反転して入れる。どのレジスタも番号が 8 より小さい
        self.code.extend([0xc4, 0b111 << 5 | map]);
        self.code
            .push(u8::from(w) << 7 | (!xmm(second) & 0xf) << 3 | 1);
    }

    /// REX、命令、ModRM と番地を置く
    fn op(&mut self, width: Width, opcode: &[u8], field: Field, rm: Rm) {
        let ambiguous = |reg| (4..8).contains(&number(reg));
        let (reg, byte_field) = match field {
            Field::Reg(reg) => (number(reg), false),
            Field::Byte(reg) => (number(reg), ambiguous(reg)),
            Field::Digit(digit) => (digit, false),
            Field::Xmm(reg) => (xmm(reg), false),
        };
        let (index, base, byte_rm) = match rm {
            Rm::Reg(reg) => (0, number(reg), false),
            Rm::Byte(reg) => (0, number(reg), ambiguous(reg)),
            Rm::Xmm(reg) => (0, xmm(reg), false),
            Rm::Mem(mem) => {
                let index = mem.index.map_or(0, |(index, _)| number(index));
                (index, number(mem.base), false)
            }
        };
        self.rex(width, reg, index, base, byte_field || byte_rm);
        self.code.extend(opcode);
        let reg = (reg & 7) << 3;
        match rm {
            Rm::Reg(_) | Rm::Byte(_) | Rm::Xmm(_) => self.code.push(0b11 << 6 | reg | base & 7),
            Rm::Mem(mem) => self.address(reg, mem),
        }
    }

    /// `reg` を位置に合わせた ModRM と、SIB、変位を置く
    fn address(&mut self, reg: u8, mem: Mem) {
        let base = number(mem.base) & 7;
        let short = i8::try_from(mem.displacement);
        let mode = match short {
            Ok(0) if base != 5 => 0, // 番号 5 の変位なしは、別の意味になる
            Ok(_) => 1,
            Err(_) => 2,
        };
        let sib = match mem.index {
            Some((index, scale)) => {
                assert!(index != Gpr::Rsp, "RSP は index にできない");
                let scale = match scale {
                    Scale::One => 0,
                    Scale::Eight => 3,
                };
                Some(scale << 6 | (number(index) & 7) << 3 | base)
            }
            // 番号 4 は SIB があることを表すため、index なしの SIB で書く
            None if base == 4 => Some(4 << 3 | base),
            None => None,
        };
        self.code
            .push(mode << 6 | reg | if sib.is_some() { 4 } else { base });
        self.code.extend(sib);
        match (mode, short) {
            (0, _) => {}
            (_, Ok(displacement)) => self.imm8(displacement),
            (_, Err(_)) => self.imm32(mem.displacement),
        }
    }
}

fn packed(op: PackedOp, lane: Lane) -> &'static [u8] {
    use Lane::{Byte, Doubleword, Word};
    match (op, lane) {
        (PackedOp::Add, Byte) => &[0x0f, 0xfc],
        (PackedOp::Add, Word) => &[0x0f, 0xfd],
        (PackedOp::Add, Doubleword) => &[0x0f, 0xfe],
        (PackedOp::Subtract, Byte) => &[0x0f, 0xf8],
        (PackedOp::Subtract, Word) => &[0x0f, 0xf9],
        (PackedOp::Subtract, Doubleword) => &[0x0f, 0xfa],
        (PackedOp::Equal, Byte) => &[0x0f, 0x74],
        (PackedOp::Equal, Word) => &[0x0f, 0x75],
        (PackedOp::Equal, Doubleword) => &[0x0f, 0x76],
        (PackedOp::Greater, Byte) => &[0x0f, 0x64],
        (PackedOp::Greater, Word) => &[0x0f, 0x65],
        (PackedOp::Greater, Doubleword) => &[0x0f, 0x66],
        (PackedOp::MaximumSigned, Byte) => &[0x0f, 0x38, 0x3c],
        (PackedOp::MaximumSigned, Word) => &[0x0f, 0xee],
        (PackedOp::MaximumSigned, Doubleword) => &[0x0f, 0x38, 0x3d],
        (PackedOp::MinimumSigned, Byte) => &[0x0f, 0x38, 0x38],
        (PackedOp::MinimumSigned, Word) => &[0x0f, 0xea],
        (PackedOp::MinimumSigned, Doubleword) => &[0x0f, 0x38, 0x39],
        (PackedOp::MaximumUnsigned, Byte) => &[0x0f, 0xde],
        (PackedOp::MaximumUnsigned, Word) => &[0x0f, 0x38, 0x3e],
        (PackedOp::MaximumUnsigned, Doubleword) => &[0x0f, 0x38, 0x3f],
        (PackedOp::MinimumUnsigned, Byte) => &[0x0f, 0xda],
        (PackedOp::MinimumUnsigned, Word) => &[0x0f, 0x38, 0x3a],
        (PackedOp::MinimumUnsigned, Doubleword) => &[0x0f, 0x38, 0x3b],
        (PackedOp::Multiply, Word) => &[0x0f, 0xd5],
        (PackedOp::Multiply, Doubleword) => &[0x0f, 0x38, 0x40],
        (PackedOp::Multiply, Byte) => panic!("バイトの積を作る命令はない"),
    }
}

/// 広げながら読む命令の、幅と符号
fn extending(size: Size, extend: Extend) -> (Width, &'static [u8]) {
    match (extend, size) {
        (Extend::Zero, Size::B1) => (Width::W32, &[0x0f, 0xb6]),
        (Extend::Zero, Size::B2) => (Width::W32, &[0x0f, 0xb7]),
        (Extend::Sign32, Size::B1) => (Width::W32, &[0x0f, 0xbe]),
        (Extend::Sign32, Size::B2) => (Width::W32, &[0x0f, 0xbf]),
        (Extend::Sign64, Size::B1) => (Width::W64, &[0x0f, 0xbe]),
        (Extend::Sign64, Size::B2) => (Width::W64, &[0x0f, 0xbf]),
        (Extend::Sign64, Size::B4) => (Width::W64, &[0x63]),
        _ => panic!("{size:?} を {extend:?} で広げる命令はない"),
    }
}
