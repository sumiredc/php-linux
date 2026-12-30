//! A64 の命令の解読。整数、分岐、メモリ、浮動小数点、ベクトル、暗号の拡張を扱う。
//!
//! go-linux の `internal/translate` の `decode.go` と `a64sem.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 正確に知っている符号だけを受け付け、他は全て None にして kwemu に任せる。kwemu が
//! `KW_EV_ILLEGAL` にする符号を受け付けると、違法な命令がホストで動いてしまう。

use crate::features::Features;
use crate::insn::*;

mod arithmetic;
mod crypto;
mod float_vector;
mod vector;

/// 命令を 1 つ解読する。
///
/// None なら、kwemu に 1 命令だけ実行させる。`enabled` にない拡張の命令も None になる。
pub fn decode(word: u32, enabled: Features) -> Option<Insn> {
    let insn = match bits(word, 28, 25) {
        0b1000 | 0b1001 => data_immediate(word),
        0b1010 | 0b1011 => branch_or_system(word),
        0b0100 | 0b0110 | 0b1100 | 0b1110 => load_store(word),
        0b0101 | 0b1101 => data_register(word).map(Insn::Data),
        0b0111 | 0b1111 => float(word)
            .map(Insn::Float)
            .or_else(|| vector::vector(word).map(Insn::Vector))
            .or_else(|| {
                let arithmetic = arithmetic::arithmetic(word)?;
                Some(Insn::Vector(Vector::Arithmetic(arithmetic)))
            })
            .or_else(|| float_vector::float_vector(word).map(Insn::FloatVector))
            .or_else(|| crypto::crypto(word).map(Insn::Crypto)),
        _ => None, // 未割り当て、SVE
    }?;
    enabled.contains(insn.features()).then_some(insn)
}

fn bits(word: u32, high: u32, low: u32) -> u32 {
    word >> low & ((1 << (high - low + 1)) - 1)
}

fn bit(word: u32, at: u32) -> bool {
    word >> at & 1 == 1
}

/// `high` から `low` までのビットを、符号付きの数として読む。
fn signed(word: u32, high: u32, low: u32) -> i64 {
    i64::from((word << (31 - high)) as i32 >> (31 - high + low))
}

/// 31 番が XZR になるレジスタ
fn reg(word: u32, low: u32) -> Reg {
    match bits(word, low + 4, low) {
        31 => Reg::Zr,
        n => Reg::X(n as u8),
    }
}

/// 31 番が SP になるレジスタ
fn reg_or_sp(word: u32, low: u32) -> Reg {
    match reg(word, low) {
        Reg::Zr => Reg::Sp,
        reg => reg,
    }
}

const RD: u32 = 0; // Rt も同じ位置
const RN: u32 = 5;
const RA: u32 = 10; // Rt2 も同じ位置
const RM: u32 = 16; // Rs も同じ位置

fn data_immediate(word: u32) -> Option<Insn> {
    let sf = bit(word, 31);
    let rd = reg(word, RD);
    let rn = reg(word, RN);
    let op = bits(word, 30, 29);
    let n = bit(word, 22);
    let (immr, imms) = (bits(word, 21, 16), bits(word, 15, 10));
    // 32 ビットの命令は、32 以上の位置を指せない
    let in_width = sf || immr < 32 && imms < 32;
    let data = match bits(word, 25, 23) {
        0 | 1 => {
            let offset = signed(word, 23, 5) << 2 | i64::from(op);
            return Some(Insn::Address {
                rd,
                page: sf,
                offset: if sf { offset << 12 } else { offset },
            });
        }
        2 => {
            let set_flags = bit(word, 29);
            Data::AddSub {
                sf,
                sub: bit(word, 30),
                set_flags,
                rd: if set_flags { rd } else { reg_or_sp(word, RD) },
                rn: reg_or_sp(word, RN),
                operand: Operand::Immediate(
                    u64::from(bits(word, 21, 10)) << if n { 12 } else { 0 },
                ),
            }
        }
        4 => {
            let (op, set_flags) = logic_op(op);
            Data::Logic {
                sf,
                op,
                invert: false,
                set_flags,
                rd: if set_flags { rd } else { reg_or_sp(word, RD) },
                rn,
                operand: Operand::Immediate(bit_mask(sf, n, immr, imms)?),
            }
        }
        5 => {
            let shift = bits(word, 22, 21) * 16;
            if !sf && shift >= 32 {
                return None;
            }
            let value = bits(word, 20, 5);
            let placed = u64::from(value) << shift;
            match op {
                0 if sf => Data::Move { rd, value: !placed },
                0 => Data::Move {
                    rd,
                    value: u64::from(!(placed as u32)),
                },
                2 => Data::Move { rd, value: placed },
                3 => Data::MoveKeep {
                    sf,
                    rd,
                    value: value as u16,
                    shift: shift as u8,
                },
                _ => return None,
            }
        }
        6 if n == sf && in_width => Data::Bitfield {
            sf,
            op: match op {
                0 => BitfieldOp::Signed,
                1 => BitfieldOp::Insert,
                2 => BitfieldOp::Unsigned,
                _ => return None,
            },
            rd,
            rn,
            rotate: immr as u8,
            last: imms as u8,
        },
        // ここでの immr は Rm
        7 if op == 0 && n == sf && !bit(word, 21) && (sf || imms < 32) => Data::Extract {
            sf,
            rd,
            rn,
            rm: reg(word, RM),
            lsb: imms as u8,
        },
        _ => return None,
    };
    Some(Insn::Data(data))
}

/// 演算と、フラグを書くか
fn logic_op(opc: u32) -> (LogicOp, bool) {
    match opc {
        0 => (LogicOp::And, false),
        1 => (LogicOp::Or, false),
        2 => (LogicOp::Xor, false),
        _ => (LogicOp::And, true),
    }
}

/// 論理演算の即値。`size` ビットの中の続いた 1 を右に回し、レジスタ全体に繰り返した値になる。
fn bit_mask(sf: bool, n: bool, immr: u32, imms: u32) -> Option<u64> {
    if n && !sf {
        return None;
    }
    let length = (u32::from(n) << 6 | !imms & 0x3f).checked_ilog2()?;
    let size = 1 << length;
    let (rotate, last) = (immr & (size - 1), imms & (size - 1));
    // 全て 1 の値は表せない。size が 1 の符号も、ここで外れる
    if last == size - 1 {
        return None;
    }
    let ones = (1 << (last + 1)) - 1;
    let mask = u64::MAX >> (64 - size);
    let element = match rotate {
        0 => ones,
        _ => (ones >> rotate | ones << (size - rotate)) & mask,
    };
    let value = element * (u64::MAX / mask);
    Some(if sf { value } else { value & 0xffff_ffff })
}

fn shift_op(code: u32) -> Shift {
    match code {
        0 => Shift::Left,
        1 => Shift::LogicalRight,
        2 => Shift::ArithmeticRight,
        _ => Shift::RotateRight,
    }
}

fn data_register(word: u32) -> Option<Data> {
    let sf = bit(word, 31);
    let (rd, rn, rm) = (reg(word, RD), reg(word, RN), reg(word, RM));
    let sub = bit(word, 30);
    let set_flags = bit(word, 29);
    let imm6 = bits(word, 15, 10);

    if !bit(word, 28) {
        let shift = shift_op(bits(word, 23, 22));
        let shifted = Operand::Shifted {
            rm,
            shift,
            amount: imm6 as u8,
        };
        return match (bit(word, 24), bit(word, 21)) {
            (false, invert) if sf || imm6 < 32 => {
                let (op, set_flags) = logic_op(bits(word, 30, 29));
                Some(Data::Logic {
                    sf,
                    op,
                    invert,
                    set_flags,
                    rd,
                    rn,
                    operand: shifted,
                })
            }
            (true, false) if shift != Shift::RotateRight && (sf || imm6 < 32) => {
                Some(Data::AddSub {
                    sf,
                    sub,
                    set_flags,
                    rd,
                    rn,
                    operand: shifted,
                })
            }
            (true, true) if bits(word, 23, 22) == 0 && bits(word, 12, 10) <= 4 => {
                Some(Data::AddSub {
                    sf,
                    sub,
                    set_flags,
                    rd: if set_flags { rd } else { reg_or_sp(word, RD) },
                    rn: reg_or_sp(word, RN),
                    operand: Operand::Extended {
                        rm,
                        extend: extend(word),
                        amount: bits(word, 12, 10) as u8,
                    },
                })
            }
            _ => None,
        };
    }

    match bits(word, 24, 21) {
        0 if imm6 == 0 => Some(Data::AddSubCarry {
            sf,
            sub,
            set_flags,
            rd,
            rn,
            rm,
        }),
        2 if set_flags && !bit(word, 10) && !bit(word, 4) => Some(Data::CompareIf {
            sf,
            sub,
            condition: bits(word, 15, 12) as u8,
            otherwise: bits(word, 3, 0) as u8,
            rn,
            operand: if bit(word, 11) {
                Operand::Immediate(u64::from(bits(word, 20, 16)))
            } else {
                Operand::Shifted {
                    rm,
                    shift: Shift::Left,
                    amount: 0,
                }
            },
        }),
        4 if !set_flags && !bit(word, 11) => Some(Data::Select {
            sf,
            condition: bits(word, 15, 12) as u8,
            invert: sub,
            increment: bit(word, 10),
            rd,
            rn,
            rm,
        }),
        6 if set_flags => None,
        6 if sub => {
            let op = match imm6 {
                0 => UnaryOp::ReverseBits,
                1 => UnaryOp::ReverseBytes { size: 1 },
                2 => UnaryOp::ReverseBytes { size: 2 },
                3 if sf => UnaryOp::ReverseBytes { size: 3 },
                4 => UnaryOp::LeadingZeros,
                5 => UnaryOp::LeadingSigns,
                _ => return None,
            };
            (bits(word, 20, 16) == 0).then_some(Data::Unary { sf, op, rd, rn })
        }
        6 => match imm6 {
            2 | 3 => Some(Data::Divide {
                sf,
                signed: imm6 == 3,
                rd,
                rn,
                rm,
            }),
            8..=11 => Some(Data::ShiftBy {
                sf,
                shift: shift_op(imm6 & 3),
                rd,
                rn,
                rm,
            }),
            // 64 ビットの値を足す形だけ、sf が 1 になる
            16..=23 if sf == (imm6 & 3 == 3) => Some(Data::Crc32 {
                castagnoli: imm6 & 4 != 0,
                size: (imm6 & 3) as u8,
                rd,
                rn,
                rm,
            }),
            _ => None,
        },
        8..=15 => multiply(word),
        _ => None,
    }
}

fn multiply(word: u32) -> Option<Data> {
    let sf = bit(word, 31);
    let (rd, rn, rm, ra) = (reg(word, RD), reg(word, RN), reg(word, RM), reg(word, RA));
    let sub = bit(word, 15);
    let signed = !bit(word, 23);
    if bits(word, 30, 29) != 0 {
        return None;
    }
    match bits(word, 23, 21) {
        0 => Some(Data::Multiply {
            sf,
            sub,
            rd,
            rn,
            rm,
            ra,
        }),
        1 | 5 if sf => Some(Data::MultiplyLong {
            signed,
            sub,
            rd,
            rn,
            rm,
            ra,
        }),
        2 | 6 if sf && !sub && ra == Reg::Zr => Some(Data::MultiplyHigh { signed, rd, rn, rm }),
        _ => None,
    }
}

/// `option` の欄 (UXTB〜SXTX)
fn extend(word: u32) -> Extend {
    Extend {
        signed: bit(word, 15),
        size: bits(word, 14, 13) as u8,
    }
}

fn branch_or_system(word: u32) -> Option<Insn> {
    let rt = reg(word, RD);
    match bits(word, 31, 24) {
        0x14..=0x17 | 0x94..=0x97 => Some(Insn::Branch {
            link: bit(word, 31),
            offset: signed(word, 25, 0) << 2,
        }),
        0x34 | 0x35 | 0xb4 | 0xb5 => Some(Insn::CompareBranch {
            sf: bit(word, 31),
            nonzero: bit(word, 24),
            rt,
            offset: signed(word, 23, 5) << 2,
        }),
        0x36 | 0x37 | 0xb6 | 0xb7 => Some(Insn::TestBranch {
            nonzero: bit(word, 24),
            rt,
            bit: (bits(word, 31, 31) << 5 | bits(word, 23, 19)) as u8,
            offset: signed(word, 18, 5) << 2,
        }),
        // ビット 4 が 1 の物は、後の版で足された BC.cond
        0x54 if !bit(word, 4) => Some(Insn::BranchIf {
            condition: bits(word, 3, 0) as u8,
            offset: signed(word, 23, 5) << 2,
        }),
        0xd4 if bits(word, 23, 21) == 0 && bits(word, 4, 0) == 1 => Some(Insn::Syscall),
        // 他のビットに値がある物は、ポインタ認証付きの分岐など
        0xd6 if word & 0x009f_fc1f == 0x001f_0000 && bits(word, 22, 21) <= 2 => {
            Some(Insn::BranchRegister {
                link: bits(word, 22, 21) == 1,
                rn: reg(word, RN),
            })
        }
        0xd5 if bits(word, 23, 22) == 0 => system(word),
        _ => None,
    }
}

fn system(word: u32) -> Option<Insn> {
    let read = bit(word, 21);
    let rt = reg(word, RD);
    let code = (
        bits(word, 18, 16),
        bits(word, 15, 12),
        bits(word, 11, 8),
        bits(word, 7, 5),
    );
    match (bits(word, 20, 19), read) {
        (0, false) if rt == Reg::Zr => match code {
            (3, 2, _, _) => Some(Insn::Nop), // ヒント。未割り当ての物も含む
            (3, 3, _, 2) => Some(Insn::ClearExclusive),
            (3, 3, _, 4..=6) => Some(Insn::Nop), // DSB、DMB、ISB
            _ => None,
        },
        // DC CVAU や IC IVAU は、変換した物の無効化が要るため kwemu に任せる
        (1, false) if code == (3, 7, 4, 1) => Some(Insn::ZeroBlock { address: rt }),
        (3, true) => Some(Insn::ReadSystem {
            rt,
            value: system_value(code)?,
        }),
        (3, false) => Some(Insn::WriteSystem {
            rt,
            register: system_register(code)?,
        }),
        _ => None,
    }
}

type SystemCode = (u32, u32, u32, u32); // op1, CRn, CRm, op2

fn system_register(code: SystemCode) -> Option<SystemRegister> {
    match code {
        (3, 13, 0, 2) => Some(SystemRegister::ThreadPointer),
        (3, 4, 2, 0) => Some(SystemRegister::Flags),
        (3, 4, 4, 0) => Some(SystemRegister::Fpcr),
        (3, 4, 4, 1) => Some(SystemRegister::Fpsr),
        _ => None,
    }
}

/// 定数は、固定した版の kwemu が返す値。
fn system_value(code: SystemCode) -> Option<SystemValue> {
    let value = match code {
        (3, 14, 0, 2) => return Some(SystemValue::Counter), // CNTVCT_EL0
        (3, 0, 0, 1) => 0x8444_c004,                        // CTR_EL0
        (3, 0, 0, 7) => 4,                                  // DCZID_EL0
        (3, 13, 0, 3) => 0,                                 // TPIDRRO_EL0
        (3, 14, 0, 0) => 1_000_000_000,                     // CNTFRQ_EL0
        (0, 0, 0, 0) => 0x000f_0000,                        // MIDR_EL1
        (0, 0, 0, 5) => 0x8000_0000,                        // MPIDR_EL1
        (0, 0, 0, 6) => 0,                                  // REVIDR_EL1
        (0, 0, 4, 0) => 0x11,                               // ID_AA64PFR0_EL1
        (0, 0, 5, 0) => 0x6,                                // ID_AA64DFR0_EL1
        (0, 0, 7, 0) => 0x0000_0111_ff00_0000,              // ID_AA64MMFR0_EL1
        // ID_AA64ISAR0_EL1 と ID_AA64ISAR1_EL1 は、有効な拡張によって変わる
        (0, 0, 6, 0 | 1) => return None,
        // 他の ID レジスタ。CRm が 8 以上の物は、kwemu の版によっては違法なので任せる
        (0, 0, 2..=7, _) => 0,
        _ => return system_register(code).map(SystemValue::Register),
    };
    Some(SystemValue::Constant(value))
}

fn load_store(word: u32) -> Option<Insn> {
    let vector = bit(word, 26);
    match bits(word, 29, 27) {
        1 if !vector && !bit(word, 24) => exclusive_or_ordered(word),
        1 if vector => vector::structure(word).map(Insn::Structure),
        3 if !bit(word, 24) => literal(word),
        5 => pair(word),
        7 if bits(word, 25, 24) == 0 && bit(word, 21) && bits(word, 11, 10) == 0 && !vector => {
            atomic(word)
        }
        7 if !bit(word, 25) => single(word),
        _ => None, // LDAPUR など
    }
}

fn exclusive_or_ordered(word: u32) -> Option<Insn> {
    let size = bits(word, 31, 30) as u8;
    let load = bit(word, 22);
    let (rs, rt, rt2) = (reg(word, RM), reg(word, RD), reg(word, RA));
    let base = reg_or_sp(word, RN);
    match (bit(word, 23), bit(word, 21)) {
        (true, true) if rt2 == Reg::Zr => Some(Insn::CompareSwap {
            size,
            expected: DataRegisters::General(rs),
            new: DataRegisters::General(rt),
            base,
        }),
        (true, false) if bit(word, 15) && rs == Reg::Zr && rt2 == Reg::Zr => Some(ordered(
            word,
            if load {
                AccessOp::Load
            } else {
                AccessOp::Store
            },
        )),
        // CASP。レジスタの組は、偶数番から始まる
        (false, true) if size < 2 => {
            (rt2 == Reg::Zr && !bit(word, RM) && !bit(word, RD)).then(|| Insn::CompareSwap {
                size: size + 2,
                expected: DataRegisters::GeneralPair(rs, reg(word | 1 << RM, RM)),
                new: DataRegisters::GeneralPair(rt, reg(word | 1 << RD, RD)),
                base,
            })
        }
        (false, is_pair) if (is_pair || rt2 == Reg::Zr) && (!load || rs == Reg::Zr) => {
            Some(Insn::Exclusive {
                op: if load {
                    ExclusiveOp::Load
                } else {
                    ExclusiveOp::Store { status: rs }
                },
                size,
                data: if is_pair {
                    DataRegisters::GeneralPair(rt, rt2)
                } else {
                    DataRegisters::General(rt)
                },
                base,
            })
        }
        _ => None,
    }
}

/// LDAR、STLR、LDAPR。CPU が 1 つなので、番地が揃っている条件だけが普通の読み書きと違う
fn ordered(word: u32, op: AccessOp) -> Insn {
    Insn::Access(Access {
        op,
        size: bits(word, 31, 30) as u8,
        data: DataRegisters::General(reg(word, RD)),
        address: AddressMode::Offset {
            base: reg_or_sp(word, RN),
            offset: 0,
        },
        aligned: true,
    })
}

fn atomic(word: u32) -> Option<Insn> {
    let op = match bits(word, 15, 12) {
        0 => AtomicOp::Add,
        1 => AtomicOp::Clear,
        2 => AtomicOp::Xor,
        3 => AtomicOp::Or,
        4 => AtomicOp::SignedMax,
        5 => AtomicOp::SignedMin,
        6 => AtomicOp::UnsignedMax,
        7 => AtomicOp::UnsignedMin,
        8 => AtomicOp::Swap,
        // LDAPR。kwemu では、拡張に関係なく動く
        12 if bits(word, 23, 22) == 2 && reg(word, RM) == Reg::Zr => {
            return Some(ordered(word, AccessOp::Load));
        }
        _ => return None,
    };
    Some(Insn::Atomic {
        op,
        size: bits(word, 31, 30) as u8,
        rs: reg(word, RM),
        rt: reg(word, RD),
        base: reg_or_sp(word, RN),
    })
}

fn literal(word: u32) -> Option<Insn> {
    let (op, size, data) = match (bit(word, 26), bits(word, 31, 30)) {
        (true, 3) => return None,
        (true, opc) => (
            AccessOp::Load,
            opc + 2,
            DataRegisters::Vector(bits(word, 4, 0) as u8),
        ),
        (false, 3) => return Some(Insn::Nop), // PRFM
        (false, opc) => (
            if opc == 2 {
                AccessOp::LoadSigned64
            } else {
                AccessOp::Load
            },
            if opc == 1 { 3 } else { 2 },
            DataRegisters::General(reg(word, RD)),
        ),
    };
    Some(Insn::Access(Access {
        op,
        size: size as u8,
        data,
        address: AddressMode::Literal {
            offset: signed(word, 23, 5) << 2,
        },
        aligned: false,
    }))
}

fn pair(word: u32) -> Option<Insn> {
    let opc = bits(word, 31, 30);
    let vector = bit(word, 26);
    let load = bit(word, 22);
    let base = reg_or_sp(word, RN);
    let (rt, rt2) = (reg(word, RD), reg(word, RA));
    let mode = bits(word, 25, 23); // 0: LDNP と STNP、1: post、2: offset、3: pre
    let signed_words = !vector && opc == 1; // LDPSW
    // 同じレジスタに 2 度読むと、結果が決まらない
    if opc == 3 || mode > 3 || signed_words && (!load || mode == 0) || load && rt == rt2 {
        return None;
    }
    let size = match (vector, opc) {
        (true, _) => 2 + opc,
        (false, 2) => 3,
        (false, _) => 2,
    };
    let offset = signed(word, 21, 15) << size;
    let address = match mode {
        1 => AddressMode::PostIndex { base, offset },
        3 => AddressMode::PreIndex { base, offset },
        _ => AddressMode::Offset { base, offset },
    };
    // 書き戻すレジスタに読むと、結果が決まらない
    if load && !vector && matches!(mode, 1 | 3) && (base == rt || base == rt2) {
        return None;
    }
    Some(Insn::Access(Access {
        op: match (load, signed_words) {
            (false, _) => AccessOp::Store,
            (true, false) => AccessOp::Load,
            (true, true) => AccessOp::LoadSigned64,
        },
        size: size as u8,
        data: if vector {
            DataRegisters::VectorPair(bits(word, 4, 0) as u8, bits(word, 14, 10) as u8)
        } else {
            DataRegisters::GeneralPair(rt, rt2)
        },
        address,
        aligned: false,
    }))
}

fn single(word: u32) -> Option<Insn> {
    let vector = bit(word, 26);
    let base = reg_or_sp(word, RN);
    let rt = reg(word, RD);
    let opc = bits(word, 23, 22);
    let size = match (vector && opc >= 2, bits(word, 31, 30)) {
        (true, 0) => 4,
        (true, _) => return None,
        (false, size) => size,
    };
    let offset = signed(word, 20, 12);
    let mut unprivileged = false; // LDTR と STTR。EL0 では普通の読み書きと同じ
    let address = if bit(word, 24) {
        AddressMode::Offset {
            base,
            offset: i64::from(bits(word, 21, 10)) << size,
        }
    } else if !bit(word, 21) {
        match bits(word, 11, 10) {
            1 => AddressMode::PostIndex { base, offset },
            3 => AddressMode::PreIndex { base, offset },
            form => {
                unprivileged = form == 2;
                AddressMode::Offset { base, offset }
            }
        }
    } else if bits(word, 11, 10) == 2 && bit(word, 14) {
        AddressMode::Indexed {
            base,
            index: reg(word, RM),
            extend: extend(word),
            amount: if bit(word, 12) { size as u8 } else { 0 },
        }
    } else {
        return None;
    };
    let writes_back = matches!(
        address,
        AddressMode::PreIndex { .. } | AddressMode::PostIndex { .. }
    );
    let op = match (vector, opc) {
        (true, _) if unprivileged => return None,
        (true, 0 | 2) | (false, 0) => AccessOp::Store,
        (true, _) | (false, 1) => AccessOp::Load,
        // PRFM、PRFUM
        (false, 2) if size == 3 => {
            return (!writes_back && !unprivileged).then_some(Insn::Nop);
        }
        (false, 2) => AccessOp::LoadSigned64,
        (false, _) if size <= 1 => AccessOp::LoadSigned32,
        (false, _) => return None,
    };
    // 書き戻すレジスタに読むと、結果が決まらない
    if op != AccessOp::Store && !vector && writes_back && base == rt {
        return None;
    }
    Some(Insn::Access(Access {
        op,
        size: size as u8,
        data: if vector {
            DataRegisters::Vector(bits(word, 4, 0) as u8)
        } else {
            DataRegisters::General(rt)
        },
        address,
        aligned: false,
    }))
}

/// スカラーの浮動小数点。FEAT_FP16 などの後の版で足された符号と、ベクトルの演算は None にする
fn float(word: u32) -> Option<Float> {
    let register = |low| bits(word, low + 4, low) as u8;
    let (rd, rn, rm, ra) = (register(RD), register(RN), register(RM), register(RA));
    if bits(word, 31, 30) == 1 && bits(word, 28, 24) == 0b11110 {
        return scalar_conversion(word, rd, rn);
    }
    if bits(word, 30, 28) != 1 {
        return None; // ベクトルの演算
    }
    let sf = bit(word, 31);
    let kind = bits(word, 23, 22);
    let double = kind == 1;
    let known = kind <= 1; // 単精度か倍精度
    if bits(word, 28, 24) == 0b11111 {
        let (o1, o0) = (bit(word, 21), bit(word, 15));
        return (known && !sf).then_some(Float::MultiplyAdd {
            double,
            negate_product: o0 != o1,
            negate_addend: o1,
            rd,
            rn,
            rm,
            ra,
        });
    }
    if !bit(word, 21) {
        return fixed_point(word, known.then_some(double)?);
    }
    if bits(word, 15, 10) == 0 {
        return float_and_general(word);
    }
    if sf {
        return None;
    }
    if bits(word, 14, 10) == 0b10000 {
        return float_one_source(word, rd, rn);
    }
    if !known {
        return None;
    }
    let condition = bits(word, 15, 12) as u8;
    let signal = bit(word, 4);
    Some(match bits(word, 11, 10) {
        1 => Float::CompareIf {
            double,
            signal,
            condition,
            otherwise: bits(word, 3, 0) as u8,
            rn,
            rm,
        },
        2 => Float::Binary {
            double,
            op: match bits(word, 15, 12) {
                0 => BinaryOp::Multiply,
                1 => BinaryOp::Divide,
                2 => BinaryOp::Add,
                3 => BinaryOp::Subtract,
                4 => BinaryOp::Maximum,
                5 => BinaryOp::Minimum,
                6 => BinaryOp::MaximumNumber,
                7 => BinaryOp::MinimumNumber,
                8 => BinaryOp::MultiplyNegate,
                _ => return None,
            },
            rd,
            rn,
            rm,
        },
        3 => Float::Select {
            double,
            condition,
            rd,
            rn,
            rm,
        },
        _ if bits(word, 15, 10) == 0b001000 && bits(word, 2, 0) == 0 => {
            let zero = bit(word, 3);
            // 0.0 と比べる形の Rm は使われない。0 でない符号は任せる
            if zero && rm != 0 {
                return None;
            }
            Float::Compare {
                double,
                signal,
                rn,
                rm: (!zero).then_some(rm),
            }
        }
        _ if bits(word, 12, 10) == 0b100 && rn == 0 => Float::Constant {
            rd,
            value: float_constant(double, bits(word, 20, 13)),
        },
        _ => return None,
    })
}

/// FMOV の即値。符号、指数の 3 ビット、仮数の 4 ビット
fn float_constant(double: bool, imm: u32) -> u64 {
    let sign = u64::from(imm >> 7);
    let positive = imm >> 6 & 1 == 0;
    let low = u64::from(imm & 0x3f);
    if double {
        let exponent = if positive { 0x100 } else { 0xff };
        sign << 63 | exponent << 54 | low << 48
    } else {
        let exponent = if positive { 0x20 } else { 0x1f };
        sign << 31 | exponent << 25 | low << 19
    }
}

fn float_one_source(word: u32, rd: u8, rn: u8) -> Option<Float> {
    let format = |code| match code {
        0 => Some(Format::Single),
        1 => Some(Format::Double),
        3 => Some(Format::Half),
        _ => None,
    };
    let kind = bits(word, 23, 22);
    let opcode = bits(word, 20, 15);
    if let 4..=7 = opcode {
        let (from, to) = (format(kind)?, format(opcode & 3)?);
        return (from != to).then_some(Float::Convert { from, to, rd, rn });
    }
    if kind > 1 {
        return None;
    }
    let double = kind == 1;
    let sign = |op| Float::Sign { double, op, rd, rn };
    let round = |rounding, exact| Float::Round {
        double,
        rounding,
        exact,
        rd,
        rn,
    };
    Some(match opcode {
        0 => sign(SignOp::Copy),
        1 => sign(SignOp::Absolute),
        2 => sign(SignOp::Negate),
        3 => Float::SquareRoot { double, rd, rn },
        8 => round(Rounding::Nearest, false),
        9 => round(Rounding::Up, false),
        10 => round(Rounding::Down, false),
        11 => round(Rounding::Zero, false),
        12 => round(Rounding::NearestAway, false),
        14 => round(Rounding::Current, true),
        15 => round(Rounding::Current, false),
        _ => return None,
    })
}

/// FCVTNS などの 2 ビットの欄
fn rounding(code: u32) -> Rounding {
    match code {
        0 => Rounding::Nearest,
        1 => Rounding::Up,
        2 => Rounding::Down,
        _ => Rounding::Zero,
    }
}

/// 汎用レジスタとの変換と FMOV
fn float_and_general(word: u32) -> Option<Float> {
    let sf = bit(word, 31);
    let kind = bits(word, 23, 22);
    let mode = bits(word, 20, 19);
    let opcode = bits(word, 18, 16);
    let (vd, vn) = (bits(word, 4, 0) as u8, bits(word, 9, 5) as u8);
    let (rd, rn) = (reg(word, RD), reg(word, RN));
    if opcode >= 6 {
        let place = match (sf, kind, mode) {
            (false, 0, 0) => Place::Low32,
            (true, 1, 0) => Place::Low64,
            (true, 2, 1) => Place::High64,
            (false, 1, 3) if opcode == 6 => return Some(Float::ToJavaScript { rd, rn: vn }),
            _ => return None,
        };
        return Some(if opcode == 6 {
            Float::ToGeneral { place, rd, rn: vn }
        } else {
            Float::FromGeneral { place, rd: vd, rn }
        });
    }
    if kind > 1 || opcode >= 2 && mode != 0 {
        return None;
    }
    let double = kind == 1;
    let unsigned = opcode & 1 == 1;
    Some(match opcode >> 1 {
        1 => Float::FromInteger {
            double,
            unsigned,
            sf,
            fraction: 0,
            rd: vd,
            rn: IntegerRegister::General(rn),
        },
        way => Float::ToInteger {
            double,
            rounding: if way == 0 {
                rounding(mode)
            } else {
                Rounding::NearestAway
            },
            unsigned,
            sf,
            fraction: 0,
            rd: IntegerRegister::General(rd),
            rn: vn,
        },
    })
}

/// SCVTF、UCVTF、FCVTZS、FCVTZU の、小数部のビット数がある形
fn fixed_point(word: u32, double: bool) -> Option<Float> {
    let sf = bit(word, 31);
    let scale = bits(word, 15, 10);
    if !sf && scale < 32 {
        return None;
    }
    let fraction = 64 - scale as u8;
    let unsigned = bit(word, 16);
    match bits(word, 20, 17) {
        0b0001 => Some(Float::FromInteger {
            double,
            unsigned,
            sf,
            fraction,
            rd: bits(word, 4, 0) as u8,
            rn: IntegerRegister::General(reg(word, RN)),
        }),
        0b1100 => Some(Float::ToInteger {
            double,
            rounding: Rounding::Zero,
            unsigned,
            sf,
            fraction,
            rd: IntegerRegister::General(reg(word, RD)),
            rn: bits(word, 9, 5) as u8,
        }),
        _ => None,
    }
}

/// 整数も V レジスタに置く、スカラーの変換 (SCVTF Dd, Dn など)
fn scalar_conversion(word: u32, rd: u8, rn: u8) -> Option<Float> {
    if bits(word, 21, 17) != 0b10000 || bits(word, 11, 10) != 2 {
        return None;
    }
    let unsigned = bit(word, 29);
    let double = bit(word, 22);
    let high = bit(word, 23);
    let mode = match (bits(word, 16, 12), high) {
        (0b11101, false) => {
            return Some(Float::FromInteger {
                double,
                unsigned,
                sf: double,
                fraction: 0,
                rd,
                rn: IntegerRegister::Vector(rn),
            });
        }
        (0b11010, false) => Rounding::Nearest,
        (0b11010, true) => Rounding::Up,
        (0b11011, false) => Rounding::Down,
        (0b11011, true) => Rounding::Zero,
        (0b11100, false) => Rounding::NearestAway,
        _ => return None,
    };
    Some(Float::ToInteger {
        double,
        rounding: mode,
        unsigned,
        sf: double,
        fraction: 0,
        rd: IntegerRegister::Vector(rd),
        rn,
    })
}

#[cfg(test)]
mod tests;
