use super::super::registers::PINS;
use super::super::verify::verify;
use super::flags::test_of;
use super::float::{fp_flags, mxcsr};
use super::*;
use crate::insn::{
    Access, AccessOp, AcrossOp, AddressMode, Advance, AesOp, Arithmetic, AtomicOp, BinaryOp,
    BitfieldOp, Crypto, Data, DataRegisters, Element, ElementSource, ExclusiveOp,
    Extend as GuestExtend, Float, FloatCompare, FloatLaneOp, FloatLaneUnary, FloatVector, Format,
    IntegerRegister, LaneCompare, LaneOp, LaneOperand, LaneShift, LaneUnary, Lanes, LogicOp,
    NarrowOp, Operand, PairOp, Part, PermuteOp, Place, Rounding, Sha1Op, Shape, Shift, SignOp,
    Structure, UnaryOp as Bits, Vector, VectorLogic, WidenOp, ZeroCompare,
};
use crate::x86::decode::decode;

const PC: u64 = 0x40_1000;
const LAST_PAGE: u64 = (1 << 48) - 4096;

const fn branch(offset: i64) -> Insn {
    Insn::Branch {
        link: false,
        offset,
    }
}

fn check(pc: u64, translation: &Translation) {
    // 番号は、作ったときの仮の物 (0 から) のまま確かめる
    let links = 0..translation.links.len() as u32;
    let result = verify(pc, translation, translation.metered, links);
    assert_eq!(result, Ok(()), "{pc:#x} {translation:?}");
}

/// 作った物は、必ず検証器を通る。
#[test]
fn every_block_passes_the_verifier() {
    let offsets = [0, 4, -4, 8, -4092, 4096, -4096, (1 << 27) - 4, -(1 << 27)];
    let endings = offsets
        .map(branch)
        .into_iter()
        .chain([Insn::Syscall, Insn::Nop]);
    for ending in endings {
        for nops in [0, 1, 2, 30, MAX_INSNS - 1] {
            let mut insns = vec![Insn::Nop; nops];
            insns.push(ending);
            let end_of_page = 4096 - 4 * insns.len() as u64;
            for pc in [0, PC, PC + end_of_page, LAST_PAGE, LAST_PAGE + end_of_page] {
                for metered in [false, true] {
                    let translation = translate(pc, &insns, metered);
                    assert_eq!(translation.insns, insns.len());
                    check(pc, &translation);
                }
            }
        }
    }
}

/// 側出口は、同じブロックの後ろ、自分の先頭、外のどこへでも出られる。
#[test]
fn side_exits_pass_the_verifier() {
    const INSNS: usize = 6;
    let targets = (0..INSNS as u64 + 2).map(|index| PC + 4 * index);
    for target in targets.chain([PC - 4, PC + 2, PC + 4096, 0, u64::MAX - 3]) {
        for from in 0..INSNS {
            for metered in [false, true] {
                check(PC, &with_side_exit(PC, INSNS, from, target, metered));
            }
        }
    }
}

/// NOP の列の `from` 番目を、「X0 が 0 でなければ `target` へ」に変えたブロック
pub fn with_side_exit(
    pc: u64,
    insns: usize,
    from: usize,
    target: u64,
    metered: bool,
) -> Translation {
    let x0 = PINS[0].1;
    let mut builder = Builder::new(pc, insns, metered);
    for index in 0..insns {
        builder.begin(index);
        if index == from {
            builder.asm.emit(Inst::Test {
                width: Width::W64,
                a: x0,
                b: x0,
            });
            builder.side_exit(Cond::NotEqual, target);
        }
    }
    builder.jump_to(pc.wrapping_add(4 * insns as u64));
    builder.finish()
}

/// 変換できる命令の形の数。[`any`] の番号
const FORMS: usize = 81;

const ATOMICS: [AtomicOp; 9] = [
    AtomicOp::Add,
    AtomicOp::Clear,
    AtomicOp::Xor,
    AtomicOp::Or,
    AtomicOp::SignedMax,
    AtomicOp::SignedMin,
    AtomicOp::UnsignedMax,
    AtomicOp::UnsignedMin,
    AtomicOp::Swap,
];

/// `form` 番の形の命令。他の欄は `below` (その数より小さい乱数) で決める
fn any(form: usize, below: &mut dyn FnMut(usize) -> usize) -> Insn {
    let mut flag = || below(2) == 0;
    let (sf, sub, set_flags, link) = (flag(), flag(), flag(), flag());
    let bits = if sf { 64 } else { 32 };
    // 固定した物と、していない物を半分ずつ
    let mut reg = |end: Reg| match below(12) {
        number @ 0..4 => Reg::X(number as u8),
        4 => end,
        5 => Reg::X(30),
        _ => Reg::X(4 + below(26) as u8),
    };
    let (rd, rn, rm, ra) = (reg(Reg::Zr), reg(Reg::Zr), reg(Reg::Zr), reg(Reg::Zr));
    let (to, from) = (reg(if set_flags { Reg::Zr } else { Reg::Sp }), reg(Reg::Sp));
    let condition = below(16) as u8;
    // 前後の近くか、遠く
    let offset = 4 * match below(4) {
        0 => below(1 << 18) as i64 - (1 << 17),
        _ => below(24) as i64 - 6,
    };
    let shift = [
        Shift::Left,
        Shift::LogicalRight,
        Shift::ArithmeticRight,
        Shift::RotateRight,
    ][below(4)];
    let amount = below(bits) as u8;
    let shifted = Operand::Shifted { rm, shift, amount };
    let immediate = {
        let value = [0, 1, 0xfff, 0xff_f000, 0x5555_5555_5555_5555, 1 << 63][below(6)];
        Operand::Immediate(if sf { value } else { value & 0xffff_ffff })
    };
    let extend = GuestExtend {
        signed: below(2) == 0,
        size: below(4) as u8,
    };
    let (rotate, last) = (below(bits) as u8, below(bits) as u8);
    let add_sub = |rd, rn, operand| Data::AddSub {
        sf,
        sub,
        set_flags,
        rd,
        rn,
        operand,
    };
    let logic = |op, operand| Data::Logic {
        sf,
        op,
        invert: sub,
        set_flags,
        rd,
        rn,
        operand,
    };
    let bitfield = |op| Data::Bitfield {
        sf,
        op,
        rd,
        rn,
        rotate,
        last,
    };
    let unary = |sf, op| Data::Unary { sf, op, rd, rn };
    let register = |register| SystemValue::Register(register);
    Insn::Data(match form {
        0 => add_sub(to, from, immediate),
        1 => add_sub(rd, rn, shifted),
        2 => add_sub(
            to,
            from,
            Operand::Extended {
                rm,
                extend,
                amount: below(5) as u8,
            },
        ),
        3 => logic(LogicOp::And, shifted),
        4 => logic(LogicOp::Or, shifted),
        5 => logic(LogicOp::Xor, immediate),
        6 => Data::Logic {
            sf,
            op: LogicOp::Or,
            invert: sub,
            set_flags: false,
            rd,
            rn: Reg::Zr,
            operand: if link {
                shifted
            } else {
                Operand::Shifted {
                    rm,
                    shift: Shift::Left,
                    amount: 0,
                }
            },
        },
        7 => Data::Move {
            rd,
            value: (below(1 << 16) as u64) << (16 * below(4)),
        },
        8 => Data::MoveKeep {
            sf,
            rd,
            value: below(1 << 16) as u16,
            shift: 16 * below(bits / 16) as u8,
        },
        9 => bitfield(BitfieldOp::Signed),
        10 => bitfield(BitfieldOp::Insert),
        11 => bitfield(BitfieldOp::Unsigned),
        12 => Data::Extract {
            sf,
            rd,
            rn,
            rm,
            lsb: amount,
        },
        13 => Data::AddSubCarry {
            sf,
            sub,
            set_flags,
            rd,
            rn,
            rm,
        },
        14 => Data::CompareIf {
            sf,
            sub,
            condition,
            otherwise: below(16) as u8,
            rn,
            operand: if link {
                Operand::Immediate(below(32) as u64)
            } else {
                Operand::Shifted {
                    rm,
                    shift: Shift::Left,
                    amount: 0,
                }
            },
        },
        15 => Data::Select {
            sf,
            condition,
            invert: sub,
            increment: link,
            rd,
            rn,
            rm,
        },
        16 => unary(sf, Bits::ReverseBits),
        17 => unary(sf, Bits::ReverseBytes { size: 1 }),
        18 => unary(sf, Bits::ReverseBytes { size: 2 }),
        19 => unary(true, Bits::ReverseBytes { size: 3 }),
        20 => unary(sf, Bits::LeadingZeros),
        21 => unary(sf, Bits::LeadingSigns),
        22 => Data::Divide {
            sf,
            signed: sub,
            rd,
            rn,
            rm,
        },
        23 => Data::ShiftBy {
            sf,
            shift,
            rd,
            rn,
            rm,
        },
        24 => Data::Multiply {
            sf,
            sub,
            rd,
            rn,
            rm,
            ra,
        },
        25 => Data::MultiplyLong {
            signed: link,
            sub,
            rd,
            rn,
            rm,
            ra,
        },
        26 => Data::MultiplyHigh {
            signed: sub,
            rd,
            rn,
            rm,
        },
        // 読み書き。書き戻しと重なる物と、組の 2 つが同じ読み込みは、解読の時点で kwemu に任せてある
        33 => {
            return Insn::ZeroBlock { address: rn };
        }
        34..=37 => {
            let vector = form >= 36;
            let pair = form % 2 == 1;
            let size = if vector { below(5) } else { below(4) } as u8;
            let op = [
                AccessOp::Store,
                AccessOp::Load,
                AccessOp::LoadSigned64,
                AccessOp::LoadSigned32,
            ][below(match (vector, size) {
                (true, _) | (_, 3) => 2,
                (_, 2) => 3,
                _ => 4,
            })];
            let (first, second) = (below(32) as u8, below(32) as u8);
            let data = match (vector, pair) {
                (true, true) => DataRegisters::VectorPair(first, second),
                (true, false) => DataRegisters::Vector(first),
                (false, true) => DataRegisters::GeneralPair(rd, rm),
                (false, false) => DataRegisters::General(rd),
            };
            let (base, offset) = (from, below(1 << 12) as i64 - (1 << 11));
            let address = match below(5) {
                0 => AddressMode::Offset { base, offset },
                1 => AddressMode::PreIndex { base, offset },
                2 => AddressMode::PostIndex { base, offset },
                3 => AddressMode::Literal { offset },
                _ => AddressMode::Indexed {
                    base,
                    index: ra,
                    extend: GuestExtend {
                        signed: sub,
                        size: if link { 3 } else { 2 },
                    },
                    amount: if set_flags { size } else { 0 },
                },
            };
            return Insn::Access(Access {
                op,
                size,
                data,
                address,
                aligned: form == 34 && sf,
            });
        }
        27 => {
            return Insn::Address {
                rd,
                page: sub,
                offset: if sub { offset << 10 } else { offset + 1 },
            };
        }
        28 => return Insn::BranchIf { condition, offset },
        29 => {
            return Insn::CompareBranch {
                sf,
                nonzero: sub,
                rt: rn,
                offset,
            };
        }
        30 => {
            return Insn::TestBranch {
                nonzero: sub,
                rt: rn,
                bit: below(64) as u8,
                offset,
            };
        }
        31 => {
            let value = [
                SystemValue::Counter,
                SystemValue::Constant(1_000_000_000),
                register(SystemRegister::Flags),
                register(SystemRegister::ThreadPointer),
                register(SystemRegister::Fpcr),
                register(SystemRegister::Fpsr),
            ][below(6)];
            return Insn::ReadSystem { rt: rd, value };
        }
        32 => {
            let register = [SystemRegister::Flags, SystemRegister::ThreadPointer][below(2)];
            return Insn::WriteSystem { rt: rn, register };
        }
        42..56 => return Insn::Float(any_float(form - 42, sf, sub, (rd, rn), below)),
        56 => {
            let register = [SystemRegister::Fpcr, SystemRegister::Fpsr][below(2)];
            return Insn::WriteSystem { rt: rn, register };
        }
        57..67 => return Insn::Vector(any_vector(form - 57, sf, sub, (rd, rn), below)),
        67 => return Insn::Vector(Vector::Arithmetic(any_arithmetic(below))),
        68..70 => {
            let size = below(4) as u8;
            let count = 1 + below(4) as u8;
            let (shape, size) = match (form, link) {
                (68, false) => (Shape::Whole { q: sf }, size),
                (68, true) if count > 1 => (Shape::Interleaved { q: sf || size == 3 }, size),
                (69, false) => (
                    Shape::One {
                        index: below(16 >> size) as u8,
                    },
                    size,
                ),
                _ => (Shape::Replicate { q: sf }, size),
            };
            return Insn::Structure(Structure {
                load: sub || matches!(shape, Shape::Replicate { .. }),
                shape,
                size,
                first: below(32) as u8,
                count,
                base: from,
                advance: match below(3) {
                    0 => None,
                    1 => Some(Advance::Bytes),
                    _ if rm == Reg::Zr => Some(Advance::Bytes),
                    _ => Some(Advance::Register(rm)),
                },
            });
        }
        70..78 => return Insn::FloatVector(any_float_vector(form - 70, below)),
        78 | 79 => return Insn::Crypto(any_crypto(below)),
        38 => Data::Crc32 {
            castagnoli: sub,
            size: below(4) as u8,
            rd,
            rn,
            rm,
        },
        39 if below(8) == 0 => return Insn::ClearExclusive,
        39 => {
            return Insn::Exclusive {
                op: if sub {
                    ExclusiveOp::Load
                } else {
                    ExclusiveOp::Store { status: ra }
                },
                size: if link { 2 + below(2) } else { below(4) } as u8,
                data: if link {
                    DataRegisters::GeneralPair(rd, rm)
                } else {
                    DataRegisters::General(rd)
                },
                base: from,
            };
        }
        40 => {
            return Insn::Atomic {
                op: ATOMICS[below(ATOMICS.len())],
                size: below(4) as u8,
                rs: rm,
                rt: rd,
                base: from,
            };
        }
        41 => {
            let pair = |first| match first {
                Reg::X(number @ 0..30) => {
                    DataRegisters::GeneralPair(Reg::X(number & !1), Reg::X(number | 1))
                }
                _ => DataRegisters::GeneralPair(Reg::X(30), Reg::Zr),
            };
            return Insn::CompareSwap {
                size: if link { 2 + below(2) } else { below(4) } as u8,
                expected: if link {
                    pair(rm)
                } else {
                    DataRegisters::General(rm)
                },
                new: if link {
                    pair(rd)
                } else {
                    DataRegisters::General(rd)
                },
                base: from,
            };
        }
        _ => {
            return match below(4) {
                0 => Insn::Branch { link, offset },
                1 => Insn::BranchRegister { link, rn },
                2 => Insn::Syscall,
                _ => Insn::Nop,
            };
        }
    })
}

fn any_vector(
    form: usize,
    q: bool,
    flag: bool,
    (gd, gn): (Reg, Reg),
    below: &mut dyn FnMut(usize) -> usize,
) -> Vector {
    let [rd, rn] = [(); 2].map(|()| below(32) as u8);
    // 元と先が重なる物も作る
    let rm = [rd, rn, below(32) as u8][below(3)];
    let size = below(4) as u8;
    let mut element = |register, size: u8| Element {
        register,
        size,
        index: below(16 >> size) as u8,
    };
    let (to, from) = (element(rd, size), element(rn, size));
    let source = if flag {
        ElementSource::General(gn)
    } else {
        ElementSource::Element(from)
    };
    let value = [0, u64::MAX, 0x00ff_00ff_00ff_00ff, 0xa5a5_a5a5_a5a5_a5a5][below(4)];
    match form {
        0 => match below(3) {
            0 => Vector::Constant { q, rd, value },
            1 => Vector::ChangeBits {
                q,
                clear: flag,
                rd,
                value,
            },
            _ => Vector::Scalar { rd, from },
        },
        1 => Vector::Duplicate {
            q: q || size == 3,
            size,
            rd,
            from: source,
        },
        2 => Vector::Insert { to, from: source },
        3 => Vector::ToGeneral {
            signed: flag && size < 3,
            sf: if flag { q || size == 2 } else { size == 3 },
            rd: gd,
            from,
        },
        4 => Vector::Logic {
            q,
            op: [
                VectorLogic::And,
                VectorLogic::AndNot,
                VectorLogic::Or,
                VectorLogic::OrNot,
                VectorLogic::Xor,
                VectorLogic::Select,
                VectorLogic::InsertTrue,
                VectorLogic::InsertFalse,
            ][below(8)],
            rd,
            rn,
            rm,
        },
        5 if flag => Vector::Not { q, rd, rn },
        5 => Vector::ReverseBits { q, rd, rn },
        6 => {
            let container = 1 + below(3) as u8;
            Vector::Reverse {
                q,
                size: below(container.into()) as u8,
                container,
                rd,
                rn,
            }
        }
        7 => Vector::Extract {
            q,
            rd,
            rn,
            rm,
            start: below(if q { 16 } else { 8 }) as u8,
        },
        8 => Vector::Permute {
            q: q || size == 3,
            op: [PermuteOp::Zip, PermuteOp::Unzip, PermuteOp::Transpose][below(3)],
            second: flag,
            size,
            rd,
            rn,
            rm,
        },
        _ => Vector::Lookup {
            q,
            keep: flag,
            count: 1 + below(4) as u8,
            rd,
            rn,
            rm,
        },
    }
}

/// ベクトルの整数の計算。符号のない組は、作らない
fn any_arithmetic(below: &mut dyn FnMut(usize) -> usize) -> Arithmetic {
    let [rd, rn] = [(); 2].map(|()| below(32) as u8);
    let rm = [rd, rn, below(32) as u8][below(3)];
    let [q, signed, flag] = [(); 3].map(|()| below(2) == 0);
    let lanes = [Lanes::One, Lanes::Half, Lanes::Full][below(3)];
    let part = [Part::One, Part::Low, Part::High][below(3)];
    // 8 バイトがない演算の大きさ
    let small = below(3) as u8;
    let place = |size: u8, index: usize| {
        LaneOperand::Element(Element {
            register: rm,
            size,
            index: (index % (16 >> size)) as u8,
        })
    };
    let (register, index) = (LaneOperand::Register(rm), below(16));
    match below(11) {
        0..3 => {
            let any = [
                LaneOp::Add,
                LaneOp::Subtract,
                LaneOp::SaturatingAdd { signed },
                LaneOp::SaturatingSubtract { signed },
                LaneOp::Compare(LaneCompare::Equal),
                LaneOp::Compare(LaneCompare::AnyBit),
                LaneOp::Compare(LaneCompare::Greater { signed }),
                LaneOp::Compare(LaneCompare::GreaterOrEqual { signed }),
            ];
            let narrow = [
                LaneOp::HalvingAdd {
                    signed,
                    round: flag,
                },
                LaneOp::HalvingSubtract { signed },
                LaneOp::Maximum { signed },
                LaneOp::Minimum { signed },
                LaneOp::Difference {
                    signed,
                    accumulate: flag,
                },
            ];
            let multiply = [
                LaneOp::Multiply,
                LaneOp::MultiplyAdd,
                LaneOp::MultiplySubtract,
                LaneOp::DoublingHigh { round: flag },
            ];
            let (op, size, rm) = match below(5) {
                0 => (any[below(8)], below(4) as u8, register),
                1 => (narrow[below(5)], small, register),
                2 => {
                    let size = 1 + below(2) as u8;
                    let rm = if flag { register } else { place(size, index) };
                    (multiply[below(4)], size, rm)
                }
                3 => (
                    LaneOp::ShiftBy {
                        signed,
                        round: flag,
                        saturate: q,
                    },
                    below(4) as u8,
                    register,
                ),
                _ if flag => (LaneOp::Multiply, 0, register),
                _ => (LaneOp::MultiplyPolynomial, 0, register),
            };
            Arithmetic::Binary {
                lanes,
                size,
                op,
                rd,
                rn,
                rm,
            }
        }
        3 => {
            let extremes = [PairOp::Maximum { signed }, PairOp::Minimum { signed }];
            let (op, size) = match below(3) {
                2 => (PairOp::Add, below(4) as u8),
                op => (extremes[op], small),
            };
            Arithmetic::Pairwise {
                q: q || size == 3,
                size,
                op,
                rd,
                rn,
                rm,
            }
        }
        4 => {
            let zero = [
                ZeroCompare::Greater,
                ZeroCompare::GreaterOrEqual,
                ZeroCompare::Equal,
                ZeroCompare::LessOrEqual,
                ZeroCompare::Less,
            ][below(5)];
            let (op, size) = match below(7) {
                0 => (LaneUnary::LeadingSigns, small),
                1 => (LaneUnary::LeadingZeros, small),
                2 => (LaneUnary::CountOnes, 0),
                3 => (LaneUnary::Absolute { saturate: flag }, below(4) as u8),
                4 => (LaneUnary::Negate { saturate: flag }, below(4) as u8),
                5 => (LaneUnary::CompareZero(zero), below(4) as u8),
                _ => (LaneUnary::Accumulate { signed }, below(4) as u8),
            };
            Arithmetic::Unary {
                lanes,
                size,
                op,
                rd,
                rn,
            }
        }
        5 => {
            let size = below(4) as u8;
            let bits = 8 << size;
            let op = [
                LaneShift::Right {
                    signed,
                    round: flag,
                    accumulate: q,
                },
                LaneShift::Left,
                LaneShift::InsertRight,
                LaneShift::InsertLeft,
                LaneShift::SaturatingLeft {
                    from: signed || flag,
                    to: signed,
                },
            ][below(5)];
            let right = matches!(op, LaneShift::Right { .. } | LaneShift::InsertRight);
            // 端の量も試す
            let amount = [0, bits - 1, below(bits)][below(3)];
            Arithmetic::Shift {
                lanes,
                size,
                op,
                amount: (amount + usize::from(right)) as u8,
                rd,
                rn,
            }
        }
        6 if flag => Arithmetic::AddPairs {
            q,
            size: small,
            signed,
            accumulate: below(2) == 0,
            rd,
            rn,
        },
        6 => {
            let (op, size) = [
                (AcrossOp::Add, [small, 3][below(2)]),
                (AcrossOp::AddLong { signed }, small),
                (AcrossOp::Maximum { signed }, small),
                (AcrossOp::Minimum { signed }, small),
            ][below(4)];
            Arithmetic::Across {
                q: q || size >= 2,
                size,
                op,
                rd,
                rn,
            }
        }
        7 | 8 => {
            let plain = [
                WidenOp::Add,
                WidenOp::AddWide,
                WidenOp::Subtract,
                WidenOp::SubtractWide,
                WidenOp::Difference { accumulate: flag },
            ];
            let multiply = [
                WidenOp::Multiply,
                WidenOp::MultiplyAdd,
                WidenOp::MultiplySubtract,
            ];
            let doubling = [
                WidenOp::Doubling,
                WidenOp::DoublingAdd,
                WidenOp::DoublingSubtract,
            ];
            let middle = 1 + below(2) as u8;
            let (op, size, signed) = match below(4) {
                0 => (plain[below(5)], small, signed),
                1 => (multiply[below(3)], small, signed),
                2 => (doubling[below(3)], middle, true),
                _ => (WidenOp::Polynomial, 0, false),
            };
            let element = size > 0 && flag && (multiply.contains(&op) || doubling.contains(&op));
            Arithmetic::Widen {
                source: if part == Part::One && !doubling.contains(&op) {
                    Part::Low
                } else {
                    part
                },
                size,
                signed,
                op,
                rd,
                rn,
                rm: if element {
                    place(size, index)
                } else {
                    register
                },
            }
        }
        9 if q => Arithmetic::WidenShift {
            high: flag,
            size: small,
            signed,
            amount: below(1 + (8 << small)) as u8,
            rd,
            rn,
        },
        9 => Arithmetic::NarrowHigh {
            high: flag,
            size: small,
            sub: signed,
            round: below(2) == 0,
            rd,
            rn,
            rm,
        },
        _ if below(4) == 0 => Arithmetic::Dot {
            q,
            signed,
            rd,
            rn,
            rm: if flag { register } else { place(2, index) },
        },
        _ => {
            let amount = below(1 + (8 << small)) as u8;
            let to = signed && !flag;
            Arithmetic::Narrow {
                result: part,
                size: small,
                amount,
                round: q && amount > 0,
                op: if part != Part::One && below(3) == 0 {
                    NarrowOp::Truncate
                } else {
                    NarrowOp::Saturate { from: signed, to }
                },
                rd,
                rn,
            }
        }
    }
}

fn any_float(
    form: usize,
    double: bool,
    flag: bool,
    (gd, gn): (Reg, Reg),
    below: &mut dyn FnMut(usize) -> usize,
) -> Float {
    let [rd, rn, rm, ra] = [(); 4].map(|()| below(32) as u8);
    let (sf, unsigned) = (below(2) == 0, below(2) == 0);
    let condition = below(16) as u8;
    let place = [Place::Low32, Place::Low64, Place::High64][below(3)];
    let rounding = [
        Rounding::Nearest,
        Rounding::Up,
        Rounding::Down,
        Rounding::Zero,
        Rounding::NearestAway,
        Rounding::Current,
    ][below(6)];
    let vector = below(3) == 0;
    let fraction = if vector || flag {
        0
    } else {
        1 + below(if sf { 64 } else { 32 }) as u8
    };
    match form {
        0 => Float::Constant {
            rd,
            value: 0x3ff0_0000_0000_0000,
        },
        1 => Float::Sign {
            double,
            op: [SignOp::Copy, SignOp::Absolute, SignOp::Negate][below(3)],
            rd,
            rn,
        },
        2 => Float::FromGeneral { place, rd, rn: gn },
        3 => Float::ToGeneral { place, rd: gd, rn },
        4 => Float::Select {
            double,
            condition,
            rd,
            rn,
            rm,
        },
        5 => Float::Binary {
            double,
            op: [
                BinaryOp::Multiply,
                BinaryOp::Divide,
                BinaryOp::Add,
                BinaryOp::Subtract,
                BinaryOp::Maximum,
                BinaryOp::Minimum,
                BinaryOp::MaximumNumber,
                BinaryOp::MinimumNumber,
                BinaryOp::MultiplyNegate,
            ][below(9)],
            rd,
            rn,
            rm,
        },
        6 => Float::SquareRoot { double, rd, rn },
        7 => Float::MultiplyAdd {
            double,
            negate_product: flag,
            negate_addend: sf,
            rd,
            rn,
            rm,
            ra,
        },
        8 => Float::Compare {
            double,
            signal: flag,
            rn,
            rm: sf.then_some(rm),
        },
        9 => Float::CompareIf {
            double,
            signal: flag,
            condition,
            otherwise: below(16) as u8,
            rn,
            rm,
        },
        10 => {
            let (from, to) = [
                (Format::Half, Format::Single),
                (Format::Half, Format::Double),
                (Format::Single, Format::Half),
                (Format::Single, Format::Double),
                (Format::Double, Format::Half),
                (Format::Double, Format::Single),
            ][below(6)];
            Float::Convert { from, to, rd, rn }
        }
        11 => Float::Round {
            double,
            rounding,
            exact: rounding == Rounding::Current && flag,
            rd,
            rn,
        },
        12 if below(6) == 0 => Float::ToJavaScript { rd: gd, rn },
        12 => Float::ToInteger {
            double,
            rounding: if fraction > 0 || rounding == Rounding::Current {
                Rounding::Zero
            } else {
                rounding
            },
            unsigned,
            sf: if vector { double } else { sf },
            fraction,
            rd: if vector {
                IntegerRegister::Vector(rd)
            } else {
                IntegerRegister::General(gd)
            },
            rn,
        },
        _ => Float::FromInteger {
            double,
            unsigned,
            sf: if vector { double } else { sf },
            fraction,
            rd,
            rn: if vector {
                IntegerRegister::Vector(rn)
            } else {
                IntegerRegister::General(gn)
            },
        },
    }
}

/// ベクトルの浮動小数点
fn any_float_vector(form: usize, below: &mut dyn FnMut(usize) -> usize) -> FloatVector {
    let [rd, rn] = [(); 2].map(|()| below(32) as u8);
    let rm = [rd, rn, below(32) as u8][below(3)];
    let [double, flag, other] = [(); 3].map(|()| below(2) == 0);
    let lanes = match below(3) {
        0 => Lanes::One,
        1 if !double => Lanes::Half,
        _ => Lanes::Full,
    };
    let basic = [
        BinaryOp::Add,
        BinaryOp::Subtract,
        BinaryOp::Multiply,
        BinaryOp::Divide,
        BinaryOp::Maximum,
        BinaryOp::Minimum,
        BinaryOp::MaximumNumber,
        BinaryOp::MinimumNumber,
    ][below(8)];
    let rounding = [
        Rounding::Nearest,
        Rounding::Up,
        Rounding::Down,
        Rounding::Zero,
        Rounding::NearestAway,
        Rounding::Current,
    ][below(6)];
    let fraction = if flag {
        0
    } else {
        1 + below(if double { 64 } else { 32 }) as u8
    };
    match form {
        0..4 => {
            let size = 2 + u8::from(double);
            let element = LaneOperand::Element(Element {
                register: rm,
                size,
                index: below(16 >> size) as u8,
            });
            let (op, by_element) = match form {
                0 => (FloatLaneOp::Basic(basic), basic == BinaryOp::Multiply),
                1 => (FloatLaneOp::MultiplyAdd { negate: other }, true),
                2 => {
                    let compare = [
                        FloatCompare::Equal,
                        FloatCompare::GreaterOrEqual,
                        FloatCompare::Greater,
                    ][below(3)];
                    let absolute = other && compare != FloatCompare::Equal;
                    (FloatLaneOp::Compare { compare, absolute }, false)
                }
                _ => match below(4) {
                    0 => (FloatLaneOp::MultiplyExtended, true),
                    1 => (FloatLaneOp::Difference, false),
                    2 => (FloatLaneOp::ReciprocalStep, false),
                    _ => (FloatLaneOp::ReciprocalRootStep, false),
                },
            };
            FloatVector::Binary {
                lanes,
                double,
                op,
                rd,
                rn,
                rm: if by_element && flag {
                    element
                } else {
                    LaneOperand::Register(rm)
                },
            }
        }
        4 if flag => FloatVector::Pairwise {
            q: double || other,
            double,
            op: basic,
            rd,
            rn,
            rm,
        },
        4 => FloatVector::Across {
            lanes: if double || other {
                Lanes::Full
            } else {
                Lanes::Half
            },
            double,
            op: [
                BinaryOp::Maximum,
                BinaryOp::Minimum,
                BinaryOp::MaximumNumber,
                BinaryOp::MinimumNumber,
            ][below(4)],
            rd,
            rn,
        },
        5 | 6 => FloatVector::Unary {
            lanes,
            double,
            op: match (form, below(4)) {
                (5, 0) => FloatLaneUnary::Sign(if flag {
                    SignOp::Absolute
                } else {
                    SignOp::Negate
                }),
                (5, 1) => FloatLaneUnary::SquareRoot,
                (5, 2) => FloatLaneUnary::CompareZero(
                    [
                        ZeroCompare::Greater,
                        ZeroCompare::GreaterOrEqual,
                        ZeroCompare::Equal,
                        ZeroCompare::LessOrEqual,
                        ZeroCompare::Less,
                    ][below(5)],
                ),
                (5, _) => FloatLaneUnary::Round {
                    rounding,
                    exact: rounding == Rounding::Current && flag,
                },
                (_, 0) => FloatLaneUnary::FromInteger {
                    unsigned: other,
                    fraction,
                },
                _ => FloatLaneUnary::ToInteger {
                    rounding: if fraction > 0 || rounding == Rounding::Current {
                        Rounding::Zero
                    } else {
                        rounding
                    },
                    unsigned: other,
                    fraction,
                },
            },
            rd,
            rn,
        },
        _ if flag => FloatVector::Lengthen {
            high: other,
            from: if double { Format::Single } else { Format::Half },
            rd,
            rn,
        },
        _ => FloatVector::Shorten {
            high: other,
            from: if double {
                Format::Double
            } else {
                Format::Single
            },
            rd,
            rn,
        },
    }
}

fn any_crypto(below: &mut dyn FnMut(usize) -> usize) -> Crypto {
    let [rd, rn, ra] = [(); 3].map(|()| below(32) as u8);
    let rm = [rd, rn, below(32) as u8][below(3)];
    let second = below(2) == 0;
    match below(16) {
        0 | 1 => Crypto::Aes {
            op: [
                AesOp::Encrypt,
                AesOp::Decrypt,
                AesOp::MixColumns,
                AesOp::InverseMixColumns,
            ][below(4)],
            rd,
            rn,
        },
        2 => Crypto::Multiply {
            high: second,
            rd,
            rn,
            rm,
        },
        3 => Crypto::Sha1Hash {
            op: [Sha1Op::Choose, Sha1Op::Parity, Sha1Op::Majority][below(3)],
            rd,
            rn,
            rm,
        },
        4 => Crypto::Sha1Rotate { rd, rn },
        5 => Crypto::Sha1Start { rd, rn, rm },
        6 => Crypto::Sha1Finish { rd, rn },
        7 => Crypto::Sha256Hash { second, rd, rn, rm },
        8 => Crypto::Sha256Start { rd, rn },
        9 => Crypto::Sha256Finish { rd, rn, rm },
        10 => Crypto::Sha512Hash { second, rd, rn, rm },
        11 => Crypto::Sha512Start { rd, rn },
        12 => Crypto::Sha512Finish { rd, rn, rm },
        13 if second => Crypto::ExclusiveOr { rd, rn, rm, ra },
        13 => Crypto::ClearExclusiveOr { rd, rn, rm, ra },
        14 => Crypto::RotateExclusiveOr { rd, rn, rm },
        _ => Crypto::ExclusiveOrRotate {
            rd,
            rn,
            rm,
            amount: below(64) as u8,
        },
    }
}

/// ブロックを終える物は少なくする
pub fn random_insn(below: &mut dyn FnMut(usize) -> usize) -> Insn {
    let form = match below(4 * FORMS) {
        0 => FORMS - 1,
        other => other % (FORMS - 1),
    };
    any(form, below)
}

/// 全ての形を、欄を変えて何度か
pub fn one_of_each() -> Vec<Insn> {
    samples(40)
}

/// `arithmetic` は、1 つの形に多くの演算がある、ベクトルの整数の計算の数
fn samples(arithmetic: usize) -> Vec<Insn> {
    let mut state = 0x53_u64;
    let mut below = |limit: usize| {
        state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
        (state >> 33) as usize % limit
    };
    (0..FORMS)
        // 浮動小数点とベクトルは、1 つの形に多くの演算がある
        .flat_map(|form| {
            let many = (42..56).contains(&form) || (57..80).contains(&form);
            let count = if form == 67 {
                arithmetic
            } else if many {
                12
            } else {
                6
            };
            vec![form; count]
        })
        .map(|form| any(form, &mut below))
        .collect()
}

/// どの命令も、ブロックの始め、途中、終わりに置けて、1 命令ごとに引く版でも検証器を通る。
#[test]
fn every_instruction_passes_the_verifier() {
    let set = Insn::Data(Data::AddSub {
        sf: true,
        sub: false,
        set_flags: true,
        rd: Reg::Zr,
        rn: Reg::X(1),
        operand: Operand::Immediate(1),
    });
    let read = Insn::BranchIf {
        condition: 8,
        offset: 64,
    };
    for insn in samples(1500) {
        assert!(supports(&insn), "{insn:?}");
        for before in [&[][..], &[Insn::Nop], &[set]] {
            for after in [&[][..], &[read], &[set], &[Insn::Nop; 3]] {
                if insn.ends_block() && !after.is_empty() {
                    continue;
                }
                let insns = [before, &[insn], after].concat();
                for metered in [false, true] {
                    check(PC, &translate(PC, &insns, metered));
                }
            }
        }
    }
}

/// 命令セットの拡張がないホストでは、それが要る命令だけを kwemu に任せる。
#[test]
fn missing_host_features_leave_instructions_to_kwemu() {
    let all = Processor::ALL;
    let supports = |processor: Processor, insn: &Insn| match insn {
        Insn::Float(float) => processor.supports(float),
        Insn::Vector(vector) => processor.supports_vector(vector),
        Insn::FloatVector(float) => processor.supports_float_vector(float),
        Insn::Crypto(crypto) => processor.supports_crypto(crypto),
        _ => true,
    };
    let insns = samples(1500);
    assert!(insns.iter().all(|insn| supports(all, insn)));
    // 残した拡張だけで動くことを、作った機械語で確かめる
    for processor in [
        Processor { aes: false, ..all },
        Processor {
            pclmulqdq: false,
            ..all
        },
        Processor { sha: false, ..all },
        Processor {
            ssse3: false,
            ..all
        },
        Processor {
            sse4_1: false,
            ..all
        },
        Processor { fma: false, ..all },
        Processor { f16c: false, ..all },
    ] {
        let mut left = 0;
        for insn in &insns {
            let code = translate(PC, &[*insn], false).code;
            let mut runs = true;
            let mut at = 0;
            while at < code.len() {
                let decoded = decode(&code, at).unwrap();
                runs &= processor.runs(&decoded.inst);
                at = decoded.end;
            }
            assert_eq!(supports(processor, insn), runs, "{processor:?} {insn:?}");
            left += usize::from(!runs);
        }
        assert!(left > 0, "{processor:?}");
    }
}

/// FPCR の丸めの 4 つと、MXCSR のフラグ。
#[test]
fn rounding_and_flags_are_converted() {
    for (rounding, expected) in [(0, 0x1f80), (1, 0x5f80), (2, 0x3f80), (3, 0x7f80)] {
        // 他のビットは関係ない
        assert_eq!(mxcsr(rounding << 22), expected);
        assert_eq!(mxcsr(rounding << 22 | 0x0700_0000), expected);
    }
    // IE、DE、ZE、OE、UE、PE
    for (bit, flag) in [(0, 1), (1, 0), (2, 2), (3, 4), (4, 8), (5, 16)] {
        assert_eq!(fp_flags(0x7f80 | 1 << bit), flag);
    }
}

/// 1 つのブロックで一番長くなる物も、長さの上限に収まる。
#[test]
fn the_longest_blocks_fit() {
    let longest = Insn::Data(Data::Crc32 {
        castagnoli: false,
        size: 3,
        rd: Reg::X(4),
        rn: Reg::X(5),
        rm: Reg::X(6),
    });
    let widest = |load, shape| {
        Insn::Structure(Structure {
            load,
            shape,
            size: 0,
            first: 0,
            count: 4,
            base: Reg::X(4),
            advance: Some(Advance::Register(Reg::X(5))),
        })
    };
    let structures = [false, true].map(|load| widest(load, Shape::Interleaved { q: true }));
    let lookup = Insn::Vector(Vector::Lookup {
        q: true,
        keep: true,
        count: 4,
        rd: 31,
        rn: 30,
        rm: 29,
    });
    // sqrdmulh v3.8h, v1.8h, v15.h[7] と、fmulx v3.4s, v1.4s, v2.4s
    let multiplies = [0x4f7f_d823, 0x4e22_dc23]
        .map(|word| crate::decode::decode(word, crate::features::Features::NONE).unwrap());
    let longest = [longest, lookup].into_iter().chain(multiplies);
    let longest = longest.chain(structures);
    for insn in samples(1500).into_iter().chain(longest) {
        let count = if insn.ends_block() { 1 } else { MAX_INSNS };
        for metered in [false, true] {
            let translation = translate(PC, &vec![insn; count], metered);
            check(PC, &translation);
            let bytes = translation.code.len();
            assert!(bytes < crate::block::MAX_CODE / 8 * 5, "{bytes} {insn:?}");
        }
    }
}

/// 読まれないフラグは書かず、読まれうる物は必ず書く。
#[test]
fn flags_are_stored_only_when_needed() {
    const CMP: u32 = 0xeb01_001f; // cmp x0, x1
    const BEQ: u32 = 0x5400_0100; // b.eq .+32
    const BEQ_NEXT: u32 = 0x5400_0040; // b.eq .+8
    const MOV: u32 = 0xaa02_03e4; // mov x4, x2
    const ADD: u32 = 0x8b02_0064; // add x4, x3, x2
    const CSEL: u32 = 0x9a82_0064; // csel x4, x3, x2, eq
    const CCMP: u32 = 0xfa41_0840; // ccmp x2, #1, #0, eq
    const ADCS: u32 = 0xba02_0064; // adcs x4, x3, x2
    const CBZ: u32 = 0xb400_0100; // cbz x0, .+32
    const FADD: u32 = 0x4e23_d441; // fadd v1.4s, v2.4s, v3.4s
    const FNEG: u32 = 0x6ea0_f823; // fneg v3.4s, v1.4s
    const RET: u32 = 0xd65f_03c0;
    for (words, stores) in [
        (&[CMP, RET][..], 1),
        (&[CMP, CMP, RET], 1),
        (&[CMP, ADD, CMP, RET], 1),
        (&[CMP, ADD, RET], 1),
        (&[CMP, MOV, CSEL, RET], 1),
        (&[CMP, CCMP, CSEL, RET], 1),
        (&[CMP, ADCS, RET], 1),
        (&[CMP, CBZ, CMP, RET], 2),
        (&[CMP, BEQ, CMP, RET], 2),
        // 途中で kwemu に任せうる物の前では、状態になければならない
        (&[CMP, FADD, CMP, RET], 2),
        (&[CMP, FNEG, CMP, RET], 1),
        // 飛び越した先では、どちらから来ても状態にある
        (&[CMP, BEQ_NEXT, MOV, CSEL, RET], 2),
        (&[ADD, RET], 0),
    ] {
        let insns: Vec<_> = words
            .iter()
            .map(|word| crate::decode::decode(*word, crate::features::Features::NONE).unwrap())
            .collect();
        let translation = translate(PC, &insns, false);
        check(PC, &translation);
        let mut found = 0;
        let mut at = 0;
        while at < translation.code.len() {
            let decoded = decode(&translation.code, at).unwrap();
            let mem = field(state::FLAGS);
            found += u32::from(matches!(decoded.inst, Inst::Store { mem: to, .. } if to == mem));
            at = decoded.end;
        }
        assert_eq!(found, stores, "{words:x?}");
    }
}

/// どの演算の後の、どの条件も、NZCV で決まる条件と同じになる。
#[test]
fn conditions_of_live_flags_match_the_guest() {
    for kind in [Kind::Add, Kind::Sub, Kind::Logic] {
        for condition in 0..16 {
            for flags in 0..16_u32 {
                let [sf, zf, cf, of] = [3, 2, 1, 0].map(|bit| flags >> bit & 1 != 0);
                if kind == Kind::Logic && (cf || of) {
                    continue; // どちらも 0 になる
                }
                let carry = cf != (kind == Kind::Sub);
                let base = match condition >> 1 {
                    0 => zf,
                    1 => carry,
                    2 => sf,
                    3 => of,
                    4 => carry && !zf,
                    5 => sf == of,
                    6 => !zf && sf == of,
                    _ => true,
                };
                let expected = base != (condition & 1 == 1) || condition == 15;
                let actual = match test_of(kind, condition) {
                    None => {
                        assert_eq!((kind, condition >> 1), (Kind::Add, 4));
                        continue; // CF を反転して、引き算と同じにする
                    }
                    Some(Test::Always) => true,
                    Some(Test::Never) => false,
                    Some(Test::If(cond)) => match cond {
                        Cond::Overflow => of,
                        Cond::NotOverflow => !of,
                        Cond::Below => cf,
                        Cond::AboveOrEqual => !cf,
                        Cond::Equal => zf,
                        Cond::NotEqual => !zf,
                        Cond::BelowOrEqual => cf || zf,
                        Cond::Above => !cf && !zf,
                        Cond::Sign => sf,
                        Cond::NotSign => !sf,
                        Cond::Parity | Cond::NotParity => panic!("ゲストの条件にはない"),
                        Cond::Less => sf != of,
                        Cond::GreaterOrEqual => sf == of,
                        Cond::LessOrEqual => zf || sf != of,
                        Cond::Greater => !zf && sf == of,
                    },
                };
                assert_eq!(actual, expected, "{kind:?} {condition} {flags:04b}");
            }
        }
    }
}

#[test]
fn flags_survive_the_conversion() {
    for bits in 0..16 {
        let nzcv = bits << 28;
        assert_eq!(unpack_flags(pack_flags(nzcv)), nzcv);
        // LAHF は、他のビットにも値を置く
        assert_eq!(unpack_flags(pack_flags(nzcv) | !0xc101), nzcv);
        assert_eq!(pack_flags(nzcv | 0x0fff_ffff), pack_flags(nzcv));
    }
    // LAHF の SF、ZF、CF (C の逆) と、SETO AL
    assert_eq!(pack_flags(0b1111 << 28), 0x80_00 | 0x40_00 | 1);
    assert_eq!(pack_flags(0), 0x01_00);
}
