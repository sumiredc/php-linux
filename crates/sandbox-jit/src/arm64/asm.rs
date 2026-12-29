//! A64 の符号化。
//!
//! go-linux の `internal/translate/emit.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 変換器と共通コードが作る形だけを受け付け、他は panic する。

use super::*;
use crate::insn::{
    Access, AccessOp, AddressMode, BitfieldOp, Data, DataRegisters, LogicOp, Operand, Shift,
    SystemRegister, SystemValue, UnaryOp,
};

#[cfg(test)]
mod tests;

/// 機械語を順に作る。位置は、先頭からのバイト数
#[derive(Default)]
pub struct Assembler {
    code: Vec<u8>,
}

impl Assembler {
    pub fn position(&self) -> usize {
        self.code.len()
    }

    pub fn finish(self) -> Vec<u8> {
        self.code
    }

    pub fn word(&mut self, word: u32) {
        self.code.extend(word.to_le_bytes());
    }

    pub fn emit(&mut self, insn: Insn) {
        self.word(encode(&insn));
    }

    pub fn data(&mut self, data: Data) {
        self.emit(Insn::Data(data));
    }

    /// 飛び先が決まっていない分岐か ADR を置き、[`Assembler::patch`] に渡す位置を返す。
    pub fn open(&mut self, insn: Insn) -> usize {
        let at = self.position();
        self.emit(insn);
        at
    }

    /// 無条件の分岐。飛び先は後で決める
    pub fn jump(&mut self) -> usize {
        let at = self.open(Insn::Branch {
            link: false,
            offset: 0,
        });
        self.stop_speculation();
        at
    }

    pub fn jump_register(&mut self, rn: Reg) {
        self.emit(Insn::BranchRegister { link: false, rn });
        self.stop_speculation();
    }

    /// RET X30
    pub fn ret(&mut self) {
        self.word(0xd65f_03c0);
        self.stop_speculation();
    }

    fn stop_speculation(&mut self) {
        for word in SPECULATION_BARRIER {
            self.word(word);
        }
    }

    /// `at` の分岐か ADR の飛び先を `target` にする。
    pub fn patch(&mut self, at: usize, target: usize) {
        let place = self.code[at..].first_chunk_mut().expect("4 バイトある");
        let offset = target as i64 - at as i64;
        *place = aimed(u32::from_le_bytes(*place), offset).to_le_bytes();
    }

    pub fn patch_here(&mut self, at: usize) {
        self.patch(at, self.position());
    }

    /// `rd` に、機械語の中の番地を入れる。位置は後で決める
    pub fn code_address(&mut self, rd: Reg) -> usize {
        self.open(Insn::Address {
            rd,
            page: false,
            offset: 0,
        })
    }

    /// `value` を入れる。フラグは変えない
    pub fn set(&mut self, rd: Reg, value: u64) {
        if move_wide(value).is_some() {
            return self.data(Data::Move { rd, value });
        }
        let parts = (0..4).map(|part| (16 * part, (value >> (16 * part)) as u16));
        let mut first = true;
        for (shift, value) in parts.filter(|(_, value)| *value != 0) {
            if first {
                let value = u64::from(value) << shift;
                self.data(Data::Move { rd, value });
            } else {
                self.data(Data::MoveKeep {
                    sf: true,
                    rd,
                    value,
                    shift,
                });
            }
            first = false;
        }
    }

    pub fn copy(&mut self, rd: Reg, rm: Reg) {
        self.logic(LogicOp::Or, rd, Reg::Zr, rm);
    }

    /// フラグを変えない、64 ビットの論理演算
    pub fn logic(&mut self, op: LogicOp, rd: Reg, rn: Reg, rm: Reg) {
        self.data(Data::Logic {
            sf: true,
            op,
            invert: false,
            set_flags: false,
            rd,
            rn,
            operand: shifted(rm, Shift::Left, 0),
        });
    }

    /// フラグを変えない、64 ビットの足し算か引き算
    pub fn add_sub(&mut self, sub: bool, rd: Reg, rn: Reg, operand: Operand) {
        self.data(Data::AddSub {
            sf: true,
            sub,
            set_flags: false,
            rd,
            rn,
            operand,
        });
    }

    pub fn load(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.access(AccessOp::Load, 3, DataRegisters::General(rt), base, offset);
    }

    /// 32 ビットを読み、ゼロ拡張する
    pub fn load_word(&mut self, rt: Reg, base: Reg) {
        self.access(AccessOp::Load, 2, DataRegisters::General(rt), base, 0);
    }

    pub fn store(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.access(AccessOp::Store, 3, DataRegisters::General(rt), base, offset);
    }

    pub fn access(&mut self, op: AccessOp, size: u8, data: DataRegisters, base: Reg, offset: i32) {
        self.emit(Insn::Access(Access {
            op,
            size,
            data,
            address: AddressMode::Offset {
                base,
                offset: offset.into(),
            },
            aligned: false,
        }));
    }

    /// 割り込みがなければ、`rt` が 0 になる。
    pub fn read_interrupt(&mut self, rt: Reg) {
        self.load(rt, registers::STATE, crate::state::INTERRUPT_WORD);
        self.load_word(rt, rt);
    }
}

pub fn shifted(rm: Reg, shift: Shift, amount: u32) -> Operand {
    Operand::Shifted {
        rm,
        shift,
        amount: amount as u8,
    }
}

/// レジスタの番号。31 は XZR になる
fn number(reg: Reg) -> u32 {
    match reg {
        Reg::X(number) => number.into(),
        Reg::Zr => 31,
        Reg::Sp => panic!("SP は、この位置に書けない"),
    }
}

/// 31 が SP になる位置の番号
fn number_or_sp(reg: Reg) -> u32 {
    match reg {
        Reg::Sp => 31,
        Reg::Zr => panic!("XZR は、この位置に書けない"),
        reg => number(reg),
    }
}

/// `offset` を、下位 `width` ビットの符号付きの数にする。
fn field(offset: i64, width: u32) -> u32 {
    let limit = 1 << (width - 1);
    assert!((-limit..limit).contains(&offset), "届かない: {offset}");
    offset as u32 & ((1 << width) - 1)
}

/// 分岐か ADR の語 `word` の距離を、`offset` バイトにする。
pub fn aimed(word: u32, offset: i64) -> u32 {
    let insns = |width| {
        assert_eq!(offset % 4, 0);
        field(offset / 4, width)
    };
    if word & 0x7c00_0000 == 0x1400_0000 {
        word & 0xfc00_0000 | insns(26)
    } else if word & 0x7e00_0000 == 0x3600_0000 {
        word & !(0x3fff << 5) | insns(14) << 5
    } else if word & 0xff00_0000 == 0x5400_0000 || word & 0x7e00_0000 == 0x3400_0000 {
        word & !(0x7_ffff << 5) | insns(19) << 5
    } else if word & 0x9f00_0000 == 0x1000_0000 {
        let offset = field(offset, 21);
        word & 0x9f00_001f | (offset & 3) << 29 | offset >> 2 << 5
    } else {
        panic!("飛び先のない命令: {word:#x}")
    }
}

/// # Panics
///
/// 変換器が作らない形か、値が命令に収まらないとき。
pub fn encode(insn: &Insn) -> u32 {
    match *insn {
        Insn::Data(data) => encode_data(data),
        Insn::Address {
            rd,
            page: false,
            offset,
        } => aimed(0x1000_0000 | number(rd), offset),
        Insn::Branch {
            link: false,
            offset,
        } => aimed(0x1400_0000, offset),
        Insn::BranchIf { condition, offset } => aimed(0x5400_0000 | u32::from(condition), offset),
        Insn::CompareBranch {
            sf,
            nonzero,
            rt,
            offset,
        } => {
            let word = 0x3400_0000 | u32::from(sf) << 31 | u32::from(nonzero) << 24;
            aimed(word | number(rt), offset)
        }
        Insn::TestBranch {
            nonzero,
            rt,
            bit,
            offset,
        } => {
            let bit = u32::from(bit);
            let word = 0x3600_0000 | bit >> 5 << 31 | u32::from(nonzero) << 24 | (bit & 31) << 19;
            aimed(word | number(rt), offset)
        }
        Insn::BranchRegister { link: false, rn } => 0xd61f_0000 | number(rn) << 5,
        Insn::ReadSystem {
            rt,
            value: SystemValue::Register(SystemRegister::Flags),
        } => 0xd53b_4200 | number(rt),
        Insn::WriteSystem {
            rt,
            register: SystemRegister::Flags,
        } => 0xd51b_4200 | number(rt),
        Insn::Access(access) if !access.aligned => encode_access(access),
        _ => panic!("符号化できない命令: {insn:?}"),
    }
}

fn encode_access(access: Access) -> u32 {
    let Access {
        op,
        size,
        data,
        address,
        ..
    } = access;
    let load = match op {
        AccessOp::Load => 1 << 22,
        AccessOp::Store => 0,
        _ => panic!("符号化できない読み書き: {access:?}"),
    };
    match (data, address) {
        // LDUR、STUR
        (DataRegisters::General(rt), AddressMode::Offset { base, offset }) => {
            let word = 0x3800_0000 | u32::from(size) << 30 | load;
            word | field(offset, 9) << 12 | number_or_sp(base) << 5 | number(rt)
        }
        // LDP、STP
        (DataRegisters::GeneralPair(rt, rt2), AddressMode::Offset { base, offset })
            if size == 3 && offset % 8 == 0 =>
        {
            let word = 0xa900_0000 | load | field(offset / 8, 7) << 15;
            word | number(rt2) << 10 | number_or_sp(base) << 5 | number(rt)
        }
        // LDR Xt, [Xn, Xm, LSL #3]
        (
            DataRegisters::General(rt),
            AddressMode::Indexed {
                base,
                index,
                extend,
                amount: 3,
            },
        ) if size == 3 && extend.size == 3 && !extend.signed => {
            let word = 0xf820_7800 | load | number(index) << 16;
            word | number_or_sp(base) << 5 | number(rt)
        }
        _ => panic!("符号化できない読み書き: {access:?}"),
    }
}

fn encode_data(data: Data) -> u32 {
    let sf = |sf: bool| u32::from(sf) << 31;
    let three = |rd, rn, rm| number(rm) << 16 | number(rn) << 5 | number(rd);
    match data {
        Data::AddSub {
            sf: wide,
            sub,
            set_flags,
            rd,
            rn,
            operand,
        } => {
            let word = sf(wide) | u32::from(sub) << 30 | u32::from(set_flags) << 29;
            let rd_or_sp = || {
                if set_flags {
                    number(rd)
                } else {
                    number_or_sp(rd)
                }
            };
            match operand {
                Operand::Immediate(value) => {
                    let (value, high) = match value {
                        0..0x1000 => (value as u32, 0),
                        _ if value % 0x1000 == 0 && value >> 24 == 0 => {
                            ((value >> 12) as u32, 1 << 22)
                        }
                        _ => panic!("足し算の即値に収まらない: {value:#x}"),
                    };
                    word | 0x1100_0000 | high | value << 10 | number_or_sp(rn) << 5 | rd_or_sp()
                }
                Operand::Shifted { rm, shift, amount } => {
                    assert_ne!(shift, Shift::RotateRight);
                    let shift = shift_code(shift) << 22 | u32::from(amount) << 10;
                    word | 0x0b00_0000 | shift | three(rd, rn, rm)
                }
                Operand::Extended { rm, extend, amount } => {
                    let option = u32::from(extend.signed) << 2 | u32::from(extend.size);
                    let extend = option << 13 | u32::from(amount) << 10;
                    let registers = number(rm) << 16 | number_or_sp(rn) << 5 | rd_or_sp();
                    word | 0x0b20_0000 | extend | registers
                }
            }
        }
        Data::Logic {
            sf: wide,
            op,
            invert,
            set_flags,
            rd,
            rn,
            operand,
        } => {
            let op = match (op, set_flags) {
                (LogicOp::And, false) => 0,
                (LogicOp::Or, false) => 1,
                (LogicOp::Xor, false) => 2,
                (LogicOp::And, true) => 3,
                _ => panic!("フラグを書けない演算: {data:?}"),
            };
            let word = sf(wide) | op << 29;
            match operand {
                Operand::Immediate(value) => {
                    assert!(!invert);
                    let value = if wide { value } else { value << 32 | value };
                    let mask = bit_mask(value).expect("論理演算の即値で表せる");
                    let rd = if set_flags {
                        number(rd)
                    } else {
                        number_or_sp(rd)
                    };
                    word | 0x1200_0000 | mask << 10 | number(rn) << 5 | rd
                }
                Operand::Shifted { rm, shift, amount } => {
                    let shift = shift_code(shift) << 22 | u32::from(amount) << 10;
                    let word = word | 0x0a00_0000 | u32::from(invert) << 21;
                    word | shift | three(rd, rn, rm)
                }
                Operand::Extended { .. } => panic!("符号化できない演算: {data:?}"),
            }
        }
        Data::Move { rd, value } => {
            let word = move_wide(value).expect("1 命令で作れる値");
            word | number(rd)
        }
        Data::MoveKeep {
            sf: wide,
            rd,
            value,
            shift,
        } => {
            let place = u32::from(shift / 16) << 21 | u32::from(value) << 5;
            0x7280_0000 | sf(wide) | place | number(rd)
        }
        Data::Bitfield {
            sf: wide,
            op,
            rd,
            rn,
            rotate,
            last,
        } => {
            let op = match op {
                BitfieldOp::Signed => 0,
                BitfieldOp::Insert => 1,
                BitfieldOp::Unsigned => 2,
            };
            let word = 0x1300_0000 | sf(wide) | op << 29 | u32::from(wide) << 22;
            let places = u32::from(rotate) << 16 | u32::from(last) << 10;
            word | places | number(rn) << 5 | number(rd)
        }
        Data::Extract {
            sf: wide,
            rd,
            rn,
            rm,
            lsb,
        } => {
            let word = 0x1380_0000 | sf(wide) | u32::from(wide) << 22;
            word | u32::from(lsb) << 10 | three(rd, rn, rm)
        }
        Data::AddSubCarry {
            sf: wide,
            sub,
            set_flags,
            rd,
            rn,
            rm,
        } => {
            let word = 0x1a00_0000 | u32::from(sub) << 30 | u32::from(set_flags) << 29;
            word | sf(wide) | three(rd, rn, rm)
        }
        Data::CompareIf {
            sf: wide,
            sub,
            condition,
            otherwise,
            rn,
            operand,
        } => {
            let operand = match operand {
                Operand::Immediate(value @ 0..32) => (value as u32) << 16 | 1 << 11,
                Operand::Shifted {
                    rm,
                    shift: Shift::Left,
                    amount: 0,
                } => number(rm) << 16,
                _ => panic!("符号化できない比較: {data:?}"),
            };
            let word = 0x3a40_0000 | sf(wide) | u32::from(sub) << 30 | operand;
            let otherwise = u32::from(otherwise);
            word | u32::from(condition) << 12 | number(rn) << 5 | otherwise
        }
        Data::Select {
            sf: wide,
            condition,
            invert,
            increment,
            rd,
            rn,
            rm,
        } => {
            let word = 0x1a80_0000 | u32::from(invert) << 30 | u32::from(increment) << 10;
            word | sf(wide) | u32::from(condition) << 12 | three(rd, rn, rm)
        }
        Data::Unary {
            sf: wide,
            op,
            rd,
            rn,
        } => {
            let op = match op {
                UnaryOp::ReverseBits => 0,
                UnaryOp::ReverseBytes { size: size @ 1..=2 } => size.into(),
                UnaryOp::ReverseBytes { size: 3 } if wide => 3,
                UnaryOp::ReverseBytes { .. } => panic!("符号化できない演算: {data:?}"),
                UnaryOp::LeadingZeros => 4,
                UnaryOp::LeadingSigns => 5,
            };
            0x5ac0_0000 | sf(wide) | op << 10 | number(rn) << 5 | number(rd)
        }
        Data::Divide {
            sf: wide,
            signed,
            rd,
            rn,
            rm,
        } => 0x1ac0_0800 | sf(wide) | u32::from(signed) << 10 | three(rd, rn, rm),
        Data::ShiftBy {
            sf: wide,
            shift,
            rd,
            rn,
            rm,
        } => 0x1ac0_2000 | sf(wide) | shift_code(shift) << 10 | three(rd, rn, rm),
        Data::Multiply {
            sf: wide,
            sub,
            rd,
            rn,
            rm,
            ra,
        } => {
            let word = 0x1b00_0000 | sf(wide) | u32::from(sub) << 15;
            word | number(ra) << 10 | three(rd, rn, rm)
        }
        Data::MultiplyLong {
            signed,
            sub,
            rd,
            rn,
            rm,
            ra,
        } => {
            let word = 0x9b20_0000 | u32::from(!signed) << 23 | u32::from(sub) << 15;
            word | number(ra) << 10 | three(rd, rn, rm)
        }
        Data::MultiplyHigh { signed, rd, rn, rm } => {
            0x9b40_7c00 | u32::from(!signed) << 23 | three(rd, rn, rm)
        }
        Data::Crc32 { .. } => panic!("符号化できない演算: {data:?}"),
    }
}

fn shift_code(shift: Shift) -> u32 {
    match shift {
        Shift::Left => 0,
        Shift::LogicalRight => 1,
        Shift::ArithmeticRight => 2,
        Shift::RotateRight => 3,
    }
}

/// `value` を作る MOVZ か MOVN。1 命令で作れなければ None
fn move_wide(value: u64) -> Option<u32> {
    let part = |value: u64| {
        let place = (0..4).find(|place| value & !(0xffff << (16 * place)) == 0)?;
        Some(place << 21 | ((value >> (16 * place)) as u32) << 5)
    };
    let movn = || {
        // 上位が 0 なら、32 ビットの MOVN
        let narrow = part(u64::from(!(value as u32)));
        narrow
            .filter(|_| value >> 32 == 0)
            .map(|part| 0x1280_0000 | part)
    };
    part(value)
        .map(|part| 0xd280_0000 | part)
        .or_else(|| part(!value).map(|part| 0x9280_0000 | part))
        .or_else(movn)
}

/// 論理演算の即値の N、immr、imms。64 ビットの値で表せなければ None
fn bit_mask(value: u64) -> Option<u32> {
    if value == 0 || value == u64::MAX {
        return None;
    }
    // 繰り返しの、一番短い周期
    let size = (1..=6)
        .map(|log| 1_u32 << log)
        .find(|size| value.rotate_right(*size) == value)?;
    let mask = u64::MAX >> (64 - size);
    let element = value & mask;
    let ones = element.count_ones();
    let rotated = |by: u32| (element << by | element >> ((size - by) % 64)) & mask;
    let run = (1 << ones) - 1;
    let rotate = (0..size).find(|by| {
        if *by == 0 {
            element == run
        } else {
            rotated(*by) == run
        }
    })?;
    let last = (!(2 * size - 1) | (ones - 1)) & 0x3f;
    Some(u32::from(size == 64) << 12 | rotate << 6 | last)
}
