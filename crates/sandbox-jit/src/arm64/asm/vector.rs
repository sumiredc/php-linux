//! 浮動小数点、ベクトル、暗号、構造体の読み書きの符号化。
//!
//! 即値を入れる命令 ([`Vector::Constant`] など) は、変換器が汎用レジスタで値を作るため、ここにはない。

use super::*;
use crate::insn::{
    AcrossOp, AesOp, Arithmetic, BinaryOp, Crypto, Element, ElementSource, Float, FloatCompare,
    FloatLaneOp, FloatLaneUnary, FloatVector, Format, IntegerRegister, LaneCompare, LaneOp,
    LaneOperand, LaneShift, LaneUnary, Lanes, NarrowOp, PairOp, Part, PermuteOp, Place, Rounding,
    Sha1Op, Shape, SignOp, Structure, Vector, VectorLogic, WidenOp, ZeroCompare,
};

const Q: u32 = 30;
const U: u32 = 29;
/// 要素の大きさの欄
const SIZE: u32 = 22;
/// 浮動小数点のベクトルの演算の番号の一部。[`SIZE`] の上位のビット
const A: u32 = 23;
/// スカラーの形。Q の位置も 1 になる
const SCALAR: u32 = 0x5000_0000;

fn flag(value: bool, at: u32) -> u32 {
    u32::from(value) << at
}

fn two(rd: u8, rn: u8) -> u32 {
    u32::from(rn) << 5 | u32::from(rd)
}

fn three(rd: u8, rn: u8, rm: u8) -> u32 {
    u32::from(rm) << 16 | two(rd, rn)
}

fn lanes_bits(lanes: Lanes) -> u32 {
    match lanes {
        Lanes::One => SCALAR,
        Lanes::Half => 0,
        Lanes::Full => 1 << Q,
    }
}

fn part_bits(part: Part) -> u32 {
    match part {
        Part::One => SCALAR,
        Part::Low => 0,
        Part::High => 1 << Q,
    }
}

/// 大きさと番号を表す、imm5 の欄
fn element_bits(Element { size, index, .. }: Element) -> u32 {
    assert!(size < 4 && index < 16 >> size);
    (2 * u32::from(index) + 1) << size << 16
}

/// 要素を指定する形の、番号とレジスタの欄。`size` は 1〜3
fn by_element(rd: u8, rn: u8, element: Element) -> u32 {
    let Element {
        register,
        size,
        index,
    } = element;
    assert!(index < 16 >> size && (size > 1 || register < 16));
    let index = u32::from(index);
    // H、L、M の 3 ビットのうち、上から使う。M は、2 バイトの要素でだけ番号になる
    let [h, l, m] = match size {
        1 => [index >> 2, index >> 1 & 1, index & 1],
        2 => [index >> 1, index & 1, 0],
        3 => [index, 0, 0],
        _ => panic!("要素を指定できない大きさ: {element:?}"),
    };
    h << 11 | l << 21 | m << 20 | three(rd, rn, register)
}

pub(super) fn encode_float(float: Float) -> u32 {
    let kind = |double| flag(double, SIZE);
    match float {
        Float::Constant { .. } => panic!("汎用レジスタで作る値: {float:?}"),
        Float::Sign { double, op, rd, rn } => {
            let op = match op {
                SignOp::Copy => 0,
                SignOp::Absolute => 1,
                SignOp::Negate => 2,
            };
            0x1e20_4000 | kind(double) | op << 15 | two(rd, rn)
        }
        Float::SquareRoot { double, rd, rn } => 0x1e21_c000 | kind(double) | two(rd, rn),
        Float::FromGeneral { place, rd, rn } => {
            place_bits(place) | 1 << 16 | number(rn) << 5 | u32::from(rd)
        }
        Float::ToGeneral { place, rd, rn } => place_bits(place) | u32::from(rn) << 5 | number(rd),
        Float::Select {
            double,
            condition,
            rd,
            rn,
            rm,
        } => 0x1e20_0c00 | kind(double) | u32::from(condition) << 12 | three(rd, rn, rm),
        Float::Binary {
            double,
            op,
            rd,
            rn,
            rm,
        } => {
            let op = match op {
                BinaryOp::Multiply => 0,
                BinaryOp::Divide => 1,
                BinaryOp::Add => 2,
                BinaryOp::Subtract => 3,
                BinaryOp::Maximum => 4,
                BinaryOp::Minimum => 5,
                BinaryOp::MaximumNumber => 6,
                BinaryOp::MinimumNumber => 7,
                BinaryOp::MultiplyNegate => 8,
            };
            0x1e20_0800 | kind(double) | op << 12 | three(rd, rn, rm)
        }
        Float::MultiplyAdd {
            double,
            negate_product,
            negate_addend,
            rd,
            rn,
            rm,
            ra,
        } => {
            let signs = flag(negate_addend, 21) | flag(negate_product != negate_addend, 15);
            0x1f00_0000 | kind(double) | signs | u32::from(ra) << 10 | three(rd, rn, rm)
        }
        Float::Compare {
            double,
            signal,
            rn,
            rm,
        } => {
            let word = 0x1e20_2000 | kind(double) | flag(signal, 4) | flag(rm.is_none(), 3);
            word | three(0, rn, rm.unwrap_or(0))
        }
        Float::CompareIf {
            double,
            signal,
            condition,
            otherwise,
            rn,
            rm,
        } => {
            let word = 0x1e20_0400 | kind(double) | u32::from(condition) << 12 | flag(signal, 4);
            word | three(otherwise, rn, rm)
        }
        Float::Convert { from, to, rd, rn } => {
            let code = |format| match format {
                Format::Single => 0,
                Format::Double => 1,
                Format::Half => 3,
            };
            assert_ne!(from, to);
            0x1e22_4000 | code(from) << SIZE | code(to) << 15 | two(rd, rn)
        }
        Float::Round {
            double,
            rounding,
            exact,
            rd,
            rn,
        } => {
            let op = match (rounding, exact) {
                (Rounding::Nearest, false) => 8,
                (Rounding::Up, false) => 9,
                (Rounding::Down, false) => 10,
                (Rounding::Zero, false) => 11,
                (Rounding::NearestAway, false) => 12,
                (Rounding::Current, true) => 14,
                (Rounding::Current, false) => 15,
                _ => panic!("符号化できない丸め: {float:?}"),
            };
            0x1e20_4000 | kind(double) | op << 15 | two(rd, rn)
        }
        Float::ToInteger {
            double,
            rounding,
            unsigned,
            sf,
            fraction,
            rd,
            rn,
        } => match rd {
            IntegerRegister::General(rd) => {
                let word = flag(sf, 31) | kind(double) | flag(unsigned, 16);
                let mode = match rounding {
                    Rounding::Nearest => 0,
                    Rounding::Up => 1 << 19,
                    Rounding::Down => 2 << 19,
                    Rounding::Zero => 3 << 19,
                    Rounding::NearestAway => 4 << 16,
                    Rounding::Current => panic!("符号化できない丸め: {float:?}"),
                };
                let form = if fraction == 0 {
                    0x1e20_0000
                } else {
                    assert_eq!(rounding, Rounding::Zero);
                    0x1e00_0000 | scale(sf, fraction)
                };
                word | form | mode | u32::from(rn) << 5 | number(rd)
            }
            IntegerRegister::Vector(rd) => {
                assert!(sf == double && fraction == 0);
                let op = to_integer(rounding);
                SCALAR | 0x0e20_0800 | kind(double) | flag(unsigned, U) | op | two(rd, rn)
            }
        },
        Float::FromInteger {
            double,
            unsigned,
            sf,
            fraction,
            rd,
            rn,
        } => match rn {
            IntegerRegister::General(rn) => {
                let form = if fraction == 0 {
                    0x1e22_0000
                } else {
                    0x1e02_0000 | scale(sf, fraction)
                };
                let word = flag(sf, 31) | kind(double) | flag(unsigned, 16);
                word | form | number(rn) << 5 | u32::from(rd)
            }
            IntegerRegister::Vector(rn) => {
                assert!(sf == double && fraction == 0);
                SCALAR | 0x0e21_d800 | kind(double) | flag(unsigned, U) | two(rd, rn)
            }
        },
        Float::ToJavaScript { rd, rn } => 0x1e7e_0000 | u32::from(rn) << 5 | number(rd),
    }
}

/// 汎用レジスタへの FMOV。逆向きは、ビット 16 も 1 にする
fn place_bits(place: Place) -> u32 {
    match place {
        Place::Low32 => 0x1e26_0000,
        Place::Low64 => 0x9e66_0000,
        Place::High64 => 0x9eae_0000,
    }
}

/// 汎用レジスタとの変換の、小数部のビット数の欄
fn scale(sf: bool, fraction: u8) -> u32 {
    assert!((1..=if sf { 64 } else { 32 }).contains(&fraction));
    (64 - u32::from(fraction)) << 10
}

/// V レジスタの中で整数にする命令の、丸め方の欄
fn to_integer(rounding: Rounding) -> u32 {
    match rounding {
        Rounding::Nearest => 0b11010 << 12,
        Rounding::Up => 1 << A | 0b11010 << 12,
        Rounding::Down => 0b11011 << 12,
        Rounding::Zero => 1 << A | 0b11011 << 12,
        Rounding::NearestAway => 0b11100 << 12,
        Rounding::Current => panic!("整数への変換にない丸め"),
    }
}

pub(super) fn encode_vector(vector: Vector) -> u32 {
    match vector {
        Vector::Constant { .. } | Vector::ChangeBits { .. } => {
            panic!("汎用レジスタで作る値: {vector:?}")
        }
        Vector::Duplicate { q, size, rd, from } => {
            assert!(size < 3 || q);
            let word = 0x0e00_0400 | flag(q, Q);
            match from {
                ElementSource::General(rn) => {
                    word | 1 << 11 | 1 << size << 16 | number(rn) << 5 | u32::from(rd)
                }
                ElementSource::Element(from) => {
                    assert_eq!(from.size, size);
                    word | element_bits(from) | two(rd, from.register)
                }
            }
        }
        Vector::Scalar { rd, from } => 0x5e00_0400 | element_bits(from) | two(rd, from.register),
        Vector::Insert { to, from } => match from {
            ElementSource::General(rn) => {
                0x4e00_1c00 | element_bits(to) | number(rn) << 5 | u32::from(to.register)
            }
            ElementSource::Element(from) => {
                assert_eq!(from.size, to.size);
                let index = u32::from(from.index) << from.size << 11;
                0x6e00_0400 | element_bits(to) | index | two(to.register, from.register)
            }
        },
        Vector::ToGeneral {
            signed,
            sf,
            rd,
            from,
        } => {
            let size = from.size;
            assert!(if signed {
                size < if sf { 3 } else { 2 }
            } else {
                sf == (size == 3)
            });
            let word = 0x0e00_2c00 | flag(sf, Q) | flag(!signed, 12) | element_bits(from);
            word | u32::from(from.register) << 5 | number(rd)
        }
        Vector::Logic { q, op, rd, rn, rm } => {
            let (u, op) = match op {
                VectorLogic::And => (false, 0),
                VectorLogic::AndNot => (false, 1),
                VectorLogic::Or => (false, 2),
                VectorLogic::OrNot => (false, 3),
                VectorLogic::Xor => (true, 0),
                VectorLogic::Select => (true, 1),
                VectorLogic::InsertTrue => (true, 2),
                VectorLogic::InsertFalse => (true, 3),
            };
            0x0e20_1c00 | flag(q, Q) | flag(u, U) | op << SIZE | three(rd, rn, rm)
        }
        Vector::Not { q, rd, rn } => 0x2e20_5800 | flag(q, Q) | two(rd, rn),
        Vector::ReverseBits { q, rd, rn } => 0x2e60_5800 | flag(q, Q) | two(rd, rn),
        Vector::Reverse {
            q,
            size,
            container,
            rd,
            rn,
        } => {
            assert!(size < container);
            let form = match container {
                3 => 0x0e20_0800,
                2 => 0x2e20_0800,
                1 => 0x0e20_1800,
                _ => panic!("符号化できない並べ替え: {vector:?}"),
            };
            form | flag(q, Q) | u32::from(size) << SIZE | two(rd, rn)
        }
        Vector::Extract {
            q,
            rd,
            rn,
            rm,
            start,
        } => {
            assert!(start < if q { 16 } else { 8 });
            0x2e00_0000 | flag(q, Q) | u32::from(start) << 11 | three(rd, rn, rm)
        }
        Vector::Permute {
            q,
            op,
            second,
            size,
            rd,
            rn,
            rm,
        } => {
            assert!(size < 3 || q && size == 3);
            let op = match op {
                PermuteOp::Unzip => 1,
                PermuteOp::Transpose => 2,
                PermuteOp::Zip => 3,
            };
            let word = 0x0e00_0800 | flag(q, Q) | u32::from(size) << SIZE;
            word | flag(second, 14) | op << 12 | three(rd, rn, rm)
        }
        Vector::Lookup {
            q,
            keep,
            count,
            rd,
            rn,
            rm,
        } => {
            assert!((1..=4).contains(&count));
            let word = 0x0e00_0000 | flag(q, Q) | (u32::from(count) - 1) << 13;
            word | flag(keep, 12) | three(rd, rn, rm)
        }
        Vector::Arithmetic(arithmetic) => encode_arithmetic(arithmetic),
    }
}

fn encode_arithmetic(arithmetic: Arithmetic) -> u32 {
    let size_bits = |size: u8| {
        assert!(size < 4);
        u32::from(size) << SIZE
    };
    // 即値のシフトの、要素の大きさと量の欄
    let right = |size: u8, amount: u8| {
        let width = 8 << size;
        assert!((1..=width).contains(&amount));
        u32::from(2 * width - amount) << 16
    };
    let left = |size: u8, amount: u8| {
        let width = 8 << size;
        assert!(amount < width);
        u32::from(width + amount) << 16
    };
    match arithmetic {
        Arithmetic::Binary {
            lanes,
            size,
            op,
            rd,
            rn,
            rm: LaneOperand::Register(rm),
        } => {
            let (u, op) = lane_op(op);
            let word = 0x0e20_0400 | lanes_bits(lanes) | flag(u, U) | size_bits(size);
            word | op << 11 | three(rd, rn, rm)
        }
        Arithmetic::Binary {
            lanes,
            size,
            op,
            rd,
            rn,
            rm: LaneOperand::Element(rm),
        } => {
            assert_eq!(size, rm.size);
            let (u, op) = match op {
                LaneOp::MultiplyAdd => (true, 0b0000),
                LaneOp::MultiplySubtract => (true, 0b0100),
                LaneOp::Multiply => (false, 0b1000),
                LaneOp::DoublingHigh { round } => (false, 0b1100 | u32::from(round)),
                _ => panic!("要素を指定できない演算: {arithmetic:?}"),
            };
            let word = 0x0f00_0000 | lanes_bits(lanes) | flag(u, U) | size_bits(size);
            word | op << 12 | by_element(rd, rn, rm)
        }
        Arithmetic::Pairwise {
            q,
            size,
            op,
            rd,
            rn,
            rm,
        } => {
            let (u, op) = match op {
                PairOp::Add => (false, 0b10111),
                PairOp::Maximum { signed } => (!signed, 0b10100),
                PairOp::Minimum { signed } => (!signed, 0b10101),
            };
            let word = 0x0e20_0400 | flag(q, Q) | flag(u, U) | size_bits(size);
            word | op << 11 | three(rd, rn, rm)
        }
        Arithmetic::Unary {
            lanes,
            size,
            op,
            rd,
            rn,
        } => {
            let (u, op) = match op {
                LaneUnary::Accumulate { signed } => (!signed, 0b00011),
                LaneUnary::LeadingSigns => (false, 0b00100),
                LaneUnary::LeadingZeros => (true, 0b00100),
                LaneUnary::CountOnes => (false, 0b00101),
                LaneUnary::Absolute { saturate } => {
                    (false, if saturate { 0b00111 } else { 0b01011 })
                }
                LaneUnary::Negate { saturate } => (true, if saturate { 0b00111 } else { 0b01011 }),
                LaneUnary::CompareZero(compare) => zero_compare(compare),
            };
            let word = 0x0e20_0800 | lanes_bits(lanes) | flag(u, U) | size_bits(size);
            word | op << 12 | two(rd, rn)
        }
        Arithmetic::Shift {
            lanes,
            size,
            op,
            amount,
            rd,
            rn,
        } => {
            let (u, op, amount) = match op {
                LaneShift::Right {
                    signed,
                    round,
                    accumulate,
                } => {
                    let op = u32::from(round) << 2 | u32::from(accumulate) << 1;
                    (!signed, op, right(size, amount))
                }
                LaneShift::InsertRight => (true, 0b01000, right(size, amount)),
                LaneShift::Left => (false, 0b01010, left(size, amount)),
                LaneShift::InsertLeft => (true, 0b01010, left(size, amount)),
                LaneShift::SaturatingLeft { from, to } => {
                    let op = match (from, to) {
                        (true, false) => 0b01100,
                        (from, to) if from == to => 0b01110,
                        _ => panic!("符号化できないシフト: {arithmetic:?}"),
                    };
                    (!to, op, left(size, amount))
                }
            };
            0x0f00_0400 | lanes_bits(lanes) | flag(u, U) | amount | op << 11 | two(rd, rn)
        }
        Arithmetic::AddPairs {
            q,
            size,
            signed,
            accumulate,
            rd,
            rn,
        } => {
            let word = 0x0e20_2800 | flag(q, Q) | flag(!signed, U) | size_bits(size);
            word | flag(accumulate, 14) | two(rd, rn)
        }
        Arithmetic::Across {
            q,
            size,
            op,
            rd,
            rn,
        } => {
            let (u, op) = match op {
                AcrossOp::Add => (false, 0b11011),
                AcrossOp::AddLong { signed } => (!signed, 0b00011),
                AcrossOp::Maximum { signed } => (!signed, 0b01010),
                AcrossOp::Minimum { signed } => (!signed, 0b11010),
            };
            // 8 バイトの要素は、スカラーの ADDP
            let form = if size == 3 { SCALAR } else { flag(q, Q) };
            0x0e30_0800 | form | flag(u, U) | size_bits(size) | op << 12 | two(rd, rn)
        }
        Arithmetic::Widen {
            source,
            size,
            signed,
            op,
            rd,
            rn,
            rm,
        } => {
            // PMULL は、U が 0
            let u = !signed && op != WidenOp::Polynomial;
            let word = part_bits(source) | flag(u, U) | size_bits(size);
            match rm {
                LaneOperand::Register(rm) => {
                    let op = match op {
                        WidenOp::Add => 0b0000,
                        WidenOp::AddWide => 0b0001,
                        WidenOp::Subtract => 0b0010,
                        WidenOp::SubtractWide => 0b0011,
                        WidenOp::Difference { accumulate: true } => 0b0101,
                        WidenOp::Difference { accumulate: false } => 0b0111,
                        WidenOp::MultiplyAdd => 0b1000,
                        WidenOp::MultiplySubtract => 0b1010,
                        WidenOp::Multiply => 0b1100,
                        WidenOp::DoublingAdd => 0b1001,
                        WidenOp::DoublingSubtract => 0b1011,
                        WidenOp::Doubling => 0b1101,
                        WidenOp::Polynomial => 0b1110,
                    };
                    word | 0x0e20_0000 | op << 12 | three(rd, rn, rm)
                }
                LaneOperand::Element(rm) => {
                    assert_eq!(size, rm.size);
                    let op = match op {
                        WidenOp::MultiplyAdd => 0b0010,
                        WidenOp::MultiplySubtract => 0b0110,
                        WidenOp::Multiply => 0b1010,
                        WidenOp::DoublingAdd => 0b0011,
                        WidenOp::DoublingSubtract => 0b0111,
                        WidenOp::Doubling => 0b1011,
                        _ => panic!("要素を指定できない演算: {arithmetic:?}"),
                    };
                    word | 0x0f00_0000 | op << 12 | by_element(rd, rn, rm)
                }
            }
        }
        Arithmetic::WidenShift {
            high,
            size,
            signed,
            amount,
            rd,
            rn,
        } => {
            assert!(size < 3);
            let word = flag(high, Q) | two(rd, rn);
            if amount == 8 << size {
                // SHLL。広げ方は、上位のビットが残らないため関係ない
                assert!(!signed);
                return word | 0x2e21_3800 | size_bits(size);
            }
            word | 0x0f00_a400 | flag(!signed, U) | left(size, amount)
        }
        Arithmetic::Narrow {
            result,
            size,
            amount,
            round,
            op,
            rd,
            rn,
        } => {
            assert!(size < 3);
            let word = part_bits(result) | two(rd, rn);
            let form = |truncate, to_unsigned, same| match op {
                NarrowOp::Truncate => (false, truncate),
                NarrowOp::Saturate {
                    from: true,
                    to: false,
                } => (true, to_unsigned),
                NarrowOp::Saturate { from, to } if from == to => (!to, same),
                NarrowOp::Saturate { .. } => panic!("符号化できない飽和: {arithmetic:?}"),
            };
            if amount == 0 {
                assert!(!round);
                let (u, op) = form(0b10010, 0b10010, 0b10100);
                return word | 0x0e20_0800 | flag(u, U) | size_bits(size) | op << 12;
            }
            let (u, op) = form(0b10000, 0b10000, 0b10010);
            let op = op | u32::from(round);
            word | 0x0f00_0400 | flag(u, U) | right(size, amount) | op << 11
        }
        Arithmetic::NarrowHigh {
            high,
            size,
            sub,
            round,
            rd,
            rn,
            rm,
        } => {
            assert!(size < 3);
            let word = 0x0e20_4000 | flag(high, Q) | flag(round, U) | size_bits(size);
            word | flag(sub, 13) | three(rd, rn, rm)
        }
        Arithmetic::Dot {
            q,
            signed,
            rd,
            rn,
            rm,
        } => {
            let word = flag(q, Q) | flag(!signed, U);
            match rm {
                LaneOperand::Register(rm) => word | 0x0e80_9400 | three(rd, rn, rm),
                LaneOperand::Element(rm) => {
                    assert_eq!(rm.size, 2);
                    word | 0x0f80_e000 | by_element(rd, rn, rm)
                }
            }
        }
    }
}

/// U と、演算の番号
fn lane_op(op: LaneOp) -> (bool, u32) {
    match op {
        LaneOp::HalvingAdd { signed, round } => (!signed, u32::from(round) << 1),
        LaneOp::SaturatingAdd { signed } => (!signed, 0b00001),
        LaneOp::HalvingSubtract { signed } => (!signed, 0b00100),
        LaneOp::SaturatingSubtract { signed } => (!signed, 0b00101),
        LaneOp::Compare(LaneCompare::Greater { signed }) => (!signed, 0b00110),
        LaneOp::Compare(LaneCompare::GreaterOrEqual { signed }) => (!signed, 0b00111),
        LaneOp::Compare(LaneCompare::AnyBit) => (false, 0b10001),
        LaneOp::Compare(LaneCompare::Equal) => (true, 0b10001),
        LaneOp::ShiftBy {
            signed,
            round,
            saturate,
        } => {
            let op = 0b01000 | u32::from(round) << 1 | u32::from(saturate);
            (!signed, op)
        }
        LaneOp::Maximum { signed } => (!signed, 0b01100),
        LaneOp::Minimum { signed } => (!signed, 0b01101),
        LaneOp::Difference { signed, accumulate } => (!signed, 0b01110 | u32::from(accumulate)),
        LaneOp::Add => (false, 0b10000),
        LaneOp::Subtract => (true, 0b10000),
        LaneOp::MultiplyAdd => (false, 0b10010),
        LaneOp::MultiplySubtract => (true, 0b10010),
        LaneOp::Multiply => (false, 0b10011),
        LaneOp::MultiplyPolynomial => (true, 0b10011),
        LaneOp::DoublingHigh { round } => (round, 0b10110),
    }
}

/// 整数の 0 との比較の、U と番号。浮動小数点では、番号に 4 を足す
fn zero_compare(compare: ZeroCompare) -> (bool, u32) {
    match compare {
        ZeroCompare::Greater => (false, 0b01000),
        ZeroCompare::GreaterOrEqual => (true, 0b01000),
        ZeroCompare::Equal => (false, 0b01001),
        ZeroCompare::LessOrEqual => (true, 0b01001),
        ZeroCompare::Less => (false, 0b01010),
    }
}

pub(super) fn encode_float_vector(vector: FloatVector) -> u32 {
    let invalid = || -> ! { panic!("符号化できない演算: {vector:?}") };
    let double_bit = |double| flag(double, SIZE);
    // 組と横断の演算の、A と、2 つの表での番号
    let pair_op = |op| match op {
        BinaryOp::MaximumNumber => (0, 0b11000, 0b01100),
        BinaryOp::MinimumNumber => (1, 0b11000, 0b01100),
        BinaryOp::Add => (0, 0b11010, 0b01101),
        BinaryOp::Maximum => (0, 0b11110, 0b01111),
        BinaryOp::Minimum => (1, 0b11110, 0b01111),
        _ => invalid(),
    };
    match vector {
        FloatVector::Binary {
            lanes,
            double,
            op,
            rd,
            rn,
            rm: LaneOperand::Register(rm),
        } => {
            assert!(!double || lanes != Lanes::Half);
            let (u, a, op) = match op {
                FloatLaneOp::Basic(op) => match op {
                    BinaryOp::MaximumNumber => (false, false, 0b11000),
                    BinaryOp::MinimumNumber => (false, true, 0b11000),
                    BinaryOp::Add => (false, false, 0b11010),
                    BinaryOp::Subtract => (false, true, 0b11010),
                    BinaryOp::Multiply => (true, false, 0b11011),
                    BinaryOp::Maximum => (false, false, 0b11110),
                    BinaryOp::Minimum => (false, true, 0b11110),
                    BinaryOp::Divide => (true, false, 0b11111),
                    BinaryOp::MultiplyNegate => invalid(),
                },
                FloatLaneOp::MultiplyAdd { negate } => (false, negate, 0b11001),
                FloatLaneOp::Difference => (true, true, 0b11010),
                FloatLaneOp::MultiplyExtended => (false, false, 0b11011),
                FloatLaneOp::Compare { compare, absolute } => match (compare, absolute) {
                    (FloatCompare::Equal, false) => (false, false, 0b11100),
                    (FloatCompare::Equal, true) => invalid(),
                    (compare, _) => {
                        let a = compare == FloatCompare::Greater;
                        (true, a, 0b11100 | u32::from(absolute))
                    }
                },
                FloatLaneOp::ReciprocalStep => (false, false, 0b11111),
                FloatLaneOp::ReciprocalRootStep => (false, true, 0b11111),
            };
            let word = 0x0e20_0400 | lanes_bits(lanes) | flag(u, U) | flag(a, A);
            word | double_bit(double) | op << 11 | three(rd, rn, rm)
        }
        FloatVector::Binary {
            lanes,
            double,
            op,
            rd,
            rn,
            rm: LaneOperand::Element(rm),
        } => {
            assert!(rm.size == 2 + u8::from(double) && (!double || lanes != Lanes::Half));
            let (u, op) = match op {
                FloatLaneOp::MultiplyAdd { negate } => (false, 0b0001 | u32::from(negate) << 2),
                FloatLaneOp::Basic(BinaryOp::Multiply) => (false, 0b1001),
                FloatLaneOp::MultiplyExtended => (true, 0b1001),
                _ => invalid(),
            };
            let word = 0x0f80_0000 | lanes_bits(lanes) | flag(u, U) | double_bit(double);
            word | op << 12 | by_element(rd, rn, rm)
        }
        FloatVector::Pairwise {
            q,
            double,
            op,
            rd,
            rn,
            rm,
        } => {
            assert!(q || !double);
            let (a, op, _) = pair_op(op);
            let word = 0x2e20_0400 | flag(q, Q) | a << A | double_bit(double);
            word | op << 11 | three(rd, rn, rm)
        }
        FloatVector::Across {
            lanes,
            double,
            op,
            rd,
            rn,
        } => {
            // 2 つの要素をまとめる物は、スカラーの形
            let form = match (lanes, double) {
                (Lanes::Full, true) | (Lanes::Half, false) => SCALAR,
                (Lanes::Full, false) if op != BinaryOp::Add => 1 << Q,
                _ => invalid(),
            };
            let (a, _, op) = pair_op(op);
            0x2e30_0800 | form | a << A | double_bit(double) | op << 12 | two(rd, rn)
        }
        FloatVector::Unary {
            lanes,
            double,
            op,
            rd,
            rn,
        } => {
            assert!(!double || lanes != Lanes::Half);
            let word = lanes_bits(lanes) | two(rd, rn);
            // 小数部のビット数がある形は、即値のシフトの表にある
            let fixed = |unsigned, fraction: u8, op: u32| {
                let width = if double { 64 } else { 32 };
                assert!(fraction <= width);
                let field = u32::from(2 * width - fraction) << 16;
                word | 0x0f00_0400 | flag(unsigned, U) | field | op << 11
            };
            let (u, op) = match op {
                FloatLaneUnary::Sign(SignOp::Absolute) => (false, 1 << A | 0b01111 << 12),
                FloatLaneUnary::Sign(SignOp::Negate) => (true, 1 << A | 0b01111 << 12),
                FloatLaneUnary::Sign(SignOp::Copy) => invalid(),
                FloatLaneUnary::SquareRoot => (true, 1 << A | 0b11111 << 12),
                FloatLaneUnary::CompareZero(compare) => {
                    let (u, op) = zero_compare(compare);
                    (u, 1 << A | (op | 4) << 12)
                }
                FloatLaneUnary::Round { rounding, exact } => match (rounding, exact) {
                    (Rounding::Nearest, false) => (false, 0b11000 << 12),
                    (Rounding::Up, false) => (false, 1 << A | 0b11000 << 12),
                    (Rounding::NearestAway, false) => (true, 0b11000 << 12),
                    (Rounding::Down, false) => (false, 0b11001 << 12),
                    (Rounding::Zero, false) => (false, 1 << A | 0b11001 << 12),
                    (Rounding::Current, true) => (true, 0b11001 << 12),
                    (Rounding::Current, false) => (true, 1 << A | 0b11001 << 12),
                    _ => invalid(),
                },
                FloatLaneUnary::ToInteger {
                    rounding,
                    unsigned,
                    fraction,
                } => {
                    if fraction > 0 {
                        assert_eq!(rounding, Rounding::Zero);
                        return fixed(unsigned, fraction, 0b11111);
                    }
                    (unsigned, to_integer(rounding))
                }
                FloatLaneUnary::FromInteger { unsigned, fraction } => {
                    if fraction > 0 {
                        return fixed(unsigned, fraction, 0b11100);
                    }
                    (unsigned, 0b11101 << 12)
                }
            };
            word | 0x0e20_0800 | flag(u, U) | double_bit(double) | op
        }
        FloatVector::Lengthen { high, from, rd, rn } => {
            assert_ne!(from, Format::Double);
            0x0e21_7800 | flag(high, Q) | double_bit(from == Format::Single) | two(rd, rn)
        }
        FloatVector::Shorten { high, from, rd, rn } => {
            assert_ne!(from, Format::Half);
            0x0e21_6800 | flag(high, Q) | double_bit(from == Format::Double) | two(rd, rn)
        }
    }
}

pub(super) fn encode_crypto(crypto: Crypto) -> u32 {
    match crypto {
        Crypto::Aes { op, rd, rn } => {
            let op = match op {
                AesOp::Encrypt => 0,
                AesOp::Decrypt => 1,
                AesOp::MixColumns => 2,
                AesOp::InverseMixColumns => 3,
            };
            0x4e28_4800 | op << 12 | two(rd, rn)
        }
        Crypto::Multiply { high, rd, rn, rm } => 0x0ee0_e000 | flag(high, Q) | three(rd, rn, rm),
        Crypto::Sha1Hash { op, rd, rn, rm } => {
            let op = match op {
                Sha1Op::Choose => 0,
                Sha1Op::Parity => 1,
                Sha1Op::Majority => 2,
            };
            0x5e00_0000 | op << 12 | three(rd, rn, rm)
        }
        Crypto::Sha1Rotate { rd, rn } => 0x5e28_0800 | two(rd, rn),
        Crypto::Sha1Start { rd, rn, rm } => 0x5e00_3000 | three(rd, rn, rm),
        Crypto::Sha1Finish { rd, rn } => 0x5e28_1800 | two(rd, rn),
        Crypto::Sha256Hash { second, rd, rn, rm } => {
            0x5e00_4000 | flag(second, 12) | three(rd, rn, rm)
        }
        Crypto::Sha256Start { rd, rn } => 0x5e28_2800 | two(rd, rn),
        Crypto::Sha256Finish { rd, rn, rm } => 0x5e00_6000 | three(rd, rn, rm),
        Crypto::Sha512Hash { second, rd, rn, rm } => {
            0xce60_8000 | flag(second, 10) | three(rd, rn, rm)
        }
        Crypto::Sha512Start { rd, rn } => 0xcec0_8000 | two(rd, rn),
        Crypto::Sha512Finish { rd, rn, rm } => 0xce60_8800 | three(rd, rn, rm),
        Crypto::RotateExclusiveOr { rd, rn, rm } => 0xce60_8c00 | three(rd, rn, rm),
        Crypto::ExclusiveOr { rd, rn, rm, ra } => {
            0xce00_0000 | u32::from(ra) << 10 | three(rd, rn, rm)
        }
        Crypto::ClearExclusiveOr { rd, rn, rm, ra } => {
            0xce20_0000 | u32::from(ra) << 10 | three(rd, rn, rm)
        }
        Crypto::ExclusiveOrRotate { rd, rn, rm, amount } => {
            assert!(amount < 64);
            0xce80_0000 | u32::from(amount) << 10 | three(rd, rn, rm)
        }
    }
}

/// 番地のレジスタに書き戻さない形だけ
pub(super) fn encode_structure(structure: Structure) -> u32 {
    let Structure {
        load,
        shape,
        size,
        first,
        count,
        base,
        advance: None,
    } = structure
    else {
        panic!("符号化できない読み書き: {structure:?}");
    };
    assert!(size < 4 && (1..=4).contains(&count));
    let word = 0x0c00_0000 | flag(load, 22) | number_or_sp(base) << 5 | u32::from(first);
    let size = u32::from(size);
    let several = |whole, q: bool| {
        let op = match (whole, count) {
            (true, 1) => 7,
            (true, 2) => 10,
            (true, 3) => 6,
            (true, 4) => 2,
            (false, 2) => 8,
            (false, 3) => 4,
            (false, 4) => 0,
            _ => panic!("符号化できない読み書き: {structure:?}"),
        };
        assert!(whole || size < 3 || q);
        flag(q, Q) | op << 12 | size << 10
    };
    let count = u32::from(count) - 1;
    let single = 1 << 24 | (count & 1) << 21 | (count >> 1) << 13;
    word | match shape {
        Shape::Whole { q } => several(true, q),
        Shape::Interleaved { q } => several(false, q),
        Shape::One { index } => {
            let index = u32::from(index);
            assert!(index < 16 >> size);
            // Q、S、size の 4 ビットに、番号と、余りの大きさの印が並ぶ
            let place = index << size | u32::from(size == 3);
            let op = size.min(2) << 14;
            single | op | place >> 3 << Q | (place & 7) << 10
        }
        Shape::Replicate { q } => {
            assert!(load);
            single | flag(q, Q) | 3 << 14 | size << 10
        }
    }
}
