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

/// kwemu が違法とする物と、kwemu に任せる物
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
        0x1e622820, // fadd d0, d1, d2
        0x4ea28420, // add v0.4s, v1.4s, v2.4s
        0x4e284820, // aese v0.16b, v1.16b
        0x4c407020, // ld1 {v0.16b}, [x1]
    ];
    for word in words {
        assert_eq!(decode(word, ALL), None, "{word:#010x}");
    }
}

#[test]
fn disabled_features_are_refused() {
    for (word, feature) in [
        (0x9ac34c41, Features::CRC32), // crc32x w1, w2, x3
        (0xf8e18062, Features::LSE),   // swpal x1, x2, [x3]
        (0x88e1fc62, Features::LSE),   // casal w1, w2, [x3]
        (0x48227cc4, Features::LSE),   // casp x2, x3, x4, x5, [x6]
    ] {
        assert_eq!(decode(word, Features::NONE), None, "{word:#010x}");
        let others = [Features::CRC32, Features::LSE]
            .into_iter()
            .filter(|other| *other != feature);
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
    for word in [0x17ffffff, 0x95ffffff, 0xd61f0020, 0xd65f03c0, 0xd4000001] {
        assert!(ends(word), "{word:#010x}");
    }
    for word in [0x5400004b, 0xb5800001, 0xb70c0003, 0xd503201f, 0xf9400041] {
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
                Insn::Exclusive { size, .. }
                | Insn::Atomic { size, .. }
                | Insn::CompareSwap { size, .. } => assert!(size <= 3, "{word:#010x}"),
                _ => {}
            }
        }
    }
}
