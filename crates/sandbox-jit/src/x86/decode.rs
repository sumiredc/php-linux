//! 復号。検証器が使う。
//!
//! [`super::asm`] が作るバイト列だけを受け付け、他は全て拒否する。同じ意味でも、余分な接頭辞、無視される
//! ビット、長い方の符号は拒否する。そのため、受け付けたバイト列は [`super::asm`] の結果と必ず一致する。
//! ただし、`asm` を呼んで比べてはならない (`asm` の誤りも受け付けてしまう)。

use super::*;

/// 復号した命令と、その位置
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub inst: Inst,
    pub start: usize,
    /// 次の命令の位置
    pub end: usize,
}

/// 命令の後に実行が進む先。位置はコードの外 (負の値も) を指しうる
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// 次の命令
    Next,
    /// 必ずこの位置へ飛ぶ。共通コードへの分岐 ([`crate::block::StubRef`]) は、飛び先を書き込む前なら 0 の
    /// 距離を持ち、次の命令を指す
    Jump(i64),
    /// この位置か、次の命令
    Branch(i64),
    /// レジスタかメモリにある番地。次の命令には進まない
    Indirect,
    /// どこへも進まない
    Stop,
}

impl Decoded {
    pub fn flow(&self) -> Flow {
        match self.inst {
            Inst::Jump { relative } => Flow::Jump(self.position(relative)),
            Inst::JumpIf { relative, .. } => Flow::Branch(self.position(relative)),
            Inst::JumpRegister { .. } | Inst::JumpMemory { .. } | Inst::Return => Flow::Indirect,
            Inst::Breakpoint => Flow::Stop,
            Inst::Move { .. }
            | Inst::MoveImmediate { .. }
            | Inst::Load { .. }
            | Inst::ExtendRegister { .. }
            | Inst::Store { .. }
            | Inst::Address { .. }
            | Inst::CodeAddress { .. }
            | Inst::Alu { .. }
            | Inst::AluImmediate { .. }
            | Inst::CompareMemory { .. }
            | Inst::Test { .. }
            | Inst::TestImmediate { .. }
            | Inst::Shift { .. }
            | Inst::ShiftByCl { .. }
            | Inst::ShiftRightDouble { .. }
            | Inst::Unary { .. }
            | Inst::Wide { .. }
            | Inst::Multiply { .. }
            | Inst::SignOfRax { .. }
            | Inst::ReverseBytes { .. }
            | Inst::HighestBit { .. }
            | Inst::MoveIf { .. }
            | Inst::SetIf { .. }
            | Inst::BitTest { .. }
            | Inst::ComplementCarry
            | Inst::FlagsToAh
            | Inst::AhToFlags
            | Inst::AddAl { .. }
            | Inst::GprToXmm { .. }
            | Inst::XmmToGpr { .. }
            | Inst::ClearXmm { .. }
            | Inst::Float { .. }
            | Inst::MultiplyAdd { .. }
            | Inst::CompareFloat { .. }
            | Inst::ConvertFloat { .. }
            | Inst::RoundFloat { .. }
            | Inst::DoubleToInteger { .. }
            | Inst::IntegerToFloat { .. }
            | Inst::HalfToSingle { .. }
            | Inst::SingleToHalf { .. }
            | Inst::Shuffle { .. }
            | Inst::Packed { .. }
            | Inst::WidenPacked { .. }
            | Inst::Aes { .. }
            | Inst::CarrylessMultiply { .. }
            | Inst::Sha256 { .. }
            | Inst::StoreControl { .. } => Flow::Next,
        }
    }

    /// [`Inst::CodeAddress`] が `dst` に入れる位置。コードの外 (負の値も) を指しうる
    pub fn code_address(&self) -> Option<i64> {
        match self.inst {
            Inst::CodeAddress { relative, .. } => Some(self.position(relative)),
            _ => None,
        }
    }

    fn position(&self, relative: i32) -> i64 {
        self.end as i64 + i64::from(relative)
    }
}

/// `code` の `start` から始まる命令を復号する。
///
/// None なら、途中で切れているか、変換器が作らない命令。
pub fn decode(code: &[u8], start: usize) -> Option<Decoded> {
    let mut decoder = Decoder {
        bytes: code.get(start..)?,
        rex: None,
        byte_register: None,
    };
    let inst = decoder.instruction()?;
    decoder.rex_is_needed().then_some(Decoded {
        inst,
        start,
        end: code.len() - decoder.bytes.len(),
    })
}

/// 符号の番号の順
const REGISTERS: [Gpr; 16] = [
    Gpr::Rax,
    Gpr::Rcx,
    Gpr::Rdx,
    Gpr::Rbx,
    Gpr::Rsp,
    Gpr::Rbp,
    Gpr::Rsi,
    Gpr::Rdi,
    Gpr::R8,
    Gpr::R9,
    Gpr::R10,
    Gpr::R11,
    Gpr::R12,
    Gpr::R13,
    Gpr::R14,
    Gpr::R15,
];

const ALU: [AluOp; 8] = [
    AluOp::Add,
    AluOp::Or,
    AluOp::Adc,
    AluOp::Sbb,
    AluOp::And,
    AluOp::Sub,
    AluOp::Xor,
    AluOp::Cmp,
];

/// 命令の下位 4 ビットの順
const CONDITIONS: [Cond; 16] = [
    Cond::Overflow,
    Cond::NotOverflow,
    Cond::Below,
    Cond::AboveOrEqual,
    Cond::Equal,
    Cond::NotEqual,
    Cond::BelowOrEqual,
    Cond::Above,
    Cond::Sign,
    Cond::NotSign,
    Cond::Parity,
    Cond::NotParity,
    Cond::Less,
    Cond::GreaterOrEqual,
    Cond::LessOrEqual,
    Cond::Greater,
];

const REX_W: u8 = 8;
const REX_R: u8 = 4;
const REX_X: u8 = 2;
const REX_B: u8 = 1;

struct Decoder<'a> {
    /// まだ読んでいない部分
    bytes: &'a [u8],
    /// REX の下位 4 ビット
    rex: Option<u8>,
    /// 8 ビットとして使うレジスタ。番号 4〜7 は、REX がないと AH などになる
    byte_register: Option<Gpr>,
}

struct ModRm {
    reg: Gpr,
    /// `reg` の欄が命令の種類を表すときの値。無視される REX.R が付いていれば None
    digit: Option<u8>,
    rm: Rm,
}

enum Rm {
    Reg(Gpr),
    Mem(Mem),
    /// 次の命令からの距離
    Code(i32),
}

impl ModRm {
    fn register(&self) -> Option<Gpr> {
        match self.rm {
            Rm::Reg(reg) => Some(reg),
            Rm::Mem(_) | Rm::Code(_) => None,
        }
    }

    /// rm の欄の番号を XMM と読む。REX.B は、呼ぶ側が先に拒否する
    fn xmm(&self) -> Option<Xmm> {
        match self.register()? {
            Gpr::Rax => Some(Xmm::Xmm0),
            Gpr::Rcx => Some(Xmm::Xmm1),
            Gpr::Rdx => Some(Xmm::Xmm2),
            _ => None,
        }
    }

    fn memory(&self) -> Option<Mem> {
        match self.rm {
            Rm::Mem(mem) => Some(mem),
            Rm::Reg(_) | Rm::Code(_) => None,
        }
    }
}

fn xmm_register(number: u8) -> Option<Xmm> {
    match number {
        0 => Some(Xmm::Xmm0),
        1 => Some(Xmm::Xmm1),
        2 => Some(Xmm::Xmm2),
        _ => None,
    }
}

fn shift_op(digit: u8) -> Option<ShiftOp> {
    match digit {
        0 => Some(ShiftOp::RotateLeft),
        1 => Some(ShiftOp::RotateRight),
        4 => Some(ShiftOp::Left),
        5 => Some(ShiftOp::LogicalRight),
        7 => Some(ShiftOp::ArithmeticRight),
        _ => None,
    }
}

/// 66 0F に続く命令
fn packed_op(opcode: u8) -> Option<(PackedOp, Lane)> {
    use Lane::{Byte, Doubleword, Word};
    Some(match opcode {
        0x64 => (PackedOp::Greater, Byte),
        0x65 => (PackedOp::Greater, Word),
        0x66 => (PackedOp::Greater, Doubleword),
        0x74 => (PackedOp::Equal, Byte),
        0x75 => (PackedOp::Equal, Word),
        0x76 => (PackedOp::Equal, Doubleword),
        0xd5 => (PackedOp::Multiply, Word),
        0xda => (PackedOp::MinimumUnsigned, Byte),
        0xde => (PackedOp::MaximumUnsigned, Byte),
        0xea => (PackedOp::MinimumSigned, Word),
        0xee => (PackedOp::MaximumSigned, Word),
        0xf8 => (PackedOp::Subtract, Byte),
        0xf9 => (PackedOp::Subtract, Word),
        0xfa => (PackedOp::Subtract, Doubleword),
        0xfc => (PackedOp::Add, Byte),
        0xfd => (PackedOp::Add, Word),
        0xfe => (PackedOp::Add, Doubleword),
        _ => return None,
    })
}

/// 66 0F 38 に続く命令
fn extended_packed_op(opcode: u8) -> Option<(PackedOp, Lane)> {
    use Lane::{Byte, Doubleword, Word};
    Some(match opcode {
        0x38 => (PackedOp::MinimumSigned, Byte),
        0x39 => (PackedOp::MinimumSigned, Doubleword),
        0x3a => (PackedOp::MinimumUnsigned, Word),
        0x3b => (PackedOp::MinimumUnsigned, Doubleword),
        0x3c => (PackedOp::MaximumSigned, Byte),
        0x3d => (PackedOp::MaximumSigned, Doubleword),
        0x3e => (PackedOp::MaximumUnsigned, Word),
        0x3f => (PackedOp::MaximumUnsigned, Doubleword),
        0x40 => (PackedOp::Multiply, Doubleword),
        _ => return None,
    })
}

impl Decoder<'_> {
    fn instruction(&mut self) -> Option<Inst> {
        let mut opcode = self.byte()?;
        if opcode == 0xc4 {
            return self.vex();
        }
        let prefix = [0x66, 0xf2, 0xf3].contains(&opcode).then_some(opcode);
        if prefix.is_some() {
            opcode = self.byte()?;
        }
        if opcode & 0xf0 == 0x40 {
            self.rex = Some(opcode & 0xf);
            opcode = self.byte()?;
        }
        if let Some(prefix) = prefix {
            return match opcode {
                0x0f => self.scalar(prefix),
                _ if prefix == 0x66 => self.store_half(opcode),
                _ => None,
            };
        }
        if opcode == 0x0f {
            let opcode = self.byte()?;
            return self.two_byte(opcode);
        }
        self.one_byte(opcode)
    }

    fn store_half(&mut self, opcode: u8) -> Option<Inst> {
        if opcode != 0x89 {
            return None;
        }
        self.narrow()?;
        let modrm = self.modrm()?;
        Some(Inst::Store {
            size: Size::B2,
            mem: modrm.memory()?,
            src: modrm.reg,
        })
    }

    fn one_byte(&mut self, opcode: u8) -> Option<Inst> {
        let width = self.width();
        Some(match opcode {
            0x89 => {
                let modrm = self.modrm()?;
                match modrm.rm {
                    Rm::Reg(dst) => Inst::Move {
                        width,
                        dst,
                        src: modrm.reg,
                    },
                    Rm::Mem(mem) => Inst::Store {
                        size: whole(width),
                        mem,
                        src: modrm.reg,
                    },
                    Rm::Code(_) => return None,
                }
            }
            0x88 => {
                self.narrow()?;
                let modrm = self.modrm()?;
                self.byte_register = Some(modrm.reg);
                Inst::Store {
                    size: Size::B1,
                    mem: modrm.memory()?,
                    src: modrm.reg,
                }
            }
            0x8b => {
                let modrm = self.modrm()?;
                Inst::Load {
                    size: whole(width),
                    extend: Extend::Zero,
                    dst: modrm.reg,
                    mem: modrm.memory()?,
                }
            }
            0x63 => {
                self.wide()?;
                self.extension(Size::B4, Extend::Sign64)?
            }
            0xb8..=0xbf => {
                let dst = self.opcode_register(opcode)?;
                let value = match width {
                    Width::W32 => u64::from(u32::from_le_bytes(self.take()?)),
                    Width::W64 => {
                        let value = u64::from_le_bytes(self.take()?);
                        // 短い符号で書ける値
                        if value <= 0xffff_ffff || value >= 0xffff_ffff_8000_0000 {
                            return None;
                        }
                        value
                    }
                };
                Inst::MoveImmediate { dst, value }
            }
            0xc7 => {
                self.wide()?;
                let modrm = self.modrm()?;
                let dst = modrm.register()?;
                let value = self.imm32()?;
                if modrm.digit? != 0 || value >= 0 {
                    return None;
                }
                Inst::MoveImmediate {
                    dst,
                    value: i64::from(value) as u64,
                }
            }
            0x8d => {
                self.wide()?;
                let modrm = self.modrm()?;
                let dst = modrm.reg;
                match modrm.rm {
                    Rm::Mem(mem) => Inst::Address { dst, mem },
                    Rm::Code(relative) => Inst::CodeAddress { dst, relative },
                    Rm::Reg(_) => return None,
                }
            }
            0x01 | 0x09 | 0x11 | 0x19 | 0x21 | 0x29 | 0x31 | 0x39 => {
                let modrm = self.modrm()?;
                Inst::Alu {
                    width,
                    op: ALU[usize::from(opcode / 8)],
                    dst: modrm.register()?,
                    src: modrm.reg,
                }
            }
            0x3b => {
                self.wide()?;
                let modrm = self.modrm()?;
                Inst::CompareMemory {
                    reg: modrm.reg,
                    mem: modrm.memory()?,
                }
            }
            0x81 | 0x83 => {
                let modrm = self.modrm()?;
                let imm = if opcode == 0x83 {
                    i32::from(self.imm8()?)
                } else {
                    let imm = self.imm32()?;
                    if (-128..=127).contains(&imm) {
                        return None; // 0x83 で書ける
                    }
                    imm
                };
                Inst::AluImmediate {
                    width,
                    op: ALU[usize::from(modrm.digit?)],
                    dst: modrm.register()?,
                    imm,
                }
            }
            0x85 => {
                let modrm = self.modrm()?;
                Inst::Test {
                    width,
                    a: modrm.register()?,
                    b: modrm.reg,
                }
            }
            0xf7 => {
                let modrm = self.modrm()?;
                let reg = modrm.register()?;
                let unary = |op| Inst::Unary { width, op, reg };
                let wide = |op| Inst::Wide {
                    width,
                    op,
                    operand: reg,
                };
                match modrm.digit? {
                    0 => Inst::TestImmediate {
                        width,
                        reg,
                        imm: self.imm32()?,
                    },
                    2 => unary(UnaryOp::Not),
                    3 => unary(UnaryOp::Neg),
                    4 => wide(WideOp::Mul),
                    5 => wide(WideOp::Imul),
                    6 => wide(WideOp::Div),
                    7 => wide(WideOp::Idiv),
                    _ => return None,
                }
            }
            0xc1 => {
                let modrm = self.modrm()?;
                Inst::Shift {
                    width,
                    op: shift_op(modrm.digit?)?,
                    dst: modrm.register()?,
                    count: self.count(width)?,
                }
            }
            0xd3 => {
                let modrm = self.modrm()?;
                Inst::ShiftByCl {
                    width,
                    op: shift_op(modrm.digit?)?,
                    dst: modrm.register()?,
                }
            }
            0x99 => {
                self.rex_within(REX_W)?;
                Inst::SignOfRax { width }
            }
            0xff => {
                self.narrow()?;
                let modrm = self.modrm()?;
                if modrm.digit? != 4 {
                    return None;
                }
                match modrm.rm {
                    Rm::Reg(reg) => Inst::JumpRegister { reg },
                    Rm::Mem(mem) => Inst::JumpMemory { mem },
                    Rm::Code(_) => return None,
                }
            }
            _ => {
                self.rex_within(0)?;
                match opcode {
                    0xf5 => Inst::ComplementCarry,
                    0x9f => Inst::FlagsToAh,
                    0x9e => Inst::AhToFlags,
                    0x04 => Inst::AddAl { imm: self.imm8()? },
                    0xe9 => Inst::Jump {
                        relative: self.imm32()?,
                    },
                    0xc3 => Inst::Return,
                    0xcc => Inst::Breakpoint,
                    _ => return None,
                }
            }
        })
    }

    /// 0x0f に続く命令
    fn two_byte(&mut self, opcode: u8) -> Option<Inst> {
        let width = self.width();
        let sign = match width {
            Width::W32 => Extend::Sign32,
            Width::W64 => Extend::Sign64,
        };
        let cond = CONDITIONS[usize::from(opcode & 0xf)];
        Some(match opcode {
            0xb6 | 0xb7 => {
                self.narrow()?;
                let size = if opcode == 0xb6 { Size::B1 } else { Size::B2 };
                self.extension(size, Extend::Zero)?
            }
            0xbe => self.extension(Size::B1, sign)?,
            0xbf => self.extension(Size::B2, sign)?,
            0xaf => {
                let modrm = self.modrm()?;
                Inst::Multiply {
                    width,
                    dst: modrm.reg,
                    src: modrm.register()?,
                }
            }
            0xbd => {
                let modrm = self.modrm()?;
                Inst::HighestBit {
                    width,
                    dst: modrm.reg,
                    src: modrm.register()?,
                }
            }
            0xac => {
                let modrm = self.modrm()?;
                Inst::ShiftRightDouble {
                    width,
                    dst: modrm.register()?,
                    high: modrm.reg,
                    count: self.count(width)?,
                }
            }
            0xba => {
                self.wide()?;
                let modrm = self.modrm()?;
                if modrm.digit? != 4 {
                    return None;
                }
                Inst::BitTest {
                    reg: modrm.register()?,
                    bit: self.byte().filter(|bit| *bit < 64)?,
                }
            }
            0xc8..=0xcf => Inst::ReverseBytes {
                width,
                reg: self.opcode_register(opcode)?,
            },
            0x40..=0x4f => {
                let modrm = self.modrm()?;
                Inst::MoveIf {
                    width,
                    cond,
                    dst: modrm.reg,
                    src: modrm.register()?,
                }
            }
            0x90..=0x9f => {
                self.narrow()?;
                let modrm = self.modrm()?;
                let dst = modrm.register()?;
                if modrm.digit? != 0 {
                    return None;
                }
                self.byte_register = Some(dst);
                Inst::SetIf { cond, dst }
            }
            0x80..=0x8f => {
                self.rex_within(0)?;
                Inst::JumpIf {
                    cond,
                    relative: self.imm32()?,
                }
            }
            0x2e | 0x2f => self.compare_float(Precision::Single, opcode)?,
            0x38 => self.sha()?,
            0x57 => {
                self.narrow()?;
                let (reg, same) = self.xmm_pair()?;
                (reg == same).then_some(Inst::ClearXmm { reg })?
            }
            0xae => {
                self.narrow()?;
                let modrm = self.modrm()?;
                if modrm.digit? != 3 {
                    return None;
                }
                Inst::StoreControl {
                    mem: modrm.memory()?,
                }
            }
            _ => return None,
        })
    }

    fn compare_float(&mut self, precision: Precision, opcode: u8) -> Option<Inst> {
        self.narrow()?;
        let (a, b) = self.xmm_pair()?;
        Some(Inst::CompareFloat {
            precision,
            signal: opcode == 0x2f,
            a,
            b,
        })
    }

    /// 66、F2、F3 と 0x0f に続く命令。どれも XMM を使う
    fn scalar(&mut self, prefix: u8) -> Option<Inst> {
        let width = self.width();
        let opcode = self.byte()?;
        if prefix == 0x66 {
            return match opcode {
                0x6e | 0x7e => {
                    let modrm = self.modrm()?;
                    let (reg, other) = (xmm_register(modrm.digit?)?, modrm.register()?);
                    Some(if opcode == 0x6e {
                        Inst::GprToXmm {
                            width,
                            dst: reg,
                            src: other,
                        }
                    } else {
                        Inst::XmmToGpr {
                            width,
                            dst: other,
                            src: reg,
                        }
                    })
                }
                0x2e | 0x2f => self.compare_float(Precision::Double, opcode),
                0x3a => self.with_immediate(),
                0x60 => self.shuffle(ShuffleOp::InterleaveBytes),
                0x61 => self.shuffle(ShuffleOp::InterleaveWords),
                0x62 => self.shuffle(ShuffleOp::InterleaveDoublewords),
                0x6c => self.shuffle(ShuffleOp::JoinLow),
                0x6d => self.shuffle(ShuffleOp::JoinHigh),
                0x38 => match self.byte()? {
                    0 => self.shuffle(ShuffleOp::Bytes),
                    opcode @ (0x20 | 0x23 | 0x30 | 0x33) => self.widen_packed(opcode),
                    0xdb => self.aes(AesOp::InverseMix),
                    0xdc => self.aes(AesOp::Encrypt),
                    0xdd => self.aes(AesOp::EncryptLast),
                    0xdf => self.aes(AesOp::DecryptLast),
                    opcode => self.packed(extended_packed_op(opcode)?),
                },
                _ => self.packed(packed_op(opcode)?),
            };
        }
        let precision = if prefix == 0xf2 {
            Precision::Double
        } else {
            Precision::Single
        };
        let op = match opcode {
            0x2a => {
                self.wide()?;
                let modrm = self.modrm()?;
                return Some(Inst::IntegerToFloat {
                    precision,
                    dst: xmm_register(modrm.digit?)?,
                    src: modrm.register()?,
                });
            }
            0x2c if precision == Precision::Double => {
                self.rex_within(REX_W | REX_R)?;
                let modrm = self.modrm()?;
                return Some(Inst::DoubleToInteger {
                    width,
                    dst: modrm.reg,
                    src: modrm.xmm()?,
                });
            }
            0x5a => {
                self.narrow()?;
                let (dst, src) = self.xmm_pair()?;
                return Some(Inst::ConvertFloat {
                    from: precision,
                    dst,
                    src,
                });
            }
            0x51 => FloatOp::Sqrt,
            0x58 => FloatOp::Add,
            0x59 => FloatOp::Mul,
            0x5c => FloatOp::Sub,
            0x5e => FloatOp::Div,
            _ => return None,
        };
        self.narrow()?;
        let (dst, src) = self.xmm_pair()?;
        Some(Inst::Float {
            precision,
            op,
            dst,
            src,
        })
    }

    fn shuffle(&mut self, op: ShuffleOp) -> Option<Inst> {
        self.narrow()?;
        let (dst, src) = self.xmm_pair()?;
        Some(Inst::Shuffle { op, dst, src })
    }

    fn packed(&mut self, (op, lane): (PackedOp, Lane)) -> Option<Inst> {
        self.narrow()?;
        let (dst, src) = self.xmm_pair()?;
        Some(Inst::Packed { op, lane, dst, src })
    }

    fn widen_packed(&mut self, opcode: u8) -> Option<Inst> {
        self.narrow()?;
        let (dst, src) = self.xmm_pair()?;
        Some(Inst::WidenPacked {
            signed: opcode & 0x10 == 0,
            from: if opcode & 0xf == 0 {
                Lane::Byte
            } else {
                Lane::Word
            },
            dst,
            src,
        })
    }

    fn aes(&mut self, op: AesOp) -> Option<Inst> {
        self.narrow()?;
        let (dst, src) = self.xmm_pair()?;
        Some(Inst::Aes { op, dst, src })
    }

    /// 0x0f 0x38 に続く、接頭辞のない命令
    fn sha(&mut self) -> Option<Inst> {
        let op = match self.byte()? {
            0xcb => Sha256Op::Rounds,
            0xcc => Sha256Op::Start,
            0xcd => Sha256Op::Finish,
            _ => return None,
        };
        self.narrow()?;
        let (dst, src) = self.xmm_pair()?;
        Some(Inst::Sha256 { op, dst, src })
    }

    /// 66 0x0f 0x3a に続く、即値のある命令
    fn with_immediate(&mut self) -> Option<Inst> {
        self.narrow()?;
        let precision = match self.byte()? {
            0x44 => {
                let (dst, src) = self.xmm_pair()?;
                // どちらも下位の半分だけを使う
                return (self.byte()? == 0).then_some(Inst::CarrylessMultiply { dst, src });
            }
            0x0a => Precision::Single,
            0x0b => Precision::Double,
            _ => return None,
        };
        let (dst, src) = self.xmm_pair()?;
        let mode = self.byte()?;
        let to = match mode & !8 {
            0 => RoundTo::Nearest,
            1 => RoundTo::Down,
            2 => RoundTo::Up,
            3 => RoundTo::Zero,
            4 => RoundTo::Current,
            _ => return None,
        };
        Some(Inst::RoundFloat {
            precision,
            to,
            inexact: mode & 8 == 0,
            dst,
            src,
        })
    }

    /// 3 バイトの VEX に続く命令。拡張のビット (反転して入る) と L は使わない
    fn vex(&mut self) -> Option<Inst> {
        let [map, rest] = self.take()?;
        let wide = rest & 0x80 != 0;
        let second = !(rest >> 3) & 0xf;
        if map & 0xe0 != 0xe0 || rest & 7 != 1 {
            return None;
        }
        let opcode = self.byte()?;
        match (map & 0x1f, opcode) {
            (2, 0xb9 | 0xbb | 0xbd | 0xbf) => {
                let (dst, b) = self.xmm_pair()?;
                Some(Inst::MultiplyAdd {
                    precision: if wide {
                        Precision::Double
                    } else {
                        Precision::Single
                    },
                    negate_product: opcode & 4 != 0,
                    negate_addend: opcode & 2 != 0,
                    dst,
                    a: xmm_register(second)?,
                    b,
                })
            }
            (2, 0x13) if !wide && second == 0 => {
                let (dst, src) = self.xmm_pair()?;
                Some(Inst::HalfToSingle { dst, src })
            }
            (3, 0x1d) if !wide && second == 0 => {
                let (src, dst) = self.xmm_pair()?;
                (self.byte()? == 4).then_some(Inst::SingleToHalf { dst, src })
            }
            _ => None,
        }
    }

    /// ModRM の reg と rm の欄が、どちらも XMM
    fn xmm_pair(&mut self) -> Option<(Xmm, Xmm)> {
        self.rex_within(REX_W)?;
        let modrm = self.modrm()?;
        Some((xmm_register(modrm.digit?)?, modrm.xmm()?))
    }

    /// 広げながら読む命令。元はメモリかレジスタ
    fn extension(&mut self, size: Size, extend: Extend) -> Option<Inst> {
        let modrm = self.modrm()?;
        let dst = modrm.reg;
        match modrm.rm {
            Rm::Mem(mem) => Some(Inst::Load {
                size,
                extend,
                dst,
                mem,
            }),
            Rm::Reg(src) => {
                if size == Size::B1 {
                    self.byte_register = Some(src);
                }
                Some(Inst::ExtendRegister {
                    size,
                    extend,
                    dst,
                    src,
                })
            }
            Rm::Code(_) => None,
        }
    }

    fn modrm(&mut self) -> Option<ModRm> {
        let byte = self.byte()?;
        let (mode, reg, low) = (byte >> 6, byte >> 3 & 7, byte & 7);
        let rm = if mode == 3 {
            self.rex_within(REX_W | REX_R | REX_B)?;
            Rm::Reg(self.register(low, REX_B))
        } else if mode == 0 && low == 5 {
            self.rex_within(REX_W | REX_R)?;
            Rm::Code(self.imm32()?)
        } else {
            Rm::Mem(self.memory(mode, low)?)
        };
        Some(ModRm {
            reg: self.register(reg, REX_R),
            digit: (!self.has(REX_R)).then_some(reg),
            rm,
        })
    }

    /// `mode` は 0〜2、`low` は ModRM の下位 3 ビット
    fn memory(&mut self, mode: u8, low: u8) -> Option<Mem> {
        let (base, index) = if low == 4 {
            let sib = self.byte()?;
            let (scale, index, base) = (sib >> 6, sib >> 3 & 7, sib & 7);
            let index = if index == 4 && !self.has(REX_X) {
                // index がない SIB は、base の番号が 4 のときだけ要る
                if base != 4 || scale != 0 {
                    return None;
                }
                None
            } else {
                let scale = match scale {
                    0 => Scale::One,
                    3 => Scale::Eight,
                    _ => return None,
                };
                Some((self.register(index, REX_X), scale))
            };
            (base, index)
        } else {
            self.rex_within(REX_W | REX_R | REX_B)?;
            (low, None)
        };
        let displacement = match mode {
            // SIB の番号 5 は base がないことを表す
            0 if base == 5 => return None,
            0 => 0,
            1 => match i32::from(self.imm8()?) {
                0 if base != 5 => return None, // 変位なしで書ける
                displacement => displacement,
            },
            _ => match self.imm32()? {
                -128..=127 => return None, // 8 ビットで書ける
                displacement => displacement,
            },
        };
        Some(Mem {
            base: self.register(base, REX_B),
            index,
            displacement,
        })
    }

    /// 命令の下位 3 ビットが表すレジスタ
    fn opcode_register(&self, opcode: u8) -> Option<Gpr> {
        self.rex_within(REX_W | REX_B)?;
        Some(self.register(opcode & 7, REX_B))
    }

    fn register(&self, low: u8, extension: u8) -> Gpr {
        REGISTERS[usize::from(low) + if self.has(extension) { 8 } else { 0 }]
    }

    fn has(&self, bit: u8) -> bool {
        self.rex.unwrap_or(0) & bit != 0
    }

    fn width(&self) -> Width {
        if self.has(REX_W) {
            Width::W64
        } else {
            Width::W32
        }
    }

    fn wide(&self) -> Option<()> {
        self.has(REX_W).then_some(())
    }

    fn narrow(&self) -> Option<()> {
        (!self.has(REX_W)).then_some(())
    }

    /// `allowed` の他のビットは、この命令では無視される
    fn rex_within(&self, allowed: u8) -> Option<()> {
        (self.rex.unwrap_or(0) & !allowed == 0).then_some(())
    }

    /// REX が、要るときにあり、要らないときにない
    fn rex_is_needed(&self) -> bool {
        let ambiguous = matches!(
            self.byte_register,
            Some(Gpr::Rsp | Gpr::Rbp | Gpr::Rsi | Gpr::Rdi)
        );
        match self.rex {
            None => !ambiguous,
            Some(0) => ambiguous,
            Some(_) => true,
        }
    }

    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (bytes, rest) = self.bytes.split_first_chunk()?;
        self.bytes = rest;
        Some(*bytes)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take().map(|[byte]| byte)
    }

    fn imm8(&mut self) -> Option<i8> {
        self.take().map(i8::from_le_bytes)
    }

    fn imm32(&mut self) -> Option<i32> {
        self.take().map(i32::from_le_bytes)
    }

    /// ずらす回数。CPU は幅で割った余りを使うため、幅以上の値は冗長になる。0 は作らない
    fn count(&mut self, width: Width) -> Option<u8> {
        let bits = match width {
            Width::W32 => 32,
            Width::W64 => 64,
        };
        self.byte().filter(|count| (1..bits).contains(count))
    }
}

/// レジスタ全体の読み書きの大きさ
fn whole(width: Width) -> Size {
    match width {
        Width::W32 => Size::B4,
        Width::W64 => Size::B8,
    }
}
