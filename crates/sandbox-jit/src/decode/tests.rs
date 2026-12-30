use super::*;
use crate::insn::Reg::{Sp, X, Zr};

const ALL: Features = Features::from_bits(u64::MAX);

/// 符号はアセンブラで作った物
fn assert_data(expected: &[(u32, Data)]) {
    for (word, data) in expected {
        assert_eq!(decode(*word, ALL), Some(Insn::Data(*data)), "{word:#010x}");
    }
}

fn assert_insns(expected: &[(u32, Insn)]) {
    for (word, insn) in expected {
        assert_eq!(decode(*word, ALL), Some(*insn), "{word:#010x}");
    }
}

#[test]
fn addition_and_logic() {
    let shifted = |rm, shift, amount| Operand::Shifted {
        rm: X(rm),
        shift,
        amount,
    };
    let extended = |rm, signed, size, amount| Operand::Extended {
        rm: X(rm),
        extend: Extend { signed, size },
        amount,
    };
    let add_sub = |sf, sub, set_flags, rd, rn, operand| Data::AddSub {
        sf,
        sub,
        set_flags,
        rd,
        rn,
        operand,
    };
    let logic = |sf, op, invert, set_flags, rd, rn, operand| Data::Logic {
        sf,
        op,
        invert,
        set_flags,
        rd,
        rn,
        operand,
    };
    let immediate = Operand::Immediate;
    use LogicOp::{And, Or, Xor};
    assert_data(&[
        // add x0, sp, #0x123, lsl #12
        (
            0x91448fe0,
            add_sub(true, false, false, X(0), Sp, immediate(0x12_3000)),
        ),
        // subs wzr, w1, #5
        (
            0x7100143f,
            add_sub(false, true, true, Zr, X(1), immediate(5)),
        ),
        // add x2, x3, w4, sxtb #4
        (
            0x8b249062,
            add_sub(true, false, false, X(2), X(3), extended(4, true, 0, 4)),
        ),
        // sub sp, x5, x6
        (
            0xcb2660bf,
            add_sub(true, true, false, Sp, X(5), extended(6, false, 3, 0)),
        ),
        // neg w7, w8, asr #31
        (
            0x4b887fe7,
            add_sub(
                false,
                true,
                false,
                X(7),
                Zr,
                shifted(8, Shift::ArithmeticRight, 31),
            ),
        ),
        // and x0, x1, #0x5555555555555555
        (
            0x9200f020,
            logic(
                true,
                And,
                false,
                false,
                X(0),
                X(1),
                immediate(0x5555_5555_5555_5555),
            ),
        ),
        // orr wsp, w1, #0x80000001
        (
            0x3201043f,
            logic(false, Or, false, false, Sp, X(1), immediate(0x8000_0001)),
        ),
        // eor x0, x1, #0xfffffffffffffffe
        (
            0xd27ff820,
            logic(true, Xor, false, false, X(0), X(1), immediate(!1)),
        ),
        // tst x3, #0xff00
        (
            0xf2781c7f,
            logic(true, And, false, true, Zr, X(3), immediate(0xff00)),
        ),
        // bics w1, w2, w3, ror #7
        (
            0x6ae31c41,
            logic(
                false,
                And,
                true,
                true,
                X(1),
                X(2),
                shifted(3, Shift::RotateRight, 7),
            ),
        ),
        // sbc w1, w2, w3
        (
            0x5a030041,
            Data::AddSubCarry {
                sf: false,
                sub: true,
                set_flags: false,
                rd: X(1),
                rn: X(2),
                rm: X(3),
            },
        ),
        // ccmp x1, #31, #5, ne
        (
            0xfa5f1825,
            Data::CompareIf {
                sf: true,
                sub: true,
                condition: 1,
                otherwise: 5,
                rn: X(1),
                operand: immediate(31),
            },
        ),
        // ccmn w1, w2, #0, al
        (
            0x3a42e020,
            Data::CompareIf {
                sf: false,
                sub: false,
                condition: 14,
                otherwise: 0,
                rn: X(1),
                operand: shifted(2, Shift::Left, 0),
            },
        ),
    ]);
}

#[test]
fn moves_and_bits() {
    let bitfield = |sf, op, rotate, last| Data::Bitfield {
        sf,
        op,
        rd: X(1),
        rn: X(2),
        rotate,
        last,
    };
    let unary = |sf, op| Data::Unary {
        sf,
        op,
        rd: X(1),
        rn: X(2),
    };
    let (rd, rn, rm) = (X(1), X(2), X(3));
    let sf = true;
    assert_data(&[
        // movz x1, #0x1234, lsl #48
        (
            0xd2e24681,
            Data::Move {
                rd,
                value: 0x1234 << 48,
            },
        ),
        // movn w1, #1
        (
            0x12800021,
            Data::Move {
                rd,
                value: 0xffff_fffe,
            },
        ),
        // movn x1, #1, lsl #16
        (
            0x92a00021,
            Data::Move {
                rd,
                value: !0x1_0000,
            },
        ),
        // movk x1, #2, lsl #32
        (
            0xf2c00041,
            Data::MoveKeep {
                sf,
                rd,
                value: 2,
                shift: 32,
            },
        ),
        // sbfm x1, x2, #3, #60
        (0x9343f041, bitfield(true, BitfieldOp::Signed, 3, 60)),
        // bfm w1, w2, #31, #0
        (0x331f0041, bitfield(false, BitfieldOp::Insert, 31, 0)),
        // ubfm x1, x2, #63, #62
        (0xd37ff841, bitfield(true, BitfieldOp::Unsigned, 63, 62)),
        // extr x1, x2, x3, #63
        (
            0x93c3fc41,
            Data::Extract {
                sf,
                rd,
                rn,
                rm,
                lsb: 63,
            },
        ),
        // csneg w1, w2, w3, le
        (
            0x5a83d441,
            Data::Select {
                sf: false,
                condition: 13,
                invert: true,
                increment: true,
                rd,
                rn,
                rm,
            },
        ),
        // rbit x1, x2
        (0xdac00041, unary(true, UnaryOp::ReverseBits)),
        // rev32 x1, x2
        (0xdac00841, unary(true, UnaryOp::ReverseBytes { size: 2 })),
        // rev x1, x2
        (0xdac00c41, unary(true, UnaryOp::ReverseBytes { size: 3 })),
        // rev w1, w2
        (0x5ac00841, unary(false, UnaryOp::ReverseBytes { size: 2 })),
        // cls w1, w2
        (0x5ac01441, unary(false, UnaryOp::LeadingSigns)),
    ]);
}

#[test]
fn multiplication_and_division() {
    let (rd, rn, rm, ra) = (X(1), X(2), X(3), X(4));
    let sf = true;
    assert_data(&[
        // sdiv x1, x2, x3
        (
            0x9ac30c41,
            Data::Divide {
                sf,
                signed: true,
                rd,
                rn,
                rm,
            },
        ),
        // rorv x1, x2, x3
        (
            0x9ac32c41,
            Data::ShiftBy {
                sf,
                shift: Shift::RotateRight,
                rd,
                rn,
                rm,
            },
        ),
        // msub x1, x2, x3, x4
        (
            0x9b039041,
            Data::Multiply {
                sf,
                sub: true,
                rd,
                rn,
                rm,
                ra,
            },
        ),
        // umaddl x1, w2, w3, xzr
        (
            0x9ba37c41,
            Data::MultiplyLong {
                signed: false,
                sub: false,
                rd,
                rn,
                rm,
                ra: Zr,
            },
        ),
        // smulh x1, x2, x3
        (
            0x9b437c41,
            Data::MultiplyHigh {
                signed: true,
                rd,
                rn,
                rm,
            },
        ),
        // crc32x w1, w2, x3
        (
            0x9ac34c41,
            Data::Crc32 {
                castagnoli: false,
                size: 3,
                rd,
                rn,
                rm,
            },
        ),
        // crc32cb w1, w2, w3
        (
            0x1ac35041,
            Data::Crc32 {
                castagnoli: true,
                size: 0,
                rd,
                rn,
                rm,
            },
        ),
    ]);
}

#[test]
fn branches_and_addresses() {
    let address = |page, offset| Insn::Address {
        rd: X(1),
        page,
        offset,
    };
    let to = |link, rn| Insn::BranchRegister { link, rn: X(rn) };
    assert_insns(&[
        (0x70ffffe1, address(false, -1)),     // adr x1, #-1
        (0xf0ffffe1, address(true, -0x1000)), // adrp x1, #-0x1000
        // b #-4
        (
            0x17ffffff,
            Insn::Branch {
                link: false,
                offset: -4,
            },
        ),
        // bl #0x7fffffc
        (
            0x95ffffff,
            Insn::Branch {
                link: true,
                offset: 0x7ff_fffc,
            },
        ),
        // b.lt #8
        (
            0x5400004b,
            Insn::BranchIf {
                condition: 11,
                offset: 8,
            },
        ),
        // cbnz x1, #-0x100000
        (
            0xb5800001,
            Insn::CompareBranch {
                sf: true,
                nonzero: true,
                rt: X(1),
                offset: -0x10_0000,
            },
        ),
        // tbnz x3, #33, #-0x8000
        (
            0xb70c0003,
            Insn::TestBranch {
                nonzero: true,
                rt: X(3),
                bit: 33,
                offset: -0x8000,
            },
        ),
        // tbz w4, #1, #0x7ffc
        (
            0x360bffe4,
            Insn::TestBranch {
                nonzero: false,
                rt: X(4),
                bit: 1,
                offset: 0x7ffc,
            },
        ),
        (0xd61f0020, to(false, 1)),  // br x1
        (0xd63f03c0, to(true, 30)),  // blr x30
        (0xd65f03c0, to(false, 30)), // ret
        (0xd41fffe1, Insn::Syscall), // svc #0xffff
    ]);
}

#[test]
fn system_instructions() {
    let read = |value| Insn::ReadSystem { rt: X(1), value };
    let write = |rt, register| Insn::WriteSystem { rt, register };
    assert_insns(&[
        (0xd503201f, Insn::Nop),            // nop
        (0xd503207f, Insn::Nop),            // wfi
        (0xd503233f, Insn::Nop),            // paciasp
        (0xd5033bbf, Insn::Nop),            // dmb ish
        (0xd5033fdf, Insn::Nop),            // isb
        (0xf9800420, Insn::Nop),            // prfm pldl1keep, [x1, #8]
        (0xf89ff020, Insn::Nop),            // prfum pldl1keep, [x1, #-1]
        (0xd8000040, Insn::Nop),            // prfm pldl1keep, #8
        (0xd5033f5f, Insn::ClearExclusive), // clrex
        // mrs x1, tpidr_el0
        (
            0xd53bd041,
            read(SystemValue::Register(SystemRegister::ThreadPointer)),
        ),
        (0xd53be041, read(SystemValue::Counter)), // mrs x1, cntvct_el0
        (0xd53b0021, read(SystemValue::Constant(0x8444_c004))), // mrs x1, ctr_el0
        (0xd5380741, read(SystemValue::Constant(0))), // mrs x1, id_aa64mmfr2_el1
        (0xd51b4201, write(X(1), SystemRegister::Flags)), // msr nzcv, x1
        (0xd51b443f, write(Zr, SystemRegister::Fpsr)), // msr fpsr, xzr
        (0xd50b7421, Insn::ZeroBlock { address: X(1) }), // dc zva, x1
    ]);
}

#[test]
fn loads_and_stores() {
    use AccessOp::{Load, LoadSigned32, LoadSigned64, Store};
    use AddressMode::{Indexed, Literal, Offset, PostIndex, PreIndex};
    use DataRegisters::{General, GeneralPair, Vector, VectorPair};
    let access = |op, size, data, address| {
        Insn::Access(Access {
            op,
            size,
            data,
            address,
            aligned: false,
        })
    };
    let ordered = |op, size, base| {
        Insn::Access(Access {
            op,
            size,
            data: General(X(1)),
            address: Offset { base, offset: 0 },
            aligned: true,
        })
    };
    let base = X(2);
    let one = General(X(1));
    let indexed = |index, signed, size, amount| Indexed {
        base,
        index: X(index),
        extend: Extend { signed, size },
        amount,
    };
    assert_insns(&[
        // ldrb w1, [x2, #4095]
        (
            0x397ffc41,
            access(Load, 0, one, Offset { base, offset: 4095 }),
        ),
        // ldrsh x1, [x2], #-256
        (
            0x78900441,
            access(LoadSigned64, 1, one, PostIndex { base, offset: -256 }),
        ),
        // ldrsb w1, [x2, #255]!
        (
            0x38cffc41,
            access(LoadSigned32, 0, one, PreIndex { base, offset: 255 }),
        ),
        // str x1, [sp, #-16]!
        (
            0xf81f0fe1,
            access(
                Store,
                3,
                one,
                PreIndex {
                    base: Sp,
                    offset: -16,
                },
            ),
        ),
        // ldr x1, [x2, w3, sxtw #3]
        (0xf863d841, access(Load, 3, one, indexed(3, true, 2, 3))),
        // strh w1, [x2, x3]
        (0x78236841, access(Store, 1, one, indexed(3, false, 3, 0))),
        // ldtrsw x1, [x2, #4]
        (
            0xb8804841,
            access(LoadSigned64, 2, one, Offset { base, offset: 4 }),
        ),
        // ldr q1, [x2, #65520]
        (
            0x3dfffc41,
            access(
                Load,
                4,
                Vector(1),
                Offset {
                    base,
                    offset: 65520,
                },
            ),
        ),
        // ldr d1, [x1], #8
        (
            0xfc408421,
            access(
                Load,
                3,
                Vector(1),
                PostIndex {
                    base: X(1),
                    offset: 8,
                },
            ),
        ),
        // ldr s1, #16
        (
            0x1c000081,
            access(Load, 2, Vector(1), Literal { offset: 16 }),
        ),
        // ldrsw x1, #-4
        (
            0x98ffffe1,
            access(LoadSigned64, 2, one, Literal { offset: -4 }),
        ),
        // ldp x29, x30, [sp], #16
        (
            0xa8c17bfd,
            access(
                Load,
                3,
                GeneralPair(X(29), X(30)),
                PostIndex {
                    base: Sp,
                    offset: 16,
                },
            ),
        ),
        // ldpsw x1, x2, [x3, #-256]
        (
            0x69600861,
            access(
                LoadSigned64,
                2,
                GeneralPair(X(1), X(2)),
                Offset {
                    base: X(3),
                    offset: -256,
                },
            ),
        ),
        // stp w1, wzr, [x2, #252]!
        (
            0x299ffc41,
            access(
                Store,
                2,
                GeneralPair(X(1), Zr),
                PreIndex { base, offset: 252 },
            ),
        ),
        // stnp q1, q2, [x3, #-1024]
        (
            0xac200861,
            access(
                Store,
                4,
                VectorPair(1, 2),
                Offset {
                    base: X(3),
                    offset: -1024,
                },
            ),
        ),
        (0x88dffc41, ordered(Load, 2, base)), // ldar w1, [x2]
        (0x089fffe1, ordered(Store, 0, Sp)),  // stlrb w1, [sp]
        (0xf8bfc041, ordered(Load, 3, base)), // ldapr x1, [x2]
    ]);
}

#[test]
fn exclusives_and_atomics() {
    use DataRegisters::{General, GeneralPair};
    let atomic = |op, size, rt, base| Insn::Atomic {
        op,
        size,
        rs: X(1),
        rt,
        base,
    };
    assert_insns(&[
        // ldaxr x1, [x2]
        (
            0xc85ffc41,
            Insn::Exclusive {
                op: ExclusiveOp::Load,
                size: 3,
                data: General(X(1)),
                base: X(2),
            },
        ),
        // stlxp w1, x2, x3, [x4]
        (
            0xc8218c82,
            Insn::Exclusive {
                op: ExclusiveOp::Store { status: X(1) },
                size: 3,
                data: GeneralPair(X(2), X(3)),
                base: X(4),
            },
        ),
        // swpal x1, x2, [x3]
        (0xf8e18062, atomic(AtomicOp::Swap, 3, X(2), X(3))),
        // ldumin w1, w2, [sp]
        (0xb82173e2, atomic(AtomicOp::UnsignedMin, 2, X(2), Sp)),
        // stadd x1, [x2]
        (0xf821005f, atomic(AtomicOp::Add, 3, Zr, X(2))),
        // casal w1, w2, [x3]
        (
            0x88e1fc62,
            Insn::CompareSwap {
                size: 2,
                expected: General(X(1)),
                new: General(X(2)),
                base: X(3),
            },
        ),
        // casp w30, wzr, w0, w1, [x6]
        (
            0x083e7cc0,
            Insn::CompareSwap {
                size: 2,
                expected: GeneralPair(X(30), Zr),
                new: GeneralPair(X(0), X(1)),
                base: X(6),
            },
        ),
    ]);
}

#[test]
#[rustfmt::skip]
fn scalar_floats() {
    use IntegerRegister::{General, Vector};
    use Float::*;
    let expected = [
        (0x1e6e1003, Constant { rd: 3, value: 1.0_f64.to_bits() }), // fmov d3, #1.0
        (0x1e781003, Constant { rd: 3, value: (-0.125_f64).to_bits() }), // fmov d3, #-0.125
        (0x1e27f003, Constant { rd: 3, value: 31.0_f32.to_bits().into() }), // fmov s3, #31.0
        (0x1e301003, Constant { rd: 3, value: (-2.0_f32).to_bits().into() }), // fmov s3, #-2.0
        (0x1e604041, Sign { double: true, op: SignOp::Copy, rd: 1, rn: 2 }), // fmov d1, d2
        (0x1e204041, Sign { double: false, op: SignOp::Copy, rd: 1, rn: 2 }), // fmov s1, s2
        (0x1e60c041, Sign { double: true, op: SignOp::Absolute, rd: 1, rn: 2 }), // fabs d1, d2
        (0x1e214041, Sign { double: false, op: SignOp::Negate, rd: 1, rn: 2 }), // fneg s1, s2
        (0x1e270041, FromGeneral { place: Place::Low32, rd: 1, rn: X(2) }), // fmov s1, w2
        (0x1e260041, ToGeneral { place: Place::Low32, rd: X(1), rn: 2 }), // fmov w1, s2
        (0x9e6703e1, FromGeneral { place: Place::Low64, rd: 1, rn: Zr }), // fmov d1, xzr
        (0x9e660041, ToGeneral { place: Place::Low64, rd: X(1), rn: 2 }), // fmov x1, d2
        (0x9eaf0041, FromGeneral { place: Place::High64, rd: 1, rn: X(2) }), // fmov v1.d[1], x2
        (0x9eae0041, ToGeneral { place: Place::High64, rd: X(1), rn: 2 }), // fmov x1, v2.d[1]
        (0x1e63ac41, Select { double: true, condition: 10, rd: 1, rn: 2, rm: 3 }), // fcsel d1, d2, d3, ge
        (0x1e23fc41, Select { double: false, condition: 15, rd: 1, rn: 2, rm: 3 }), // fcsel s1, s2, s3, nv
        (0x1e630841, Binary { double: true, op: BinaryOp::Multiply, rd: 1, rn: 2, rm: 3 }), // fmul d1, d2, d3
        (0x1e231841, Binary { double: false, op: BinaryOp::Divide, rd: 1, rn: 2, rm: 3 }), // fdiv s1, s2, s3
        (0x1e632841, Binary { double: true, op: BinaryOp::Add, rd: 1, rn: 2, rm: 3 }), // fadd d1, d2, d3
        (0x1e233841, Binary { double: false, op: BinaryOp::Subtract, rd: 1, rn: 2, rm: 3 }), // fsub s1, s2, s3
        (0x1e634841, Binary { double: true, op: BinaryOp::Maximum, rd: 1, rn: 2, rm: 3 }), // fmax d1, d2, d3
        (0x1e235841, Binary { double: false, op: BinaryOp::Minimum, rd: 1, rn: 2, rm: 3 }), // fmin s1, s2, s3
        (0x1e636841, Binary { double: true, op: BinaryOp::MaximumNumber, rd: 1, rn: 2, rm: 3 }), // fmaxnm d1, d2, d3
        (0x1e237841, Binary { double: false, op: BinaryOp::MinimumNumber, rd: 1, rn: 2, rm: 3 }), // fminnm s1, s2, s3
        (0x1e638841, Binary { double: true, op: BinaryOp::MultiplyNegate, rd: 1, rn: 2, rm: 3 }), // fnmul d1, d2, d3
        (0x1e61c041, SquareRoot { double: true, rd: 1, rn: 2 }), // fsqrt d1, d2
        (0x1f431041, MultiplyAdd { double: true, negate_product: false, negate_addend: false, rd: 1, rn: 2, rm: 3, ra: 4 }), // fmadd d1, d2, d3, d4
        (0x1f039041, MultiplyAdd { double: false, negate_product: true, negate_addend: false, rd: 1, rn: 2, rm: 3, ra: 4 }), // fmsub s1, s2, s3, s4
        (0x1f631041, MultiplyAdd { double: true, negate_product: true, negate_addend: true, rd: 1, rn: 2, rm: 3, ra: 4 }), // fnmadd d1, d2, d3, d4
        (0x1f239041, MultiplyAdd { double: false, negate_product: false, negate_addend: true, rd: 1, rn: 2, rm: 3, ra: 4 }), // fnmsub s1, s2, s3, s4
        (0x1e622020, Compare { double: true, signal: false, rn: 1, rm: Some(2) }), // fcmp d1, d2
        (0x1e222030, Compare { double: false, signal: true, rn: 1, rm: Some(2) }), // fcmpe s1, s2
        (0x1e202028, Compare { double: false, signal: false, rn: 1, rm: None }), // fcmp s1, #0.0
        (0x1e602038, Compare { double: true, signal: true, rn: 1, rm: None }), // fcmpe d1, #0.0
        (0x1e62b425, CompareIf { double: true, signal: false, condition: 11, otherwise: 5, rn: 1, rm: 2 }), // fccmp d1, d2, #5, lt
        (0x1e220430, CompareIf { double: false, signal: true, condition: 0, otherwise: 0, rn: 1, rm: 2 }), // fccmpe s1, s2, #0, eq
        (0x1e22c041, Convert { from: Format::Single, to: Format::Double, rd: 1, rn: 2 }), // fcvt d1, s2
        (0x1e23c041, Convert { from: Format::Single, to: Format::Half, rd: 1, rn: 2 }), // fcvt h1, s2
        (0x1e624041, Convert { from: Format::Double, to: Format::Single, rd: 1, rn: 2 }), // fcvt s1, d2
        (0x1e63c041, Convert { from: Format::Double, to: Format::Half, rd: 1, rn: 2 }), // fcvt h1, d2
        (0x1ee24041, Convert { from: Format::Half, to: Format::Single, rd: 1, rn: 2 }), // fcvt s1, h2
        (0x1ee2c041, Convert { from: Format::Half, to: Format::Double, rd: 1, rn: 2 }), // fcvt d1, h2
        (0x1e644041, Round { double: true, rounding: Rounding::Nearest, exact: false, rd: 1, rn: 2 }), // frintn d1, d2
        (0x1e24c041, Round { double: false, rounding: Rounding::Up, exact: false, rd: 1, rn: 2 }), // frintp s1, s2
        (0x1e654041, Round { double: true, rounding: Rounding::Down, exact: false, rd: 1, rn: 2 }), // frintm d1, d2
        (0x1e25c041, Round { double: false, rounding: Rounding::Zero, exact: false, rd: 1, rn: 2 }), // frintz s1, s2
        (0x1e664041, Round { double: true, rounding: Rounding::NearestAway, exact: false, rd: 1, rn: 2 }), // frinta d1, d2
        (0x1e274041, Round { double: false, rounding: Rounding::Current, exact: true, rd: 1, rn: 2 }), // frintx s1, s2
        (0x1e67c041, Round { double: true, rounding: Rounding::Current, exact: false, rd: 1, rn: 2 }), // frinti d1, d2
        (0x1e600041, ToInteger { double: true, rounding: Rounding::Nearest, unsigned: false, sf: false, fraction: 0, rd: General(X(1)), rn: 2 }), // fcvtns w1, d2
        (0x9e290041, ToInteger { double: false, rounding: Rounding::Up, unsigned: true, sf: true, fraction: 0, rd: General(X(1)), rn: 2 }), // fcvtpu x1, s2
        (0x9e700041, ToInteger { double: true, rounding: Rounding::Down, unsigned: false, sf: true, fraction: 0, rd: General(X(1)), rn: 2 }), // fcvtms x1, d2
        (0x1e39005f, ToInteger { double: false, rounding: Rounding::Zero, unsigned: true, sf: false, fraction: 0, rd: General(Zr), rn: 2 }), // fcvtzu wzr, s2
        (0x9e640041, ToInteger { double: true, rounding: Rounding::NearestAway, unsigned: false, sf: true, fraction: 0, rd: General(X(1)), rn: 2 }), // fcvtas x1, d2
        (0x1e250041, ToInteger { double: false, rounding: Rounding::NearestAway, unsigned: true, sf: false, fraction: 0, rd: General(X(1)), rn: 2 }), // fcvtau w1, s2
        (0x1e58e441, ToInteger { double: true, rounding: Rounding::Zero, unsigned: false, sf: false, fraction: 7, rd: General(X(1)), rn: 2 }), // fcvtzs w1, d2, #7
        (0x9e190041, ToInteger { double: false, rounding: Rounding::Zero, unsigned: true, sf: true, fraction: 64, rd: General(X(1)), rn: 2 }), // fcvtzu x1, s2, #64
        (0x5e61a841, ToInteger { double: true, rounding: Rounding::Nearest, unsigned: false, sf: true, fraction: 0, rd: Vector(1), rn: 2 }), // fcvtns d1, d2
        (0x7ea1a841, ToInteger { double: false, rounding: Rounding::Up, unsigned: true, sf: false, fraction: 0, rd: Vector(1), rn: 2 }), // fcvtpu s1, s2
        (0x5e21b841, ToInteger { double: false, rounding: Rounding::Down, unsigned: false, sf: false, fraction: 0, rd: Vector(1), rn: 2 }), // fcvtms s1, s2
        (0x7ee1b841, ToInteger { double: true, rounding: Rounding::Zero, unsigned: true, sf: true, fraction: 0, rd: Vector(1), rn: 2 }), // fcvtzu d1, d2
        (0x5e61c841, ToInteger { double: true, rounding: Rounding::NearestAway, unsigned: false, sf: true, fraction: 0, rd: Vector(1), rn: 2 }), // fcvtas d1, d2
        (0x1e620041, FromInteger { double: true, unsigned: false, sf: false, fraction: 0, rd: 1, rn: General(X(2)) }), // scvtf d1, w2
        (0x9e230041, FromInteger { double: false, unsigned: true, sf: true, fraction: 0, rd: 1, rn: General(X(2)) }), // ucvtf s1, x2
        (0x1e028041, FromInteger { double: false, unsigned: false, sf: false, fraction: 32, rd: 1, rn: General(X(2)) }), // scvtf s1, w2, #32
        (0x9e43fc41, FromInteger { double: true, unsigned: true, sf: true, fraction: 1, rd: 1, rn: General(X(2)) }), // ucvtf d1, x2, #1
        (0x5e61d841, FromInteger { double: true, unsigned: false, sf: true, fraction: 0, rd: 1, rn: Vector(2) }), // scvtf d1, d2
        (0x7e21d841, FromInteger { double: false, unsigned: true, sf: false, fraction: 0, rd: 1, rn: Vector(2) }), // ucvtf s1, s2
        (0x1e7e0041, ToJavaScript { rd: X(1), rn: 2 }), // fjcvtzs w1, d2
    ];
    for (word, float) in expected {
        assert_eq!(decode(word, ALL), Some(Insn::Float(float)), "{word:#010x}");
    }
}

/// kwemu が違法とする物と、kwemu に任せる物
/// ベクトルの移動、並べ替え、論理演算。
#[test]
fn vector_moves_and_logic() {
    let expected = [
        // movi v1.16b, #0x80
        (
            0x4f04e401,
            Vector::Constant {
                q: true,
                rd: 1,
                value: 0x8080_8080_8080_8080,
            },
        ),
        // movi v1.8b, #0xa5
        (
            0x0f05e4a1,
            Vector::Constant {
                q: false,
                rd: 1,
                value: 0xa5a5_a5a5_a5a5_a5a5,
            },
        ),
        // movi v1.4h, #0xa5
        (
            0x0f0584a1,
            Vector::Constant {
                q: false,
                rd: 1,
                value: 0x00a5_00a5_00a5_00a5,
            },
        ),
        // movi v1.8h, #0xa5, lsl #8
        (
            0x4f05a4a1,
            Vector::Constant {
                q: true,
                rd: 1,
                value: 0xa500_a500_a500_a500,
            },
        ),
        // movi v1.4s, #0xa5
        (
            0x4f0504a1,
            Vector::Constant {
                q: true,
                rd: 1,
                value: 0x0000_00a5_0000_00a5,
            },
        ),
        // movi v1.4s, #0xa5, lsl #8
        (
            0x4f0524a1,
            Vector::Constant {
                q: true,
                rd: 1,
                value: 0x0000_a500_0000_a500,
            },
        ),
        // movi v1.2s, #0xa5, lsl #16
        (
            0x0f0544a1,
            Vector::Constant {
                q: false,
                rd: 1,
                value: 0x00a5_0000_00a5_0000,
            },
        ),
        // movi v1.4s, #0xa5, lsl #24
        (
            0x4f0564a1,
            Vector::Constant {
                q: true,
                rd: 1,
                value: 0xa500_0000_a500_0000,
            },
        ),
        // movi v1.4s, #0xa5, msl #8
        (
            0x4f05c4a1,
            Vector::Constant {
                q: true,
                rd: 1,
                value: 0x0000_a5ff_0000_a5ff,
            },
        ),
        // movi v1.4s, #0xa5, msl #16
        (
            0x4f05d4a1,
            Vector::Constant {
                q: true,
                rd: 1,
                value: 0x00a5_ffff_00a5_ffff,
            },
        ),
        // movi v31.2d, #0xff00ff00ff0000ff
        (
            0x6f05e53f,
            Vector::Constant {
                q: true,
                rd: 31,
                value: 0xff00_ff00_ff00_00ff,
            },
        ),
        // movi d1, #0xff00000000000000
        (
            0x2f04e401,
            Vector::Constant {
                q: false,
                rd: 1,
                value: 0xff00_0000_0000_0000,
            },
        ),
        // mvni v1.8h, #0xa5
        (
            0x6f0584a1,
            Vector::Constant {
                q: true,
                rd: 1,
                value: 0xff5a_ff5a_ff5a_ff5a,
            },
        ),
        // mvni v1.2s, #0xa5, lsl #24
        (
            0x2f0564a1,
            Vector::Constant {
                q: false,
                rd: 1,
                value: 0x5aff_ffff_5aff_ffff,
            },
        ),
        // mvni v1.4s, #0xa5, msl #8
        (
            0x6f05c4a1,
            Vector::Constant {
                q: true,
                rd: 1,
                value: 0xffff_5a00_ffff_5a00,
            },
        ),
        // mvni v1.4s, #0xa5, msl #16
        (
            0x6f05d4a1,
            Vector::Constant {
                q: true,
                rd: 1,
                value: 0xff5a_0000_ff5a_0000,
            },
        ),
        // fmov v1.4s, #1.0
        (
            0x4f03f601,
            Vector::Constant {
                q: true,
                rd: 1,
                value: 0x3f80_0000_3f80_0000,
            },
        ),
        // fmov v1.2s, #-0.5
        (
            0x0f07f401,
            Vector::Constant {
                q: false,
                rd: 1,
                value: 0xbf00_0000_bf00_0000,
            },
        ),
        // fmov v1.2d, #-2.0
        (
            0x6f04f401,
            Vector::Constant {
                q: true,
                rd: 1,
                value: 0xc000_0000_0000_0000,
            },
        ),
        // orr v1.4s, #0xa5, lsl #16
        (
            0x4f0554a1,
            Vector::ChangeBits {
                q: true,
                clear: false,
                rd: 1,
                value: 0x00a5_0000_00a5_0000,
            },
        ),
        // orr v1.4h, #0xa5
        (
            0x0f0594a1,
            Vector::ChangeBits {
                q: false,
                clear: false,
                rd: 1,
                value: 0x00a5_00a5_00a5_00a5,
            },
        ),
        // bic v1.8h, #0xa5, lsl #8
        (
            0x6f05b4a1,
            Vector::ChangeBits {
                q: true,
                clear: true,
                rd: 1,
                value: 0xa500_a500_a500_a500,
            },
        ),
        // bic v1.2s, #0xa5
        (
            0x2f0514a1,
            Vector::ChangeBits {
                q: false,
                clear: true,
                rd: 1,
                value: 0x0000_00a5_0000_00a5,
            },
        ),
        // dup v1.16b, w2
        (
            0x4e010c41,
            Vector::Duplicate {
                q: true,
                size: 0,
                rd: 1,
                from: ElementSource::General(X(2)),
            },
        ),
        // dup v1.4h, w2
        (
            0x0e020c41,
            Vector::Duplicate {
                q: false,
                size: 1,
                rd: 1,
                from: ElementSource::General(X(2)),
            },
        ),
        // dup v1.2s, wzr
        (
            0x0e040fe1,
            Vector::Duplicate {
                q: false,
                size: 2,
                rd: 1,
                from: ElementSource::General(Zr),
            },
        ),
        // dup v1.2d, x2
        (
            0x4e080c41,
            Vector::Duplicate {
                q: true,
                size: 3,
                rd: 1,
                from: ElementSource::General(X(2)),
            },
        ),
        // dup v1.8b, v2.b[15]
        (
            0x0e1f0441,
            Vector::Duplicate {
                q: false,
                size: 0,
                rd: 1,
                from: ElementSource::Element(Element {
                    register: 2,
                    size: 0,
                    index: 15,
                }),
            },
        ),
        // dup v1.8h, v2.h[5]
        (
            0x4e160441,
            Vector::Duplicate {
                q: true,
                size: 1,
                rd: 1,
                from: ElementSource::Element(Element {
                    register: 2,
                    size: 1,
                    index: 5,
                }),
            },
        ),
        // dup v1.4s, v2.s[3]
        (
            0x4e1c0441,
            Vector::Duplicate {
                q: true,
                size: 2,
                rd: 1,
                from: ElementSource::Element(Element {
                    register: 2,
                    size: 2,
                    index: 3,
                }),
            },
        ),
        // dup v1.2d, v2.d[1]
        (
            0x4e180441,
            Vector::Duplicate {
                q: true,
                size: 3,
                rd: 1,
                from: ElementSource::Element(Element {
                    register: 2,
                    size: 3,
                    index: 1,
                }),
            },
        ),
        // dup b1, v2.b[9]
        (
            0x5e130441,
            Vector::Scalar {
                rd: 1,
                from: Element {
                    register: 2,
                    size: 0,
                    index: 9,
                },
            },
        ),
        // dup d1, v2.d[1]
        (
            0x5e180441,
            Vector::Scalar {
                rd: 1,
                from: Element {
                    register: 2,
                    size: 3,
                    index: 1,
                },
            },
        ),
        // ins v1.b[15], w2
        (
            0x4e1f1c41,
            Vector::Insert {
                to: Element {
                    register: 1,
                    size: 0,
                    index: 15,
                },
                from: ElementSource::General(X(2)),
            },
        ),
        // ins v1.d[1], x2
        (
            0x4e181c41,
            Vector::Insert {
                to: Element {
                    register: 1,
                    size: 3,
                    index: 1,
                },
                from: ElementSource::General(X(2)),
            },
        ),
        // ins v1.b[14], v2.b[3]
        (
            0x6e1d1c41,
            Vector::Insert {
                to: Element {
                    register: 1,
                    size: 0,
                    index: 14,
                },
                from: ElementSource::Element(Element {
                    register: 2,
                    size: 0,
                    index: 3,
                }),
            },
        ),
        // ins v1.h[6], v2.h[3]
        (
            0x6e1a3441,
            Vector::Insert {
                to: Element {
                    register: 1,
                    size: 1,
                    index: 6,
                },
                from: ElementSource::Element(Element {
                    register: 2,
                    size: 1,
                    index: 3,
                }),
            },
        ),
        // ins v1.s[1], v2.s[3]
        (
            0x6e0c6441,
            Vector::Insert {
                to: Element {
                    register: 1,
                    size: 2,
                    index: 1,
                },
                from: ElementSource::Element(Element {
                    register: 2,
                    size: 2,
                    index: 3,
                }),
            },
        ),
        // ins v1.d[0], v2.d[1]
        (
            0x6e084441,
            Vector::Insert {
                to: Element {
                    register: 1,
                    size: 3,
                    index: 0,
                },
                from: ElementSource::Element(Element {
                    register: 2,
                    size: 3,
                    index: 1,
                }),
            },
        ),
        // umov w1, v2.b[13]
        (
            0x0e1b3c41,
            Vector::ToGeneral {
                signed: false,
                sf: false,
                rd: X(1),
                from: Element {
                    register: 2,
                    size: 0,
                    index: 13,
                },
            },
        ),
        // umov w1, v2.s[3]
        (
            0x0e1c3c41,
            Vector::ToGeneral {
                signed: false,
                sf: false,
                rd: X(1),
                from: Element {
                    register: 2,
                    size: 2,
                    index: 3,
                },
            },
        ),
        // umov x1, v2.d[1]
        (
            0x4e183c41,
            Vector::ToGeneral {
                signed: false,
                sf: true,
                rd: X(1),
                from: Element {
                    register: 2,
                    size: 3,
                    index: 1,
                },
            },
        ),
        // smov w1, v2.h[7]
        (
            0x0e1e2c41,
            Vector::ToGeneral {
                signed: true,
                sf: false,
                rd: X(1),
                from: Element {
                    register: 2,
                    size: 1,
                    index: 7,
                },
            },
        ),
        // smov x1, v2.b[7]
        (
            0x4e0f2c41,
            Vector::ToGeneral {
                signed: true,
                sf: true,
                rd: X(1),
                from: Element {
                    register: 2,
                    size: 0,
                    index: 7,
                },
            },
        ),
        // smov xzr, v2.s[2]
        (
            0x4e142c5f,
            Vector::ToGeneral {
                signed: true,
                sf: true,
                rd: Zr,
                from: Element {
                    register: 2,
                    size: 2,
                    index: 2,
                },
            },
        ),
        // and v1.8b, v2.8b, v30.8b
        (
            0x0e3e1c41,
            Vector::Logic {
                q: false,
                op: VectorLogic::And,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // bic v1.16b, v2.16b, v30.16b
        (
            0x4e7e1c41,
            Vector::Logic {
                q: true,
                op: VectorLogic::AndNot,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // orr v1.16b, v2.16b, v30.16b
        (
            0x4ebe1c41,
            Vector::Logic {
                q: true,
                op: VectorLogic::Or,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // orn v1.8b, v2.8b, v30.8b
        (
            0x0efe1c41,
            Vector::Logic {
                q: false,
                op: VectorLogic::OrNot,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // eor v1.16b, v2.16b, v30.16b
        (
            0x6e3e1c41,
            Vector::Logic {
                q: true,
                op: VectorLogic::Xor,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // bsl v1.8b, v2.8b, v30.8b
        (
            0x2e7e1c41,
            Vector::Logic {
                q: false,
                op: VectorLogic::Select,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // bit v1.16b, v2.16b, v30.16b
        (
            0x6ebe1c41,
            Vector::Logic {
                q: true,
                op: VectorLogic::InsertTrue,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // bif v1.8b, v2.8b, v30.8b
        (
            0x2efe1c41,
            Vector::Logic {
                q: false,
                op: VectorLogic::InsertFalse,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // mvn v1.16b, v30.16b
        (
            0x6e205bc1,
            Vector::Not {
                q: true,
                rd: 1,
                rn: 30,
            },
        ),
        // mvn v1.8b, v30.8b
        (
            0x2e205bc1,
            Vector::Not {
                q: false,
                rd: 1,
                rn: 30,
            },
        ),
        // rbit v1.16b, v30.16b
        (
            0x6e605bc1,
            Vector::ReverseBits {
                q: true,
                rd: 1,
                rn: 30,
            },
        ),
        // rev64 v1.8b, v30.8b
        (
            0x0e200bc1,
            Vector::Reverse {
                q: false,
                size: 0,
                container: 3,
                rd: 1,
                rn: 30,
            },
        ),
        // rev64 v1.8h, v30.8h
        (
            0x4e600bc1,
            Vector::Reverse {
                q: true,
                size: 1,
                container: 3,
                rd: 1,
                rn: 30,
            },
        ),
        // rev64 v1.2s, v30.2s
        (
            0x0ea00bc1,
            Vector::Reverse {
                q: false,
                size: 2,
                container: 3,
                rd: 1,
                rn: 30,
            },
        ),
        // rev32 v1.16b, v30.16b
        (
            0x6e200bc1,
            Vector::Reverse {
                q: true,
                size: 0,
                container: 2,
                rd: 1,
                rn: 30,
            },
        ),
        // rev32 v1.4h, v30.4h
        (
            0x2e600bc1,
            Vector::Reverse {
                q: false,
                size: 1,
                container: 2,
                rd: 1,
                rn: 30,
            },
        ),
        // rev16 v1.16b, v30.16b
        (
            0x4e201bc1,
            Vector::Reverse {
                q: true,
                size: 0,
                container: 1,
                rd: 1,
                rn: 30,
            },
        ),
        // ext v1.16b, v2.16b, v30.16b, #15
        (
            0x6e1e7841,
            Vector::Extract {
                q: true,
                rd: 1,
                rn: 2,
                rm: 30,
                start: 15,
            },
        ),
        // ext v1.8b, v2.8b, v30.8b, #7
        (
            0x2e1e3841,
            Vector::Extract {
                q: false,
                rd: 1,
                rn: 2,
                rm: 30,
                start: 7,
            },
        ),
        // zip1 v1.16b, v2.16b, v30.16b
        (
            0x4e1e3841,
            Vector::Permute {
                q: true,
                op: PermuteOp::Zip,
                second: false,
                size: 0,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // zip2 v1.4h, v2.4h, v30.4h
        (
            0x0e5e7841,
            Vector::Permute {
                q: false,
                op: PermuteOp::Zip,
                second: true,
                size: 1,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // uzp1 v1.8b, v2.8b, v30.8b
        (
            0x0e1e1841,
            Vector::Permute {
                q: false,
                op: PermuteOp::Unzip,
                second: false,
                size: 0,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // uzp2 v1.4s, v2.4s, v30.4s
        (
            0x4e9e5841,
            Vector::Permute {
                q: true,
                op: PermuteOp::Unzip,
                second: true,
                size: 2,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // trn1 v1.2d, v2.2d, v30.2d
        (
            0x4ede2841,
            Vector::Permute {
                q: true,
                op: PermuteOp::Transpose,
                second: false,
                size: 3,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // trn2 v1.2s, v2.2s, v30.2s
        (
            0x0e9e6841,
            Vector::Permute {
                q: false,
                op: PermuteOp::Transpose,
                second: true,
                size: 2,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // zip2 v1.2d, v2.2d, v30.2d
        (
            0x4ede7841,
            Vector::Permute {
                q: true,
                op: PermuteOp::Zip,
                second: true,
                size: 3,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // tbl v1.16b, {v2.16b}, v30.16b
        (
            0x4e1e0041,
            Vector::Lookup {
                q: true,
                keep: false,
                count: 1,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // tbl v1.8b, {v31.16b, v0.16b}, v30.8b
        (
            0x0e1e23e1,
            Vector::Lookup {
                q: false,
                keep: false,
                count: 2,
                rd: 1,
                rn: 31,
                rm: 30,
            },
        ),
        // tbx v1.8b, {v2.16b-v4.16b}, v30.8b
        (
            0x0e1e5041,
            Vector::Lookup {
                q: false,
                keep: true,
                count: 3,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
        // tbx v1.16b, {v2.16b-v5.16b}, v30.16b
        (
            0x4e1e7041,
            Vector::Lookup {
                q: true,
                keep: true,
                count: 4,
                rd: 1,
                rn: 2,
                rm: 30,
            },
        ),
    ];
    for (word, vector) in expected {
        assert_eq!(
            decode(word, ALL),
            Some(Insn::Vector(vector)),
            "{word:#010x}"
        );
    }
}

/// 最後の数は、読み書きする大きさ。
#[test]
fn structures() {
    let expected = [
        // ld1 {v1.16b}, [x2]
        (
            0x4c407041,
            Structure {
                load: true,
                shape: Shape::Whole { q: true },
                size: 0,
                first: 1,
                count: 1,
                base: X(2),
                advance: None,
            },
            16,
        ),
        // st1 {v1.8h, v2.8h}, [sp], #32
        (
            0x4c9fa7e1,
            Structure {
                load: false,
                shape: Shape::Whole { q: true },
                size: 1,
                first: 1,
                count: 2,
                base: Sp,
                advance: Some(Advance::Bytes),
            },
            32,
        ),
        // ld1 {v1.2s-v3.2s}, [x2], x3
        (
            0x0cc36841,
            Structure {
                load: true,
                shape: Shape::Whole { q: false },
                size: 2,
                first: 1,
                count: 3,
                base: X(2),
                advance: Some(Advance::Register(X(3))),
            },
            24,
        ),
        // st1 {v31.1d, v0.1d, v1.1d, v2.1d}, [x2]
        (
            0x0c002c5f,
            Structure {
                load: false,
                shape: Shape::Whole { q: false },
                size: 3,
                first: 31,
                count: 4,
                base: X(2),
                advance: None,
            },
            32,
        ),
        // ld2 {v1.16b, v2.16b}, [x2]
        (
            0x4c408041,
            Structure {
                load: true,
                shape: Shape::Interleaved { q: true },
                size: 0,
                first: 1,
                count: 2,
                base: X(2),
                advance: None,
            },
            32,
        ),
        // st3 {v1.4h-v3.4h}, [x2], #24
        (
            0x0c9f4441,
            Structure {
                load: false,
                shape: Shape::Interleaved { q: false },
                size: 1,
                first: 1,
                count: 3,
                base: X(2),
                advance: Some(Advance::Bytes),
            },
            24,
        ),
        // ld4 {v1.2d-v4.2d}, [x2], x3
        (
            0x4cc30c41,
            Structure {
                load: true,
                shape: Shape::Interleaved { q: true },
                size: 3,
                first: 1,
                count: 4,
                base: X(2),
                advance: Some(Advance::Register(X(3))),
            },
            64,
        ),
        // st4 {v1.4s-v4.4s}, [x2]
        (
            0x4c000841,
            Structure {
                load: false,
                shape: Shape::Interleaved { q: true },
                size: 2,
                first: 1,
                count: 4,
                base: X(2),
                advance: None,
            },
            64,
        ),
        // ld1 {v1.b}[15], [x2]
        (
            0x4d401c41,
            Structure {
                load: true,
                shape: Shape::One { index: 15 },
                size: 0,
                first: 1,
                count: 1,
                base: X(2),
                advance: None,
            },
            1,
        ),
        // st2 {v1.b, v2.b}[6], [x2], #2
        (
            0x0dbf1841,
            Structure {
                load: false,
                shape: Shape::One { index: 6 },
                size: 0,
                first: 1,
                count: 2,
                base: X(2),
                advance: Some(Advance::Bytes),
            },
            2,
        ),
        // ld3 {v1.h, v2.h, v3.h}[5], [x2]
        (
            0x4d406841,
            Structure {
                load: true,
                shape: Shape::One { index: 5 },
                size: 1,
                first: 1,
                count: 3,
                base: X(2),
                advance: None,
            },
            6,
        ),
        // st4 {v1.h, v2.h, v3.h, v4.h}[2], [x2], x3
        (
            0x0da37041,
            Structure {
                load: false,
                shape: Shape::One { index: 2 },
                size: 1,
                first: 1,
                count: 4,
                base: X(2),
                advance: Some(Advance::Register(X(3))),
            },
            8,
        ),
        // ld1 {v1.s}[3], [sp], #4
        (
            0x4ddf93e1,
            Structure {
                load: true,
                shape: Shape::One { index: 3 },
                size: 2,
                first: 1,
                count: 1,
                base: Sp,
                advance: Some(Advance::Bytes),
            },
            4,
        ),
        // ld4 {v1.s, v2.s, v3.s, v4.s}[1], [x2]
        (
            0x0d60b041,
            Structure {
                load: true,
                shape: Shape::One { index: 1 },
                size: 2,
                first: 1,
                count: 4,
                base: X(2),
                advance: None,
            },
            16,
        ),
        // st1 {v1.d}[1], [x2]
        (
            0x4d008441,
            Structure {
                load: false,
                shape: Shape::One { index: 1 },
                size: 3,
                first: 1,
                count: 1,
                base: X(2),
                advance: None,
            },
            8,
        ),
        // ld3 {v1.d, v2.d, v3.d}[0], [x2], #24
        (
            0x0ddfa441,
            Structure {
                load: true,
                shape: Shape::One { index: 0 },
                size: 3,
                first: 1,
                count: 3,
                base: X(2),
                advance: Some(Advance::Bytes),
            },
            24,
        ),
        // ld1r {v1.8b}, [x2]
        (
            0x0d40c041,
            Structure {
                load: true,
                shape: Shape::Replicate { q: false },
                size: 0,
                first: 1,
                count: 1,
                base: X(2),
                advance: None,
            },
            1,
        ),
        // ld2r {v1.8h, v2.8h}, [x2], #4
        (
            0x4dffc441,
            Structure {
                load: true,
                shape: Shape::Replicate { q: true },
                size: 1,
                first: 1,
                count: 2,
                base: X(2),
                advance: Some(Advance::Bytes),
            },
            4,
        ),
        // ld3r {v1.4s, v2.4s, v3.4s}, [x2], x3
        (
            0x4dc3e841,
            Structure {
                load: true,
                shape: Shape::Replicate { q: true },
                size: 2,
                first: 1,
                count: 3,
                base: X(2),
                advance: Some(Advance::Register(X(3))),
            },
            12,
        ),
        // ld4r {v1.1d, v2.1d, v3.1d, v4.1d}, [x2]
        (
            0x0d60ec41,
            Structure {
                load: true,
                shape: Shape::Replicate { q: false },
                size: 3,
                first: 1,
                count: 4,
                base: X(2),
                advance: None,
            },
            32,
        ),
    ];
    for (word, structure, bytes) in expected {
        assert_eq!(
            decode(word, ALL),
            Some(Insn::Structure(structure)),
            "{word:#010x}"
        );
        assert_eq!(structure.bytes(), bytes, "{word:#010x}");
    }
}

/// 割り当てのない符号。どれも、上の 2 つの命令と 1 か所だけ違う。
#[test]
fn unallocated_vector_encodings_are_refused() {
    for (word, what) in [
        (0x0e000c20, "dup の要素の大きさがない"),
        (0x0e100c20, "dup の imm5 が 16"),
        (0x0e080c20, "dup v0.1d, x1"),
        (0x0e080420, "dup v0.1d, v1.d[0]"),
        (0x5e100420, "スカラーの dup の imm5 が 16"),
        (0x0e011c20, "ins の Q が 0"),
        (0x2e010420, "要素の ins の Q が 0"),
        (0x4e013c20, "umov x0, v1.b[0]"),
        (0x0e083c20, "umov w0, v1.d[0]"),
        (0x0e042c20, "smov w0, v1.s[0]"),
        (0x4e082c20, "smov x0, v1.d[0]"),
        (0x2f00f400, "fmov v0.1d"),
        (0x0f000c00, "即値のビット 11"),
        (0x0ec23820, "zip1 v0.1d"),
        (0x0e020820, "並べ替えの種類が 0"),
        (0x2e024020, "8 バイトの ext の 8"),
        (0x2e420020, "ext の大きさの欄"),
        (0x0e420020, "tbl の大きさの欄"),
        (0x0ee00820, "rev64 v0.1d"),
        (0x2ea00820, "rev32 v0.2s"),
        (0x0e601820, "rev16 v0.4h"),
        (0x2ea05820, "not の大きさの欄"),
        (0x0c008c20, "st2 {v0.1d, v1.1d}"),
        (0x0c001020, "複数の種類が 1"),
        (0x0c207020, "複数のビット 21"),
        (0x0c017020, "書き戻しのない Rm"),
        (0x0d010020, "1 要素の、書き戻しのない Rm"),
        (0x0d004420, "2 バイトの要素の、番号の下のビット"),
        (0x0d008820, "4 バイトの要素の大きさ"),
        (0x0d009420, "8 バイトの要素の S"),
        (0x0d00c020, "st1r"),
        (0x0d40d020, "ld1r の S"),
        (0x8c407020, "ビット 31"),
    ] {
        assert_eq!(decode(word, ALL), None, "{word:#010x} {what}");
    }
}

#[test]
fn everything_else_is_left_to_kwemu() {
    let words = [
        // 後の版と、対応しない拡張の命令
        0xc8df7c41, // ldlar x1, [x2]
        0xd9408041, // ldapur x1, [x2, #8]
        0xf8200441, // ldraa x1, [x2]
        0xd9200841, // stg x1, [x2]
        0x69000861, // stgp x1, x2, [x3]
        0xbac30041, // subps x1, x2, x3
        0x9ac33041, // pacga x1, x2, x3
        0xdac10041, // pacia x1, x2
        0xd71f0822, // braa x1, x2
        0xd65f0bff, // retaa
        0x54000050, // bc.eq #8
        0xd500401f, // cfinv
        0xba010423, // rmif x1, #2, #3
        0xd50330ff, // sb
        // EL0 では使えない物と、例外を起こす物
        0xd69f03e0, // eret
        0xd4000002, // hvc #0
        0xd4400000, // hlt #0
        0xd4200000, // brk #0
        0x00000000, // udf #0
        0xd50342df, // msr daifset, #2
        0xd53be021, // mrs x1, cntpct_el0
        0xd5381001, // mrs x1, sctlr_el1
        0xd51b0021, // msr ctr_el0, x1
        // 未割り当ての符号
        0x9240fc20, // and (即値): 全て 1
        0x12400020, // and (即値): 32 ビットで N が 1
        0x52c00001, // movz w1, #0, lsl #32
        0x32800001, // movz などの opc が 01
        0x13008041, // sbfm w1, w2, #0, #32
        0x13838041, // extr w1, w2, w3, #32
        0x8bc30041, // add x1, x2, x3, ror #0
        0x0b038041, // add w1, w2, w3, lsl #32
        0x8b231441, // add x1, x2, w3, uxtb #5
        0x5ac00c41, // rev (64 ビット) の 32 ビット
        0x1ac34c41, // crc32x の sf が 0
        0x1b237c41, // smaddl の sf が 0
        0xf8230841, // str x1, [x2, x3] の option が 000
        0xb8c00041, // ldrsw の 32 ビット
        0xf8c00c41, // prfm の pre-index
        0x08217cc4, // casp の Rs が奇数
        0xc85f7841, // ldxr の Rt2 が 11111 でない
        0xf8bec041, // ldapr の Rs が 11111 でない
        // kwemu は実行するが、任せる物
        0xf8408421, // ldr x1, [x1], #8
        0x38401c42, // ldrb w2, [x2, #1]!
        0xa8c10821, // ldp x1, x2, [x1], #16
        0xa9400441, // ldp x1, x1, [x2]
        0xad400441, // ldp q1, q1, [x2]
        0xd5380601, // mrs x1, id_aa64isar0_el1
        0xd50b7521, // ic ivau, x1
        0xd50b7b21, // dc cvau, x1
        // 浮動小数点の、未割り当ての符号
        0x1ee0a800, // 半精度の演算の欄が 1010
        0x1ea22820, // 精度の欄が 10
        0x1e629820, // 演算の欄が 1001
        0x1e209020, // fmov (即値) の、使われない欄
        0x1ec00000, // fcvtns w0, h0 の、使われない欄
        0x1e7f0000, // fjcvtzs の隣
        0x9e7e0000, // fjcvtzs の sf が 1
        0x1e62c000, // 倍精度から倍精度への fcvt
        0x1e224000, // 単精度から単精度への fcvt
        0x1ee3c000, // 半精度から半精度への fcvt
        0x1e234000, // fcvt の先の欄が 10
        0x1e26c000, // frint の丸めの欄が 101
        0x1e2a0000, // scvtf の丸めの欄
        0x1e020000, // scvtf w0 の小数部が 32 を超える
        0x1e580000, // fcvtzs w0 の小数部が 32 を超える
        0x1e0a8000, // 小数部のある scvtf の丸めの欄
        0x1e202001, // fcmp の下位の欄
        0x1e206000, // fcmp の上位の欄
        0x9e6e0000, // fmov x0, v0.d[1] の精度が違う
        0x1e660000, // fmov w0, d0
        0x9e260000, // fmov x0, s0
        0x9e200800, // fmul の sf が 1
        0x9f000000, // fmadd の sf が 1
        0x1f800000, // fmadd の精度の欄が 10
        0x3e220000, // scvtf の S が 1
        // 浮動小数点の、後の版の命令
        0x1ee22820, // fadd h0, h1, h2
        0x1e284000, // frint32z s0, s0
        0x1e68c000, // frint32x d0, d0
        0x1e634000, // bfcvt h0, s0
        0x5e79d820, // scvtf h0, h1
        // kwemu は実行するが、任せる物
        0x1e222008, // fcmp s0, #0.0 の、使われない欄が 0 でない
        0x5ea1d820, // frecpe s0, s1
        0x7ee1d820, // frsqrte d0, d1
        0x5ee1f820, // frecpx d0, d1
        0x7e616820, // fcvtxn s0, d1
        0x0e222820, // Q が 0 の符号。スカラーの fadd s0, s1, s2 と 1 ビット違う
    ];
    for word in words {
        assert_eq!(decode(word, ALL), None, "{word:#010x}");
    }
}

/// ベクトルの整数の計算と、そのスカラーの形。符号の空間の全体は、kwemu と比べる
/// (`every_float_encoding_matches_kwemu`)。
#[rustfmt::skip]
#[test]
fn vector_arithmetic() {
    use Arithmetic::*;
    use LaneOperand::Register;
    use Lanes::*;
    let place = |register, size, index| LaneOperand::Element(Element { register, size, index });
    let expected = [
        (0x4ee38441, Binary { lanes: Full, size: 3, op: LaneOp::Add, rd: 1, rn: 2, rm: Register(3) }), // add v1.2d, v2.2d, v3.2d
        (0x7ee38441, Binary { lanes: One, size: 3, op: LaneOp::Subtract, rd: 1, rn: 2, rm: Register(3) }), // sub d1, d2, d3
        (0x2f730841, Binary { lanes: Half, size: 1, op: LaneOp::MultiplyAdd, rd: 1, rn: 2, rm: place(3, 1, 7) }), // mla v1.4h, v2.4h, v3.h[7]
        (0x4fb38841, Binary { lanes: Full, size: 2, op: LaneOp::Multiply, rd: 1, rn: 2, rm: place(19, 2, 3) }), // mul v1.4s, v2.4s, v19.s[3]
        (0x2e239c41, Binary { lanes: Half, size: 0, op: LaneOp::MultiplyPolynomial, rd: 1, rn: 2, rm: Register(3) }), // pmul v1.8b, v2.8b, v3.8b
        (0x6e231441, Binary { lanes: Full, size: 0, op: LaneOp::HalvingAdd { signed: false, round: true }, rd: 1, rn: 2, rm: Register(3) }), // urhadd v1.16b, v2.16b, v3.16b
        (0x0e632441, Binary { lanes: Half, size: 1, op: LaneOp::HalvingSubtract { signed: true }, rd: 1, rn: 2, rm: Register(3) }), // shsub v1.4h, v2.4h, v3.4h
        (0x7e232c41, Binary { lanes: One, size: 0, op: LaneOp::SaturatingSubtract { signed: false }, rd: 1, rn: 2, rm: Register(3) }), // uqsub b1, b2, b3
        (0x0e238c41, Binary { lanes: Half, size: 0, op: LaneOp::Compare(LaneCompare::AnyBit), rd: 1, rn: 2, rm: Register(3) }), // cmtst v1.8b, v2.8b, v3.8b
        (0x6ea33c41, Binary { lanes: Full, size: 2, op: LaneOp::Compare(LaneCompare::GreaterOrEqual { signed: false }), rd: 1, rn: 2, rm: Register(3) }), // cmhs v1.4s, v2.4s, v3.4s
        (0x5e635c41, Binary { lanes: One, size: 1, op: LaneOp::ShiftBy { signed: true, round: true, saturate: true }, rd: 1, rn: 2, rm: Register(3) }), // sqrshl h1, h2, h3
        (0x6ee34441, Binary { lanes: Full, size: 3, op: LaneOp::ShiftBy { signed: false, round: false, saturate: false }, rd: 1, rn: 2, rm: Register(3) }), // ushl v1.2d, v2.2d, v3.2d
        (0x6e636c41, Binary { lanes: Full, size: 1, op: LaneOp::Minimum { signed: false }, rd: 1, rn: 2, rm: Register(3) }), // umin v1.8h, v2.8h, v3.8h
        (0x0ea37c41, Binary { lanes: Half, size: 2, op: LaneOp::Difference { signed: true, accumulate: true }, rd: 1, rn: 2, rm: Register(3) }), // saba v1.2s, v2.2s, v3.2s
        (0x5f83d841, Binary { lanes: One, size: 2, op: LaneOp::DoublingHigh { round: true }, rd: 1, rn: 2, rm: place(3, 2, 2) }), // sqrdmulh s1, s2, v3.s[2]
        (0x4ee3bc41, Pairwise { q: true, size: 3, op: PairOp::Add, rd: 1, rn: 2, rm: 3 }), // addp v1.2d, v2.2d, v3.2d
        (0x6e23a441, Pairwise { q: true, size: 0, op: PairOp::Maximum { signed: false }, rd: 1, rn: 2, rm: 3 }), // umaxp v1.16b, v2.16b, v3.16b
        (0x6ea04841, Unary { lanes: Full, size: 2, op: LaneUnary::LeadingZeros, rd: 1, rn: 2 }), // clz v1.4s, v2.4s
        (0x0e205841, Unary { lanes: Half, size: 0, op: LaneUnary::CountOnes, rd: 1, rn: 2 }), // cnt v1.8b, v2.8b
        (0x7e607841, Unary { lanes: One, size: 1, op: LaneUnary::Negate { saturate: true }, rd: 1, rn: 2 }), // sqneg h1, h2
        (0x6e609841, Unary { lanes: Full, size: 1, op: LaneUnary::CompareZero(ZeroCompare::LessOrEqual), rd: 1, rn: 2 }), // cmle v1.8h, v2.8h, #0
        (0x6e203841, Unary { lanes: Full, size: 0, op: LaneUnary::Accumulate { signed: false }, rd: 1, rn: 2 }), // usqadd v1.16b, v2.16b
        (0x4f402441, Shift { lanes: Full, size: 3, op: LaneShift::Right { signed: true, round: true, accumulate: false }, amount: 64, rd: 1, rn: 2 }), // srshr v1.2d, v2.2d, #64
        (0x2f0f1441, Shift { lanes: Half, size: 0, op: LaneShift::Right { signed: false, round: false, accumulate: true }, amount: 1, rd: 1, rn: 2 }), // usra v1.8b, v2.8b, #1
        (0x7f404441, Shift { lanes: One, size: 3, op: LaneShift::InsertRight, amount: 64, rd: 1, rn: 2 }), // sri d1, d2, #64
        (0x6f3f5441, Shift { lanes: Full, size: 2, op: LaneShift::InsertLeft, amount: 31, rd: 1, rn: 2 }), // sli v1.4s, v2.4s, #31
        (0x7f1f6441, Shift { lanes: One, size: 1, op: LaneShift::SaturatingLeft { from: true, to: false }, amount: 15, rd: 1, rn: 2 }), // sqshlu h1, h2, #15
        (0x2e206841, AddPairs { q: false, size: 0, signed: false, accumulate: true, rd: 1, rn: 2 }), // uadalp v1.4h, v2.8b
        (0x4e31b841, Across { q: true, size: 0, op: AcrossOp::Add, rd: 1, rn: 2 }), // addv b1, v2.16b
        (0x4eb0a841, Across { q: true, size: 2, op: AcrossOp::Maximum { signed: true }, rd: 1, rn: 2 }), // smaxv s1, v2.4s
        (0x2e303841, Across { q: false, size: 0, op: AcrossOp::AddLong { signed: false }, rd: 1, rn: 2 }), // uaddlv h1, v2.8b
        (0x5ef1b841, Across { q: true, size: 3, op: AcrossOp::Add, rd: 1, rn: 2 }), // addp d1, v2.2d
        (0x6e230041, Widen { source: Part::High, size: 0, signed: false, op: WidenOp::Add, rd: 1, rn: 2, rm: Register(3) }), // uaddl2 v1.8h, v2.16b, v3.16b
        (0x0ea33041, Widen { source: Part::Low, size: 2, signed: true, op: WidenOp::SubtractWide, rd: 1, rn: 2, rm: Register(3) }), // ssubw v1.2d, v2.2d, v3.2s
        (0x5fa33041, Widen { source: Part::One, size: 2, signed: true, op: WidenOp::DoublingAdd, rd: 1, rn: 2, rm: place(3, 2, 1) }), // sqdmlal d1, s2, v3.s[1]
        (0x6f4b6841, Widen { source: Part::High, size: 1, signed: false, op: WidenOp::MultiplySubtract, rd: 1, rn: 2, rm: place(11, 1, 4) }), // umlsl2 v1.4s, v2.8h, v11.h[4]
        (0x0e23e041, Widen { source: Part::Low, size: 0, signed: false, op: WidenOp::Polynomial, rd: 1, rn: 2, rm: Register(3) }), // pmull v1.8h, v2.8b, v3.8b
        (0x4f1fa441, WidenShift { high: true, size: 1, signed: true, amount: 15, rd: 1, rn: 2 }), // sshll2 v1.4s, v2.8h, #15
        (0x2ea13841, WidenShift { high: false, size: 2, signed: false, amount: 32, rd: 1, rn: 2 }), // shll v1.2d, v2.2s, #32
        (0x4e212841, Narrow { result: Part::High, size: 0, amount: 0, round: false, op: NarrowOp::Truncate, rd: 1, rn: 2 }), // xtn2 v1.16b, v2.8h
        (0x7f088c41, Narrow { result: Part::One, size: 0, amount: 8, round: true, op: NarrowOp::Saturate { from: true, to: false }, rd: 1, rn: 2 }), // sqrshrun b1, h2, #8
        (0x2ea14841, Narrow { result: Part::Low, size: 2, amount: 0, round: false, op: NarrowOp::Saturate { from: false, to: false }, rd: 1, rn: 2 }), // uqxtn v1.2s, v2.2d
        (0x0f1f8c41, Narrow { result: Part::Low, size: 1, amount: 1, round: true, op: NarrowOp::Truncate, rd: 1, rn: 2 }), // rshrn v1.4h, v2.4s, #1
        (0x6ea36041, NarrowHigh { high: true, size: 2, sub: true, round: true, rd: 1, rn: 2, rm: 3 }), // rsubhn2 v1.4s, v2.2d, v3.2d
        (0x0e839441, Dot { q: false, signed: true, rd: 1, rn: 2, rm: Register(3) }), // sdot v1.2s, v2.8b, v3.8b
        (0x6fb3e841, Dot { q: true, signed: false, rd: 1, rn: 2, rm: place(19, 2, 3) }), // udot v1.4s, v2.16b, v19.4b[3]
    ];
    for (word, arithmetic) in expected {
        let vector = Vector::Arithmetic(arithmetic);
        assert_eq!(decode(word, ALL), Some(Insn::Vector(vector)), "{word:#010x}");
    }
    // 割り当てのない大きさや形と、kwemu に任せる物
    for (word, what) in [
        (0x0ee38441, "add v1.1d, v2.1d, v3.1d"),
        (0x5ea38441, "add s1, s2, s3"),
        (0x0ee3bc41, "addp v1.1d, ..."),
        (0x4ee39c41, "mul v1.2d, v2.2d, v3.2d"),
        (0x6e639c41, "pmul v1.8h, ..."),
        (0x4e23b441, "sqdmulh v1.16b, ..."),
        (0x4e605841, "cnt v1.8h, ..."),
        (0x4ee04841, "cls v1.2d, ..."),
        (0x6e20a841, "cmlt の U が 1"),
        (0x0eb1b841, "addv s1, v2.2s"),
        (0x4ef1b841, "addv d1, v2.2d"),
        (0x5eb1b841, "スカラーの addp s1, v2.2s"),
        (0x4ee12841, "xtn2 v1.2d, ..."),
        (0x5e212841, "スカラーの xtn"),
        (0x0f402441, "srshr v1.1d, v2.1d, #64"),
        (0x5f201441, "ssra s1, s2, #32"),
        (0x2f406441, "sqshlu v1.1d, ..."),
        (0x4e23d041, "sqdmull2 v1.8h, ..."),
        (0x5e230041, "スカラーの saddl"),
        (0x4f038841, "mul v1.16b, ..., v3.b[0]"),
        (0x4e439441, "sdot v1.8h, ..."),
        (0x4ea1c841, "urecpe v1.4s, v2.4s"),
        (0x2ea1c841, "ursqrte v1.2s, v2.2s"),
        (0x4ea1d841, "frecpe v1.4s, v2.4s"),
        (0x1ee38441, "Q の位置が 0 のスカラー"),
        (0xcee38441, "一番上のビットが 1"),
    ] {
        assert_eq!(decode(word, ALL), None, "{what}");
    }
}

/// ベクトルの浮動小数点の計算と、そのスカラーの形
#[rustfmt::skip]
#[test]
fn vector_floats() {
    use FloatVector::*;
    use LaneOperand::Register;
    use Lanes::*;
    let place = |register, size, index| LaneOperand::Element(Element { register, size, index });
    for (word, expected) in [
        (0x4e23d441, Binary { lanes: Full, double: false, op: FloatLaneOp::Basic(BinaryOp::Add), rd: 1, rn: 2, rm: Register(3) }), // fadd v1.4s, v2.4s, v3.4s
        (0x0ea3d441, Binary { lanes: Half, double: false, op: FloatLaneOp::Basic(BinaryOp::Subtract), rd: 1, rn: 2, rm: Register(3) }), // fsub v1.2s, v2.2s, v3.2s
        (0x6e63dc41, Binary { lanes: Full, double: true, op: FloatLaneOp::Basic(BinaryOp::Multiply), rd: 1, rn: 2, rm: Register(3) }), // fmul v1.2d, v2.2d, v3.2d
        (0x6e23fc41, Binary { lanes: Full, double: false, op: FloatLaneOp::Basic(BinaryOp::Divide), rd: 1, rn: 2, rm: Register(3) }), // fdiv v1.4s, v2.4s, v3.4s
        (0x4e23f441, Binary { lanes: Full, double: false, op: FloatLaneOp::Basic(BinaryOp::Maximum), rd: 1, rn: 2, rm: Register(3) }), // fmax v1.4s, v2.4s, v3.4s
        (0x4ea3f441, Binary { lanes: Full, double: false, op: FloatLaneOp::Basic(BinaryOp::Minimum), rd: 1, rn: 2, rm: Register(3) }), // fmin v1.4s, v2.4s, v3.4s
        (0x4e23c441, Binary { lanes: Full, double: false, op: FloatLaneOp::Basic(BinaryOp::MaximumNumber), rd: 1, rn: 2, rm: Register(3) }), // fmaxnm v1.4s, v2.4s, v3.4s
        (0x4ea3c441, Binary { lanes: Full, double: false, op: FloatLaneOp::Basic(BinaryOp::MinimumNumber), rd: 1, rn: 2, rm: Register(3) }), // fminnm v1.4s, v2.4s, v3.4s
        (0x4e63cc41, Binary { lanes: Full, double: true, op: FloatLaneOp::MultiplyAdd { negate: false }, rd: 1, rn: 2, rm: Register(3) }), // fmla v1.2d, v2.2d, v3.2d
        (0x4ea3cc41, Binary { lanes: Full, double: false, op: FloatLaneOp::MultiplyAdd { negate: true }, rd: 1, rn: 2, rm: Register(3) }), // fmls v1.4s, v2.4s, v3.4s
        (0x5e23dc41, Binary { lanes: One, double: false, op: FloatLaneOp::MultiplyExtended, rd: 1, rn: 2, rm: Register(3) }), // fmulx s1, s2, s3
        (0x7ee3d441, Binary { lanes: One, double: true, op: FloatLaneOp::Difference, rd: 1, rn: 2, rm: Register(3) }), // fabd d1, d2, d3
        (0x4e23e441, Binary { lanes: Full, double: false, op: FloatLaneOp::Compare { compare: FloatCompare::Equal, absolute: false }, rd: 1, rn: 2, rm: Register(3) }), // fcmeq v1.4s, v2.4s, v3.4s
        (0x7e63e441, Binary { lanes: One, double: true, op: FloatLaneOp::Compare { compare: FloatCompare::GreaterOrEqual, absolute: false }, rd: 1, rn: 2, rm: Register(3) }), // fcmge d1, d2, d3
        (0x6ee3e441, Binary { lanes: Full, double: true, op: FloatLaneOp::Compare { compare: FloatCompare::Greater, absolute: false }, rd: 1, rn: 2, rm: Register(3) }), // fcmgt v1.2d, v2.2d, v3.2d
        (0x7e23ec41, Binary { lanes: One, double: false, op: FloatLaneOp::Compare { compare: FloatCompare::GreaterOrEqual, absolute: true }, rd: 1, rn: 2, rm: Register(3) }), // facge s1, s2, s3
        (0x2ea3ec41, Binary { lanes: Half, double: false, op: FloatLaneOp::Compare { compare: FloatCompare::Greater, absolute: true }, rd: 1, rn: 2, rm: Register(3) }), // facgt v1.2s, v2.2s, v3.2s
        (0x4e23fc41, Binary { lanes: Full, double: false, op: FloatLaneOp::ReciprocalStep, rd: 1, rn: 2, rm: Register(3) }), // frecps v1.4s, v2.4s, v3.4s
        (0x5ee3fc41, Binary { lanes: One, double: true, op: FloatLaneOp::ReciprocalRootStep, rd: 1, rn: 2, rm: Register(3) }), // frsqrts d1, d2, d3
        (0x4fb31841, Binary { lanes: Full, double: false, op: FloatLaneOp::MultiplyAdd { negate: false }, rd: 1, rn: 2, rm: place(19, 2, 3) }), // fmla v1.4s, v2.4s, v19.s[3]
        (0x5fd35841, Binary { lanes: One, double: true, op: FloatLaneOp::MultiplyAdd { negate: true }, rd: 1, rn: 2, rm: place(19, 3, 1) }), // fmls d1, d2, v19.d[1]
        (0x5fa39041, Binary { lanes: One, double: false, op: FloatLaneOp::Basic(BinaryOp::Multiply), rd: 1, rn: 2, rm: place(3, 2, 1) }), // fmul s1, s2, v3.s[1]
        (0x6fc39041, Binary { lanes: Full, double: true, op: FloatLaneOp::MultiplyExtended, rd: 1, rn: 2, rm: place(3, 3, 0) }), // fmulx v1.2d, v2.2d, v3.d[0]
        (0x6e63d441, Pairwise { q: true, double: true, op: BinaryOp::Add, rd: 1, rn: 2, rm: 3 }), // faddp v1.2d, v2.2d, v3.2d
        (0x2e23f441, Pairwise { q: false, double: false, op: BinaryOp::Maximum, rd: 1, rn: 2, rm: 3 }), // fmaxp v1.2s, v2.2s, v3.2s
        (0x6ea3f441, Pairwise { q: true, double: false, op: BinaryOp::Minimum, rd: 1, rn: 2, rm: 3 }), // fminp v1.4s, v2.4s, v3.4s
        (0x6e23c441, Pairwise { q: true, double: false, op: BinaryOp::MaximumNumber, rd: 1, rn: 2, rm: 3 }), // fmaxnmp v1.4s, v2.4s, v3.4s
        (0x6ea3c441, Pairwise { q: true, double: false, op: BinaryOp::MinimumNumber, rd: 1, rn: 2, rm: 3 }), // fminnmp v1.4s, v2.4s, v3.4s
        (0x7e70d841, Across { lanes: Full, double: true, op: BinaryOp::Add, rd: 1, rn: 2 }), // faddp d1, v2.2d
        (0x7e30d841, Across { lanes: Half, double: false, op: BinaryOp::Add, rd: 1, rn: 2 }), // faddp s1, v2.2s
        (0x7e70f841, Across { lanes: Full, double: true, op: BinaryOp::Maximum, rd: 1, rn: 2 }), // fmaxp d1, v2.2d
        (0x7eb0c841, Across { lanes: Half, double: false, op: BinaryOp::MinimumNumber, rd: 1, rn: 2 }), // fminnmp s1, v2.2s
        (0x6e30f841, Across { lanes: Full, double: false, op: BinaryOp::Maximum, rd: 1, rn: 2 }), // fmaxv s1, v2.4s
        (0x6eb0f841, Across { lanes: Full, double: false, op: BinaryOp::Minimum, rd: 1, rn: 2 }), // fminv s1, v2.4s
        (0x6e30c841, Across { lanes: Full, double: false, op: BinaryOp::MaximumNumber, rd: 1, rn: 2 }), // fmaxnmv s1, v2.4s
        (0x6eb0c841, Across { lanes: Full, double: false, op: BinaryOp::MinimumNumber, rd: 1, rn: 2 }), // fminnmv s1, v2.4s
        (0x4ea0f841, Unary { lanes: Full, double: false, op: FloatLaneUnary::Sign(SignOp::Absolute), rd: 1, rn: 2 }), // fabs v1.4s, v2.4s
        (0x6ee0f841, Unary { lanes: Full, double: true, op: FloatLaneUnary::Sign(SignOp::Negate), rd: 1, rn: 2 }), // fneg v1.2d, v2.2d
        (0x2ea1f841, Unary { lanes: Half, double: false, op: FloatLaneUnary::SquareRoot, rd: 1, rn: 2 }), // fsqrt v1.2s, v2.2s
        (0x4e218841, Unary { lanes: Full, double: false, op: FloatLaneUnary::Round { rounding: Rounding::Nearest, exact: false }, rd: 1, rn: 2 }), // frintn v1.4s, v2.4s
        (0x4ea18841, Unary { lanes: Full, double: false, op: FloatLaneUnary::Round { rounding: Rounding::Up, exact: false }, rd: 1, rn: 2 }), // frintp v1.4s, v2.4s
        (0x4e219841, Unary { lanes: Full, double: false, op: FloatLaneUnary::Round { rounding: Rounding::Down, exact: false }, rd: 1, rn: 2 }), // frintm v1.4s, v2.4s
        (0x4ee19841, Unary { lanes: Full, double: true, op: FloatLaneUnary::Round { rounding: Rounding::Zero, exact: false }, rd: 1, rn: 2 }), // frintz v1.2d, v2.2d
        (0x6e218841, Unary { lanes: Full, double: false, op: FloatLaneUnary::Round { rounding: Rounding::NearestAway, exact: false }, rd: 1, rn: 2 }), // frinta v1.4s, v2.4s
        (0x6e219841, Unary { lanes: Full, double: false, op: FloatLaneUnary::Round { rounding: Rounding::Current, exact: true }, rd: 1, rn: 2 }), // frintx v1.4s, v2.4s
        (0x6ea19841, Unary { lanes: Full, double: false, op: FloatLaneUnary::Round { rounding: Rounding::Current, exact: false }, rd: 1, rn: 2 }), // frinti v1.4s, v2.4s
        (0x4e21a841, Unary { lanes: Full, double: false, op: FloatLaneUnary::ToInteger { rounding: Rounding::Nearest, unsigned: false, fraction: 0 }, rd: 1, rn: 2 }), // fcvtns v1.4s, v2.4s
        (0x6ee1a841, Unary { lanes: Full, double: true, op: FloatLaneUnary::ToInteger { rounding: Rounding::Up, unsigned: true, fraction: 0 }, rd: 1, rn: 2 }), // fcvtpu v1.2d, v2.2d
        (0x4e21b841, Unary { lanes: Full, double: false, op: FloatLaneUnary::ToInteger { rounding: Rounding::Down, unsigned: false, fraction: 0 }, rd: 1, rn: 2 }), // fcvtms v1.4s, v2.4s
        (0x2ea1b841, Unary { lanes: Half, double: false, op: FloatLaneUnary::ToInteger { rounding: Rounding::Zero, unsigned: true, fraction: 0 }, rd: 1, rn: 2 }), // fcvtzu v1.2s, v2.2s
        (0x6e21c841, Unary { lanes: Full, double: false, op: FloatLaneUnary::ToInteger { rounding: Rounding::NearestAway, unsigned: true, fraction: 0 }, rd: 1, rn: 2 }), // fcvtau v1.4s, v2.4s
        (0x4e61d841, Unary { lanes: Full, double: true, op: FloatLaneUnary::FromInteger { unsigned: false, fraction: 0 }, rd: 1, rn: 2 }), // scvtf v1.2d, v2.2d
        (0x6f3fe441, Unary { lanes: Full, double: false, op: FloatLaneUnary::FromInteger { unsigned: true, fraction: 1 }, rd: 1, rn: 2 }), // ucvtf v1.4s, v2.4s, #0x1
        (0x5f40e441, Unary { lanes: One, double: true, op: FloatLaneUnary::FromInteger { unsigned: false, fraction: 64 }, rd: 1, rn: 2 }), // scvtf d1, d2, #0x40
        (0x4f7cfc41, Unary { lanes: Full, double: true, op: FloatLaneUnary::ToInteger { rounding: Rounding::Zero, unsigned: false, fraction: 4 }, rd: 1, rn: 2 }), // fcvtzs v1.2d, v2.2d, #0x4
        (0x7f20fc41, Unary { lanes: One, double: false, op: FloatLaneUnary::ToInteger { rounding: Rounding::Zero, unsigned: true, fraction: 32 }, rd: 1, rn: 2 }), // fcvtzu s1, s2, #0x20
        (0x5ee0c841, Unary { lanes: One, double: true, op: FloatLaneUnary::CompareZero(ZeroCompare::Greater), rd: 1, rn: 2 }), // fcmgt d1, d2, #0.0
        (0x6ea0c841, Unary { lanes: Full, double: false, op: FloatLaneUnary::CompareZero(ZeroCompare::GreaterOrEqual), rd: 1, rn: 2 }), // fcmge v1.4s, v2.4s, #0.0
        (0x4ea0d841, Unary { lanes: Full, double: false, op: FloatLaneUnary::CompareZero(ZeroCompare::Equal), rd: 1, rn: 2 }), // fcmeq v1.4s, v2.4s, #0.0
        (0x7ea0d841, Unary { lanes: One, double: false, op: FloatLaneUnary::CompareZero(ZeroCompare::LessOrEqual), rd: 1, rn: 2 }), // fcmle s1, s2, #0.0
        (0x4ee0e841, Unary { lanes: Full, double: true, op: FloatLaneUnary::CompareZero(ZeroCompare::Less), rd: 1, rn: 2 }), // fcmlt v1.2d, v2.2d, #0.0
        (0x0e217841, Lengthen { high: false, from: Format::Half, rd: 1, rn: 2 }), // fcvtl v1.4s, v2.4h
        (0x4e617841, Lengthen { high: true, from: Format::Single, rd: 1, rn: 2 }), // fcvtl2 v1.2d, v2.4s
        (0x0e616841, Shorten { high: false, from: Format::Double, rd: 1, rn: 2 }), // fcvtn v1.2s, v2.2d
        (0x4e216841, Shorten { high: true, from: Format::Single, rd: 1, rn: 2 }), // fcvtn2 v1.8h, v2.4s
    ] {
        assert_eq!(decode(word, ALL), Some(Insn::FloatVector(expected)), "{word:#010x}");
    }
    for (word, what) in [
        // 任せる物と、後の版の拡張
        (0x4ea1d841, "frecpe v1.4s, v2.4s"),
        (0x5ee1d841, "frecpe d1, d2"),
        (0x6ee1d841, "frsqrte v1.2d, v2.2d"),
        (0x5ea1f841, "frecpx s1, s2"),
        (0x4ea1c841, "urecpe v1.4s, v2.4s"),
        (0x2ea1c841, "ursqrte v1.2s, v2.2s"),
        (0x2e616841, "fcvtxn v1.2s, v2.2d"),
        (0x6e616841, "fcvtxn2 v1.4s, v2.2d"),
        (0x7e616841, "fcvtxn s1, d2"),
        (0x4e21e841, "frint32z v1.4s, v2.4s"),
        (0x6e61f841, "frint64x v1.2d, v2.2d"),
        (0x0e431441, "fadd v1.4h, v2.4h, v3.4h"),
        (0x0e23ec41, "fmlal v1.2s, v2.2h, v3.2h"),
        (0x6e83e441, "fcadd v1.4s, v2.4s, v3.4s, #90"),
        (0x6e83c441, "fcmla v1.4s, v2.4s, v3.4s, #0"),
        (0xce63c041, "sm3partw1 v1.4s, v2.4s, v3.4s"),
        (0xcec08441, "sm4e v1.4s, v2.4s"),
        // 未割り当ての符号
        (0x0e63d441, "fadd v1.1d, v2.1d, v3.1d"),
        (0x5e23d441, "スカラーの fadd s1, s2, s3"),
        (0x4ea3dc41, "fmulx の size の上位が 1"),
        (0x4e23ec41, "facge の U が 0"),
        (0x2e63d441, "faddp v1.1d, ..."),
        (0x7e23d441, "スカラーの faddp s1, s2, s3"),
        (0x4e30f841, "fmaxv の U が 0"),
        (0x6e70f841, "fmaxv d1, v2.2d"),
        (0x2e30f841, "fmaxv s1, v2.2s"),
        (0x6e30d841, "faddv"),
        (0x7eb0d841, "faddp d1 の size の上位が 1"),
        (0x5e218841, "スカラーの frintn"),
        (0x5ea0f841, "スカラーの fabs"),
        (0x6e617841, "fcvtl2 の U が 1"),
        (0x5e616841, "スカラーの fcvtn"),
        (0x0e61d841, "scvtf v1.1d, v2.1d"),
        (0x0f7ce441, "scvtf v1.1d, v2.1d, #4"),
        (0x4f1fe441, "scvtf v1.8h, v2.8h, #1"),
        (0x0fc31041, "fmla v1.1d, v2.1d, v3.d[0]"),
        (0x4fe31041, "fmla v1.2d, ... の L が 1"),
        (0x4f031041, "fmla v1.8h, ..., v3.h[0]"),
        (0x4f431041, "fmla の size が 01"),
        (0x6fa31041, "fmla (要素) の U が 1"),
    ] {
        assert_eq!(decode(word, ALL), None, "{what}");
    }
}

#[rustfmt::skip]
#[test]
fn cryptographic_extensions() {
    use Crypto::*;
    for (word, feature, expected) in [
        (0x4e284841, Features::AES, Aes { op: AesOp::Encrypt, rd: 1, rn: 2 }), // aese v1.16b, v2.16b
        (0x4e285841, Features::AES, Aes { op: AesOp::Decrypt, rd: 1, rn: 2 }), // aesd v1.16b, v2.16b
        (0x4e286841, Features::AES, Aes { op: AesOp::MixColumns, rd: 1, rn: 2 }), // aesmc v1.16b, v2.16b
        (0x4e287841, Features::AES, Aes { op: AesOp::InverseMixColumns, rd: 1, rn: 2 }), // aesimc v1.16b, v2.16b
        (0x0ee3e041, Features::PMULL, Multiply { high: false, rd: 1, rn: 2, rm: 3 }), // pmull v1.1q, v2.1d, v3.1d
        (0x4ee3e041, Features::PMULL, Multiply { high: true, rd: 1, rn: 2, rm: 3 }), // pmull2 v1.1q, v2.2d, v3.2d
        (0x5e030041, Features::SHA1, Sha1Hash { op: Sha1Op::Choose, rd: 1, rn: 2, rm: 3 }), // sha1c q1, s2, v3.4s
        (0x5e031041, Features::SHA1, Sha1Hash { op: Sha1Op::Parity, rd: 1, rn: 2, rm: 3 }), // sha1p q1, s2, v3.4s
        (0x5e032041, Features::SHA1, Sha1Hash { op: Sha1Op::Majority, rd: 1, rn: 2, rm: 3 }), // sha1m q1, s2, v3.4s
        (0x5e280841, Features::SHA1, Sha1Rotate { rd: 1, rn: 2 }), // sha1h s1, s2
        (0x5e033041, Features::SHA1, Sha1Start { rd: 1, rn: 2, rm: 3 }), // sha1su0 v1.4s, v2.4s, v3.4s
        (0x5e281841, Features::SHA1, Sha1Finish { rd: 1, rn: 2 }), // sha1su1 v1.4s, v2.4s
        (0x5e034041, Features::SHA2, Sha256Hash { second: false, rd: 1, rn: 2, rm: 3 }), // sha256h q1, q2, v3.4s
        (0x5e035041, Features::SHA2, Sha256Hash { second: true, rd: 1, rn: 2, rm: 3 }), // sha256h2 q1, q2, v3.4s
        (0x5e282841, Features::SHA2, Sha256Start { rd: 1, rn: 2 }), // sha256su0 v1.4s, v2.4s
        (0x5e036041, Features::SHA2, Sha256Finish { rd: 1, rn: 2, rm: 3 }), // sha256su1 v1.4s, v2.4s, v3.4s
        (0xce638041, Features::SHA512, Sha512Hash { second: false, rd: 1, rn: 2, rm: 3 }), // sha512h q1, q2, v3.2d
        (0xce638441, Features::SHA512, Sha512Hash { second: true, rd: 1, rn: 2, rm: 3 }), // sha512h2 q1, q2, v3.2d
        (0xcec08041, Features::SHA512, Sha512Start { rd: 1, rn: 2 }), // sha512su0 v1.2d, v2.2d
        (0xce638841, Features::SHA512, Sha512Finish { rd: 1, rn: 2, rm: 3 }), // sha512su1 v1.2d, v2.2d, v3.2d
        (0xce031041, Features::SHA3, ExclusiveOr { rd: 1, rn: 2, rm: 3, ra: 4 }), // eor3 v1.16b, v2.16b, v3.16b, v4.16b
        (0xce231041, Features::SHA3, ClearExclusiveOr { rd: 1, rn: 2, rm: 3, ra: 4 }), // bcax v1.16b, v2.16b, v3.16b, v4.16b
        (0xce638c41, Features::SHA3, RotateExclusiveOr { rd: 1, rn: 2, rm: 3 }), // rax1 v1.2d, v2.2d, v3.2d
        (0xce83fc41, Features::SHA3, ExclusiveOrRotate { rd: 1, rn: 2, rm: 3, amount: 63 }), // xar v1.2d, v2.2d, v3.2d, #0x3f
    ] {
        assert_eq!(decode(word, feature), Some(Insn::Crypto(expected)), "{word:#010x}");
        assert_eq!(decode(word, ALL.without(feature)), None, "{word:#010x}");
    }
    for word in [
        0x4e684841, // aese の size が 01
        0x0e284841, // aese の Q が 0
        0x4e288841, // aese の隣
        0x5e037041, // sha256su1 の隣
        0x5e430041, // sha1c の size が 01
        0x5e283841, // sha256su0 の隣
        0xce63c041, // sm3partw1
        0xcec08441, // sm4e
        0xce431041, // sm3ss1
        0x0ea3e041, // pmull v1.2d, v2.2s, v3.2s
    ] {
        assert_eq!(decode(word, ALL), None, "{word:#010x}");
    }
}

#[test]
fn disabled_features_are_refused() {
    for (word, feature) in [
        (0x9ac34c41, Features::CRC32),   // crc32x w1, w2, x3
        (0xf8e18062, Features::LSE),     // swpal x1, x2, [x3]
        (0x88e1fc62, Features::LSE),     // casal w1, w2, [x3]
        (0x48227cc4, Features::LSE),     // casp x2, x3, x4, x5, [x6]
        (0x1e7e0041, Features::JSCVT),   // fjcvtzs w1, d2
        (0x4e839441, Features::DOTPROD), // sdot v1.4s, v2.16b, v3.16b
        (0x2fa3e041, Features::DOTPROD), // udot v1.2s, v2.8b, v3.4b[1]
    ] {
        assert_eq!(decode(word, Features::NONE), None, "{word:#010x}");
        let all = [
            Features::CRC32,
            Features::LSE,
            Features::JSCVT,
            Features::DOTPROD,
        ];
        let others = all.into_iter().filter(|other| *other != feature);
        for other in others {
            assert_eq!(decode(word, other), None, "{word:#010x}");
        }
        assert_eq!(decode(word, feature).unwrap().features(), feature);
    }
    // LDAPR は、どの拡張にも属さない
    assert!(decode(0xf8bfc041, Features::NONE).is_some());
}

#[test]
fn blocks_end_where_the_next_instruction_may_not_run() {
    let ends = |word| decode(word, ALL).unwrap().ends_block();
    for word in [
        0x17ffffff, 0x95ffffff, 0xd61f0020, 0xd65f03c0, 0xd4000001,
        0xd51b4401, // msr fpcr, x1
        0xd51b4421, // msr fpsr, x1
    ] {
        assert!(ends(word), "{word:#010x}");
    }
    for word in [
        0x5400004b, 0xb5800001, 0xb70c0003, 0xd503201f, 0xf9400041,
        0xd51b4201, // msr nzcv, x1
        0xd53b4401, // mrs x1, fpcr
        0x1e622820, // fadd d0, d1, d2
    ] {
        assert!(!ends(word), "{word:#010x}");
    }
}

/// どの符号でも panic せず、結果が約束した範囲に収まる。
#[test]
fn any_word_is_decoded_safely() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 16) as u32
    };
    // 上位 22 ビットは 3 つに 1 つを調べ、下位の Rn と Rd は無作為に選ぶ
    for high in (0..1 << 22).step_by(3) {
        for word in [high << 10 | random() & 0x3ff, random()] {
            let Some(insn) = decode(word, ALL) else {
                continue;
            };
            match insn {
                Insn::Data(Data::Move { rd: X(n), .. } | Data::Unary { rd: X(n), .. }) => {
                    assert!(n <= 30, "{word:#010x}");
                }
                Insn::Data(Data::Logic {
                    sf: false,
                    operand: Operand::Immediate(value),
                    ..
                }) => assert!(value <= u64::from(u32::MAX), "{word:#010x}"),
                Insn::Access(Access { size, data, .. }) => {
                    let vector = matches!(
                        data,
                        DataRegisters::Vector(_) | DataRegisters::VectorPair(..)
                    );
                    assert!(size <= if vector { 4 } else { 3 }, "{word:#010x}");
                }
                Insn::Structure(structure) => {
                    let bytes = structure.bytes();
                    assert!((1..=64).contains(&bytes), "{word:#010x}");
                    if let Shape::One { index } = structure.shape {
                        assert!(index << structure.size < 16, "{word:#010x}");
                    }
                }
                Insn::Exclusive { size, .. }
                | Insn::Atomic { size, .. }
                | Insn::CompareSwap { size, .. } => assert!(size <= 3, "{word:#010x}"),
                _ => {}
            }
        }
    }
}
