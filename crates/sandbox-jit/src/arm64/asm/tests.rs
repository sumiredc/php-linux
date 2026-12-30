//! 解読 ([`crate::decode`]) は、アセンブラの出力と kwemu に照らしてある。それと逆の変換になることを確かめる。

use super::super::translate::tests::{Rng, features, random_word};
use super::*;
use crate::decode::decode;
use crate::insn::{ElementSource, Float, Vector};

const X1: Reg = Reg::X(1);
const X2: Reg = Reg::X(2);

fn decoded(word: u32) -> Option<Insn> {
    decode(word, features())
}

#[test]
fn every_instruction_reads_back() {
    let mut rng = Rng(0x62);
    let mut same = 0;
    let mut total = 0;
    for _ in 0..400_000 {
        let word = random_word(&mut rng);
        let Some(insn) = decoded(word) else {
            continue;
        };
        let encodable = match insn {
            Insn::Data(_)
            | Insn::BranchIf { .. }
            | Insn::CompareBranch { .. }
            | Insn::TestBranch { .. } => true,
            Insn::Address { page, .. } => !page,
            Insn::Branch { link, .. } | Insn::BranchRegister { link, .. } => !link,
            Insn::Access(access) => writes_as_is(access),
            Insn::Structure(structure) => structure.advance.is_none(),
            insn => is_native(&insn),
        };
        if encodable {
            let again = encode(&insn);
            assert_eq!(decoded(again), Some(insn), "{word:#010x} {again:#010x}");
            total += 1;
            same += u32::from(again == word);
        }
    }
    // 違うのは、同じ意味の符号が 2 つある物 (RET と BR、論理演算の即値、0 の MOVZ など)
    assert!(total > 150_000 && same * 100 > total * 90, "{same} {total}");
}

/// 変換器が使う形の読み書きか
fn writes_as_is(access: Access) -> bool {
    let whole = Extend {
        signed: false,
        size: 3,
    };
    let address = match access.address {
        AddressMode::Offset { .. } => true,
        AddressMode::Indexed { extend, .. } => extend == whole,
        _ => false,
    };
    address && !access.aligned
}

/// 汎用レジスタで値を作る、V レジスタの計算か
pub(in crate::arm64) fn is_made_of_constants(insn: &Insn) -> bool {
    matches!(
        insn,
        Insn::Float(Float::Constant { .. })
            | Insn::Vector(Vector::Constant { .. } | Vector::ChangeBits { .. })
    )
}

/// ホストの同じ命令にする、V レジスタの計算か
pub(in crate::arm64) fn is_native(insn: &Insn) -> bool {
    let computes = matches!(
        insn,
        Insn::Float(_) | Insn::Vector(_) | Insn::FloatVector(_) | Insn::Crypto(_)
    );
    computes && !is_made_of_constants(insn)
}

/// V レジスタを使う符号は、解読して符号化すると、同じ語に戻る。つまり、解読は、どのビットも読み飛ばしていない。
/// 例外は、CPU も無視すると決まっている、INS (要素) の imm4 の下位と、DUP (汎用レジスタ) の imm5 の上位だけ。
/// `ALL_WORDS` を付けると、全ての語で確かめる
#[test]
fn vector_words_are_canonical() {
    let mut count = [0_u32; 5];
    let mut check = |word: u32| {
        let insn = decoded(word);
        let kind = match &insn {
            Some(Insn::Float(_)) => 0,
            Some(Insn::Vector(_)) => 1,
            Some(Insn::FloatVector(_)) => 2,
            Some(Insn::Crypto(_)) => 3,
            Some(Insn::Structure(structure)) if structure.advance.is_none() => 4,
            _ => return,
        };
        let insn = insn.unwrap();
        if kind == 4 || is_native(&insn) {
            let ignored = match insn {
                Insn::Vector(Vector::Insert {
                    to,
                    from: ElementSource::Element(_),
                }) => ((1 << to.size) - 1) << 11,
                Insn::Vector(Vector::Duplicate {
                    size,
                    from: ElementSource::General(_),
                    ..
                }) => (0x1e << size & 0x1f) << 16,
                _ => 0,
            };
            assert_eq!(encode(&insn), word & !ignored, "{word:#010x} {insn:?}");
            count[kind] += 1;
        }
    };
    if std::env::var_os("ALL_WORDS").is_some() {
        (0..=u32::MAX).for_each(&mut check);
    } else {
        let mut rng = Rng(0x64);
        (0..600_000).for_each(|_| check(random_word(&mut rng)));
    }
    assert!(count.iter().all(|count| *count > 500), "{count:?}");
}

/// 0 と全て 1 の他は、周期と 1 の数と回す量の全ての組。
#[test]
fn every_logical_immediate_is_encoded() {
    let mut count = 0;
    for log in 1..=6 {
        let size = 1 << log;
        let mask = u64::MAX >> (64 - size);
        for ones in 1..size {
            for rotate in 0..size {
                let run = (1_u64 << ones) - 1;
                let element = (run << rotate | run.checked_shr(size - rotate).unwrap_or(0)) & mask;
                let value = element * (u64::MAX / mask);
                for sf in [true, false] {
                    let insn = Insn::Data(Data::Logic {
                        sf,
                        op: LogicOp::And,
                        invert: false,
                        set_flags: false,
                        rd: X1,
                        rn: X2,
                        operand: Operand::Immediate(if sf { value } else { value & 0xffff_ffff }),
                    });
                    if sf || size < 64 {
                        assert_eq!(decoded(encode(&insn)), Some(insn), "{value:#x}");
                        count += 1;
                    }
                }
            }
        }
    }
    assert_eq!(count, 5334 + 1302);
    for value in [0, u64::MAX, 5, 0x1_0001_0000, 0xf0f0_f0f0_f0f0_f0f1] {
        assert_eq!(bit_mask(value), None, "{value:#x}");
    }
}

/// どの値も、4 命令までの MOV で作れる。
#[test]
fn constants_are_built() {
    let run = |value: u64| {
        let mut asm = Assembler::default();
        asm.set(X1, value);
        let code = asm.finish();
        let mut result = None;
        for word in code.as_chunks::<4>().0 {
            result = Some(match decoded(u32::from_le_bytes(*word)) {
                Some(Insn::Data(Data::Move { rd: X1, value })) => value,
                Some(Insn::Data(Data::MoveKeep {
                    sf: true,
                    rd: X1,
                    value,
                    shift,
                })) => result.unwrap() & !(0xffff << shift) | u64::from(value) << shift,
                other => panic!("{other:?}"),
            });
        }
        (result, code.len() / 4)
    };
    for (value, count) in [
        (0, 1),
        (0xffff, 1),
        (0x1234_0000_0000_0000, 1),
        (u64::MAX, 1),
        (!0x1234_0000, 1),
        (0xffff_edcb, 1),
        (0x1234_5678, 2),
        (0x7fff_1234_5678, 3),
        (0x1234_0000_0000_5678, 2),
        (0x1234_5678_9abc_def0, 4),
    ] {
        assert_eq!(run(value), (Some(value), count), "{value:#x}");
    }
    let mut rng = Rng(1);
    for _ in 0..10_000 {
        let value = rng.next() >> rng.below(64) << rng.below(64);
        assert_eq!(run(value).0, Some(value));
    }
}

#[test]
fn accesses_read_back() {
    let general = DataRegisters::General(X1);
    let pair = DataRegisters::GeneralPair(X1, X2);
    let offset = |offset| AddressMode::Offset {
        base: Reg::Sp,
        offset,
    };
    let indexed = AddressMode::Indexed {
        base: Reg::X(25),
        index: X2,
        extend: Extend {
            signed: false,
            size: 3,
        },
        amount: 3,
    };
    for op in [AccessOp::Load, AccessOp::Store] {
        for (size, data, address) in [
            (3, general, offset(-256)),
            (3, general, offset(255)),
            (2, general, offset(0)),
            (3, pair, offset(-512)),
            (3, pair, offset(504)),
            (3, general, indexed),
            (0, DataRegisters::Vector(3), offset(4095)),
            (4, DataRegisters::Vector(3), offset(496)),
            (4, DataRegisters::Vector(3), offset(-256)),
            (3, DataRegisters::Vector(3), indexed),
            (4, DataRegisters::VectorPair(3, 4), offset(-1024)),
            (2, DataRegisters::VectorPair(3, 4), offset(252)),
        ] {
            let insn = Insn::Access(Access {
                op,
                size,
                data,
                address,
                aligned: false,
            });
            assert_eq!(decoded(encode(&insn)), Some(insn));
        }
    }
    let access = |op, size, data, address| {
        Insn::Access(Access {
            op,
            size,
            data,
            address,
            aligned: false,
        })
    };
    // 書けない形は、別の番地や大きさにせずに panic する
    for insn in [
        access(AccessOp::Load, 3, general, offset(-257)),
        access(AccessOp::Load, 3, general, offset(257)),
        access(AccessOp::Load, 3, general, offset(8 << 12)),
        access(AccessOp::Load, 3, pair, offset(4)),
        access(AccessOp::Load, 3, pair, offset(512)),
        access(AccessOp::Load, 1, pair, offset(0)),
        access(AccessOp::Load, 2, general, indexed),
        access(AccessOp::LoadSigned32, 2, general, offset(0)),
        access(AccessOp::LoadSigned64, 3, general, offset(0)),
        access(AccessOp::Load, 5, DataRegisters::Vector(1), offset(0)),
        access(AccessOp::Load, 4, DataRegisters::Vector(1), offset(264)),
        access(
            AccessOp::Load,
            1,
            DataRegisters::VectorPair(1, 2),
            offset(0),
        ),
        access(
            AccessOp::Load,
            3,
            general,
            AddressMode::PreIndex {
                base: X2,
                offset: 8,
            },
        ),
    ] {
        assert!(
            std::panic::catch_unwind(|| encode(&insn)).is_err(),
            "{insn:?}"
        );
    }
    for register in [SystemRegister::Flags] {
        let value = SystemValue::Register(register);
        for insn in [
            Insn::ReadSystem { rt: X1, value },
            Insn::WriteSystem { rt: X1, register },
        ] {
            assert_eq!(decoded(encode(&insn)), Some(insn));
        }
    }
}

#[test]
fn branches_are_aimed() {
    let far = |width: u32| 1_i64 << (width - 1);
    let branch = |offset| Insn::Branch {
        link: false,
        offset,
    };
    let if_equal = |offset| Insn::BranchIf {
        condition: 0,
        offset,
    };
    let if_zero = |offset| Insn::CompareBranch {
        sf: false,
        nonzero: false,
        rt: X1,
        offset,
    };
    let if_negative = |offset| Insn::TestBranch {
        nonzero: true,
        rt: X1,
        bit: 63,
        offset,
    };
    let address = |offset| Insn::Address {
        rd: X1,
        page: false,
        offset,
    };
    /// 距離から作る命令、届く距離、単位
    type Form<'a> = (&'a dyn Fn(i64) -> Insn, i64, i64);
    let forms: [Form; 5] = [
        (&branch, 4 * far(26), 4),
        (&if_equal, 4 * far(19), 4),
        (&if_zero, 4 * far(19), 4),
        (&if_negative, 4 * far(14), 4),
        (&address, far(21), 1),
    ];
    for (form, limit, unit) in forms {
        for offset in [-limit, -unit, 0, unit, limit - unit] {
            assert_eq!(aimed(encode(&form(8)), offset), encode(&form(offset)));
            assert_eq!(decoded(encode(&form(offset))), Some(form(offset)));
        }
        let word = encode(&form(0));
        for offset in [-limit - unit, limit] {
            assert!(std::panic::catch_unwind(|| aimed(word, offset)).is_err());
        }
    }
}

/// 共通コードの、無条件の分岐と RET の直後は DSB SY と ISB。
#[test]
fn speculation_stops_after_jumps() {
    let code = super::super::stubs::common().code;
    let words: Vec<_> = code
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_le_bytes)
        .collect();
    // B、BR、RET
    let kinds = [
        (0xfc00_0000, 0x1400_0000),
        (0xffff_fc1f, 0xd61f_0000),
        (0xffff_fc1f, 0xd65f_0000),
    ];
    let found = kinds.map(|(mask, bits)| {
        let jumps = words
            .iter()
            .enumerate()
            .filter(|(_, word)| **word & mask == bits);
        jumps
            .map(|(at, _)| {
                let next = words.get(at + 1..at + 3);
                assert_eq!(next, Some(&[0xd503_3f9f, 0xd503_3fdf][..]), "{at}");
            })
            .count()
    });
    assert!(found.iter().all(|count| *count > 0), "{found:?}");
}
