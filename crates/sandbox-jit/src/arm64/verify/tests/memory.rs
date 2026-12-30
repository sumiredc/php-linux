//! TLB の照合、ゲストのメモリ、ベクトルレジスタの、崩した形。どれも、正しい形を 1 か所だけ変える。

use super::*;
use crate::insn::LogicOp;

const X2: Reg = Reg::X(2);
/// 番地のレジスタ。作業用のレジスタの使い方は、変換器と同じ
const ADDRESS: Reg = X1;
const PAGE: Reg = SCRATCH[1];
const OFFSET: Reg = SCRATCH[2];
const TAG: Reg = SCRATCH[3];

const READ: i32 = state::TLB;
const WRITE: i32 = state::TLB + 16;
/// 2 つ目の候補までの距離
const SECOND: i32 = 32;

// [`check`] の中の番号
const LAST: usize = 0;
const SET: usize = 1;
const PLACE: usize = 2;
const ENTRY: usize = 3;
const COMPARE: usize = 4;
const BRANCH_AWAY: usize = 5;
const IN_PAGE: usize = 6;
const USE: usize = 7;

fn pair(op: AccessOp, size: u8, (first, second): (Reg, Reg), base: Reg, offset: i32) -> Insn {
    Insn::Access(Access {
        op,
        size,
        data: DataRegisters::GeneralPair(first, second),
        address: AddressMode::Offset {
            base,
            offset: offset.into(),
        },
        aligned: false,
    })
}

fn indexed(op: AccessOp, size: u8, rt: Reg, (base, index): (Reg, Reg), amount: u8) -> Insn {
    Insn::Access(Access {
        op,
        size,
        data: DataRegisters::General(rt),
        address: AddressMode::Indexed {
            base,
            index,
            extend: Extend {
                signed: false,
                size: 3,
            },
            amount,
        },
        aligned: false,
    })
}

fn bits(rd: Reg, rn: Reg, low: u8, width: u8) -> Insn {
    Insn::Data(Data::Bitfield {
        sf: true,
        op: BitfieldOp::Unsigned,
        rd,
        rn,
        rotate: low,
        last: low + width - 1,
    })
}

fn add(rd: Reg, rn: Reg, rm: Reg, amount: u32) -> Insn {
    Insn::Data(Data::AddSub {
        sf: true,
        sub: false,
        set_flags: false,
        rd,
        rn,
        operand: shifted(rm, Shift::Left, amount),
    })
}

fn xor(rn: Reg, rm: Reg, shift: Shift, amount: u32) -> Insn {
    Insn::Data(Data::Logic {
        sf: true,
        op: LogicOp::Xor,
        invert: false,
        set_flags: false,
        rd: TAG,
        rn,
        operand: shifted(rm, shift, amount),
    })
}

fn away(sf: bool, nonzero: bool, rt: Reg, insns: i64) -> Insn {
    Insn::CompareBranch {
        sf,
        nonzero,
        rt,
        offset: 4 * insns,
    }
}

/// 1 つ目の候補だけの照合と、その後のアクセス。外れたら、アクセスを飛び越す
fn check(entry: i32, bytes: u64, used: &[Insn]) -> Vec<Insn> {
    let mut insns = vec![
        add_sub(false, OFFSET, ADDRESS, bytes - 1),
        bits(PAGE, ADDRESS, 12, 10),
        add(PAGE, STATE, PAGE, 6),
        pair(AccessOp::Load, 3, (TAG, PAGE), PAGE, entry),
        xor(TAG, OFFSET, Shift::LogicalRight, 12),
        away(true, true, TAG, 2 + used.len() as i64),
        bits(OFFSET, ADDRESS, 0, 12),
    ];
    insns.extend(used);
    insns
}

fn point() -> Insn {
    add(PAGE, PAGE, OFFSET, 0)
}

fn body(insns: &[Insn]) -> Result<(), Reason> {
    let base = Edit::of(&[NOP, NOP, SVC], false);
    base.with(insns).check().map_err(|refusal| refusal.reason)
}

const LOAD: AccessOp = AccessOp::Load;
const STORE: AccessOp = AccessOp::Store;

#[test]
fn checked_accesses_are_accepted() {
    let used = |op, size| indexed(op, size, X3, (PAGE, OFFSET), 0);
    for entry in [READ, WRITE, READ + SECOND, WRITE + SECOND] {
        for size in 0..4 {
            assert_eq!(body(&check(entry, 1 << size, &[used(LOAD, size)])), Ok(()));
        }
        // 64 バイトの照合の、始めから終わりまで
        let first = access(LOAD, 3, X3, PAGE, 0);
        let last = access(LOAD, 0, X3, PAGE, 63);
        assert_eq!(body(&check(entry, 64, &[point(), first, last])), Ok(()));
    }
    let last = pair(STORE, 3, (Reg::Zr, X3), PAGE, 48);
    assert_eq!(body(&check(WRITE, 64, &[point(), last])), Ok(()));
    // 1 バイトなら、番地そのものが最後のバイト
    let mut byte = check(READ, 1, &[used(LOAD, 0)]);
    byte[COMPARE] = xor(TAG, ADDRESS, Shift::LogicalRight, 12);
    assert_eq!(body(&byte), Ok(()));
}

/// 手本の `TestVerifyRefuses` と、x86_64 の `unchecked_accesses_are_refused`、`each_check_is_needed`
#[test]
fn broken_checks_are_refused() {
    use Reason::{Access, GuestAccess, HostValue, ReservedRegister, TlbCheck};
    type Change = fn(&mut Vec<Insn>);
    let cases: &[(&str, Reason, Change)] = &[
        ("最後のバイトが別の番地", TlbCheck, |c| {
            c[LAST] = add_sub(false, OFFSET, X2, 7);
        }),
        ("最後のバイトを引き算で作る", TlbCheck, |c| {
            c[LAST] = add_sub(true, OFFSET, ADDRESS, 7);
        }),
        ("65 バイトの照合", TlbCheck, |c| {
            c[LAST] = add_sub(false, OFFSET, ADDRESS, 64);
        }),
        ("4 バイトの照合で 8 バイト", GuestAccess, |c| {
            c[LAST] = add_sub(false, OFFSET, ADDRESS, 3);
        }),
        ("最初のバイトだけの照合", GuestAccess, |c| {
            c[COMPARE] = xor(TAG, ADDRESS, Shift::LogicalRight, 12);
        }),
        ("組が別の番地", TlbCheck, |c| {
            c[SET] = bits(PAGE, X2, 12, 10)
        }),
        ("組を最後のバイトから選ぶ", GuestAccess, |c| {
            c[SET] = bits(PAGE, OFFSET, 12, 10);
        }),
        ("組を番地の下位から選ぶ", TlbCheck, |c| {
            c[SET] = bits(PAGE, ADDRESS, 0, 10);
        }),
        ("広い組の番号", TlbCheck, |c| {
            c[SET] = bits(PAGE, ADDRESS, 12, 11)
        }),
        ("32 ビットの組の番号", TlbCheck, |c| {
            c[SET] = Insn::Data(Data::Bitfield {
                sf: false,
                op: BitfieldOp::Unsigned,
                rd: PAGE,
                rn: ADDRESS,
                rotate: 12,
                last: 21,
            });
        }),
        ("符号付きの組の番号", TlbCheck, |c| {
            c[SET] = Insn::Data(Data::Bitfield {
                sf: true,
                op: BitfieldOp::Signed,
                rd: PAGE,
                rn: ADDRESS,
                rotate: 12,
                last: 21,
            });
        }),
        ("ゲストの値を組の番号にする", TlbCheck, |c| {
            c[PLACE] = add(PAGE, STATE, X2, 6);
        }),
        ("組の大きさが違う", TlbCheck, |c| {
            c[PLACE] = add(PAGE, STATE, PAGE, 5)
        }),
        ("組の番地をゲストへ", HostValue, |c| {
            c[PLACE] = add(X0, STATE, PAGE, 6);
        }),
        ("組の番地を引き算で作る", ReservedRegister, |c| {
            c[PLACE] = Insn::Data(Data::AddSub {
                sf: true,
                sub: true,
                set_flags: false,
                rd: PAGE,
                rn: STATE,
                operand: shifted(PAGE, Shift::Left, 6),
            });
        }),
        ("タグとページの間から読む", TlbCheck, |c| {
            c[ENTRY] = pair(LOAD, 3, (TAG, PAGE), PAGE, READ + 8);
        }),
        ("表の手前", TlbCheck, |c| {
            c[ENTRY] = pair(LOAD, 3, (TAG, PAGE), PAGE, READ - 16);
        }),
        ("組の後ろ", TlbCheck, |c| {
            c[ENTRY] = pair(LOAD, 3, (TAG, PAGE), PAGE, READ + 2 * SECOND);
        }),
        ("32 ビットの項目", TlbCheck, |c| {
            c[ENTRY] = pair(LOAD, 2, (TAG, PAGE), PAGE, 252);
        }),
        ("タグだけを読む", TlbCheck, |c| {
            c[ENTRY] = access(LOAD, 3, TAG, PAGE, 0);
        }),
        ("表に書く", TlbCheck, |c| {
            c[ENTRY] = pair(STORE, 3, (X0, X0), PAGE, READ);
        }),
        ("ページとタグを逆に読む", HostValue, |c| {
            c[ENTRY] = pair(LOAD, 3, (PAGE, TAG), PAGE, READ);
        }),
        ("ページをゲストへ読む", HostValue, |c| {
            c[ENTRY] = pair(LOAD, 3, (TAG, X0), PAGE, READ);
        }),
        ("タグをゲストへ読む", HostValue, |c| {
            c[ENTRY] = pair(LOAD, 3, (X0, PAGE), PAGE, READ);
        }),
        ("状態を直接 LDP で読む", Access, |c| {
            c[ENTRY] = pair(LOAD, 3, (TAG, PAGE), STATE, READ);
        }),
        ("ページ番号でない物と比べる", HostValue, |c| {
            c[COMPARE] = xor(TAG, OFFSET, Shift::LogicalRight, 11);
        }),
        ("反転して比べる", HostValue, |c| {
            let Insn::Data(Data::Logic { invert, .. }) = &mut c[COMPARE] else {
                panic!("比較ではない")
            };
            *invert = true;
        }),
        ("下位の 32 ビットを比べる", HostValue, |c| {
            let Insn::Data(Data::Logic { sf, .. }) = &mut c[COMPARE] else {
                panic!("比較ではない")
            };
            *sf = false;
        }),
        ("最後のバイトの 32 ビット", TlbCheck, |c| {
            let Insn::Data(Data::AddSub { sf, .. }) = &mut c[LAST] else {
                panic!("足し算ではない")
            };
            *sf = false;
        }),
        ("左にずらして比べる", HostValue, |c| {
            c[COMPARE] = xor(TAG, OFFSET, Shift::Left, 12);
        }),
        ("比べずに 0 にする", GuestAccess, |c| {
            c[COMPARE] = constant(TAG, 0)
        }),
        ("ページと比べる", HostValue, |c| {
            c[COMPARE] = xor(PAGE, OFFSET, Shift::LogicalRight, 12);
        }),
        ("照合の分岐がない", GuestAccess, |c| {
            c[BRANCH_AWAY] = copy(X0, X0)
        }),
        ("外れた側で触る", GuestAccess, |c| {
            c[BRANCH_AWAY] = away(true, false, TAG, 3);
        }),
        ("下位だけを見る", TlbCheck, |c| {
            c[BRANCH_AWAY] = away(false, true, TAG, 3);
        }),
        ("別の値で分岐する", GuestAccess, |c| {
            c[BRANCH_AWAY] = away(true, true, X3, 3);
        }),
        ("1 ビットだけを見る", HostValue, |c| {
            c[BRANCH_AWAY] = Insn::TestBranch {
                nonzero: true,
                rt: TAG,
                bit: 0,
                offset: 12,
            };
        }),
        ("フラグで分岐する", GuestAccess, |c| {
            c[BRANCH_AWAY] = Insn::BranchIf {
                condition: 0,
                offset: 12,
            };
        }),
        ("外れてもアクセスへ進む", GuestAccess, |c| {
            c[BRANCH_AWAY] = away(true, true, TAG, 1);
        }),
        ("別の番地の位置", GuestAccess, |c| {
            c[IN_PAGE] = bits(OFFSET, X2, 0, 12);
        }),
        ("広い位置", GuestAccess, |c| {
            c[IN_PAGE] = bits(OFFSET, ADDRESS, 0, 13);
        }),
        ("ずれた位置", GuestAccess, |c| {
            c[IN_PAGE] = bits(OFFSET, ADDRESS, 1, 12);
        }),
        ("符号付きの位置", GuestAccess, |c| {
            c[IN_PAGE] = Insn::Data(Data::Bitfield {
                sf: true,
                op: BitfieldOp::Signed,
                rd: OFFSET,
                rn: ADDRESS,
                rotate: 0,
                last: 11,
            });
        }),
        ("最後のバイトを位置にする", GuestAccess, |c| {
            c[IN_PAGE] = copy(X0, X0);
        }),
        ("番地の全体を足す", GuestAccess, |c| {
            c[USE] = indexed(LOAD, 3, X3, (PAGE, ADDRESS), 0);
        }),
        ("位置を 8 倍する", GuestAccess, |c| {
            c[USE] = indexed(LOAD, 3, X3, (PAGE, OFFSET), 3);
        }),
        ("位置のない番地", GuestAccess, |c| {
            c[USE] = access(LOAD, 3, X3, PAGE, 0);
        }),
        ("ページと位置が逆", GuestAccess, |c| {
            c[USE] = indexed(LOAD, 3, X3, (OFFSET, PAGE), 0);
        }),
        ("読み出しの照合で書く", GuestAccess, |c| {
            c[USE] = indexed(STORE, 3, X3, (PAGE, OFFSET), 0);
        }),
        ("ページをゲストへ写す", HostValue, |c| {
            c[USE] = copy(X0, PAGE)
        }),
        ("ページを状態へ", HostValue, |c| {
            c[USE] = store(PAGE, state::THREAD_POINTER);
        }),
        ("ページから計算する", HostValue, |c| {
            c[USE] = add_sub(false, PAGE, PAGE, 8);
        }),
        // 途中で番地を変える
        ("組を選ぶ前に番地を変える", TlbCheck, |c| {
            c.insert(SET, add_sub(false, ADDRESS, ADDRESS, 8));
        }),
        ("照合の後に番地を変える", GuestAccess, |c| {
            c.insert(IN_PAGE, add_sub(false, ADDRESS, ADDRESS, 8));
            c[BRANCH_AWAY] = away(true, true, TAG, 4);
        }),
        // 合った候補とは別の候補のページ
        (
            "照合の後に、2 つ目の候補を読む",
            GuestAccess,
            |c| {
                c.splice(
                    USE..USE,
                    [
                        bits(PAGE, ADDRESS, 12, 10),
                        add(PAGE, STATE, PAGE, 6),
                        pair(LOAD, 3, (TAG, PAGE), PAGE, READ + SECOND),
                    ],
                );
                c[BRANCH_AWAY] = away(true, true, TAG, 6);
            },
        ),
        (
            "1 つ目のタグと 2 つ目のページ",
            GuestAccess,
            |c| {
                let other = SCRATCH[0];
                c[PLACE] = add(other, STATE, PAGE, 6);
                c[ENTRY] = pair(LOAD, 3, (TAG, PAGE), other, READ);
                c.insert(
                    ENTRY + 1,
                    pair(LOAD, 3, (other, PAGE), other, READ + SECOND),
                );
            },
        ),
        (
            "読み出しのタグと書き込みのページ",
            GuestAccess,
            |c| {
                let other = SCRATCH[0];
                c[PLACE] = add(other, STATE, PAGE, 6);
                c[ENTRY] = pair(LOAD, 3, (TAG, PAGE), other, READ);
                c.insert(ENTRY + 1, pair(LOAD, 3, (other, PAGE), other, WRITE));
            },
        ),
        ("片方の道だけの照合", GuestAccess, |c| {
            let used = c[USE];
            c[USE] = copy(X0, X0);
            c.push(used);
        }),
        ("片方の道だけ番地を変える", GuestAccess, |c| {
            let moved = add_sub(false, ADDRESS, ADDRESS, 8);
            c.splice(IN_PAGE..IN_PAGE, [away(true, true, X3, 2), moved]);
            c[BRANCH_AWAY] = away(true, true, TAG, 5);
        }),
        ("片方の道だけ位置を変える", GuestAccess, |c| {
            c.splice(USE..USE, [away(true, true, X3, 2), copy(OFFSET, X2)]);
            c[BRANCH_AWAY] = away(true, true, TAG, 5);
        }),
    ];
    let good = check(READ, 8, &[indexed(LOAD, 3, X3, (PAGE, OFFSET), 0)]);
    assert_eq!(body(&good), Ok(()));
    let mut wrong = Vec::new();
    for (name, reason, change) in cases {
        let mut changed = good.clone();
        change(&mut changed);
        let result = body(&changed);
        if result != Err(*reason) {
            wrong.push((name, result, reason));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// 2 つの番地の照合を混ぜて、照合した番地で別の番地のページに触る。
#[test]
fn a_page_of_another_address_is_not_used() {
    let set = |address| [bits(PAGE, address, 12, 10), add(PAGE, STATE, PAGE, 6)];
    let entry = |tag| pair(LOAD, 3, (tag, PAGE), PAGE, READ);
    let used = |other| {
        let checked = [
            entry(SCRATCH[0]),
            xor(TAG, ADDRESS, Shift::LogicalRight, 12),
            away(true, true, TAG, 3),
            bits(OFFSET, ADDRESS, 0, 12),
            indexed(LOAD, 0, X3, (PAGE, OFFSET), 0),
        ];
        let first = [&set(ADDRESS)[..], &[entry(TAG)]].concat();
        body(&[&first[..], &set(other), &checked].concat())
    };
    // 同じ番地の同じ場所なら、読み直しても同じページ
    assert_eq!(used(ADDRESS), Ok(()));
    assert_eq!(used(X2), Err(Reason::GuestAccess));
}

/// ページと位置を足した番地は、決まった距離だけに使える。
#[test]
fn pointers_stay_within_the_checked_bytes() {
    use Reason::{Access, GuestAccess, HostValue};
    for (entry, op) in [(READ, LOAD), (WRITE, STORE), (WRITE, LOAD)] {
        for bytes in [1, 2, 8, 16, 64] {
            for size in 0..4_u8 {
                for at in [-256, -8, -1, 0, 1, 8, 15, 16, 56, 60, 63, 64, 255, 4088] {
                    if at > 255 && at % (1 << size) != 0 {
                        continue;
                    }
                    let end = i64::from(at) + (1 << size);
                    let within = at >= 0 && end <= bytes as i64;
                    let used = access(op, size, X3, PAGE, at);
                    let result = body(&check(entry, bytes, &[point(), used]));
                    let expected = if within { Ok(()) } else { Err(GuestAccess) };
                    assert_eq!(result, expected, "{bytes} {size} {at}");
                    // 組の 2 つ目
                    if size >= 2 && at % (1 << size) == 0 && at < 256 {
                        let used = pair(op, size, (X3, X0), PAGE, at);
                        let within = within && end + (1 << size) <= bytes as i64;
                        let result = body(&check(entry, bytes, &[point(), used]));
                        let expected = if within { Ok(()) } else { Err(GuestAccess) };
                        assert_eq!(result, expected, "{bytes} {size} {at}");
                    }
                }
            }
        }
    }
    let raw = |word| decode(word, crate::features::Features::from_bits(1 << 5)).unwrap();
    let cases: &[(&str, Reason, Vec<Insn>)] = &[
        (
            "読み出しの照合で書く",
            GuestAccess,
            vec![point(), access(STORE, 0, X3, PAGE, 0)],
        ),
        ("位置を 2 度足す", HostValue, vec![point(), point()]),
        (
            "位置を 2 倍して足す",
            GuestAccess,
            vec![add(PAGE, PAGE, OFFSET, 1)],
        ),
        (
            "ゲストの値を足す",
            GuestAccess,
            vec![add(PAGE, PAGE, X2, 0)],
        ),
        ("番地をゲストへ", HostValue, vec![add(X0, PAGE, OFFSET, 0)]),
        (
            "番地を進める",
            HostValue,
            vec![point(), add_sub(false, PAGE, PAGE, 1)],
        ),
        (
            "番地に位置を足して使う",
            GuestAccess,
            vec![point(), indexed(LOAD, 0, X3, (PAGE, OFFSET), 0)],
        ),
        (
            "番地をゲストのメモリに書く",
            HostValue,
            vec![point(), access(STORE, 3, PAGE, PAGE, 0)],
        ),
    ];
    for (name, reason, used) in cases {
        let entry = if name.contains("ゲストのメモリ") {
            WRITE
        } else {
            READ
        };
        assert_eq!(body(&check(entry, 8, used)), Err(*reason), "{name}");
    }
    // 書き戻す形、符号の拡張、順序付き、排他、LSE は、どれも作らない。
    // ベクトルも、照合した大きさまで、V0〜V7 で、書いた物だけを保存する
    for (word, expected) in [
        (0xf840_8623, Err(Access)),                 // ldr x3, [x17], #8
        (0xf840_8e23, Err(Access)),                 // ldr x3, [x17, #8]!
        (0xa8c1_0223, Err(Access)),                 // ldp x3, x0, [x17], #16
        (0xf878_ca23, Err(Access)),                 // ldr x3, [x17, w24, sxtw]
        (0xf878_4a23, Err(Access)),                 // ldr x3, [x17, w24, uxtw]
        (0xc8df_fe23, Err(Access)),                 // ldar x3, [x17]
        (0xc89f_fe23, Err(Access)),                 // stlr x3, [x17]
        (0x3dc0_0223, Ok(())),                      // ldr q3, [x17]
        (0x6d40_0223, Ok(())),                      // ldp d3, d0, [x17]
        (0x3cf8_6a23, Err(GuestAccess)),            // ldr q3, [x17, x24]
        (0x3dc0_0628, Err(GuestAccess)),            // ldr q8, [x17, #16]
        (0x3dc0_0228, Err(Reason::VectorRegister)), // ldr q8, [x17]
        (0x3d80_0223, Err(Reason::VectorRegister)), // str q3, [x17]
        (0xad40_0223, Err(GuestAccess)),            // ldp q3, q0, [x17]
        (0x5800_0003, Err(Access)),                 // ldr x3, .
        (0xc85f_7e23, Err(Reason::Undecodable)),    // ldxr x3, [x17]
        (0xc803_7e23, Err(Reason::Undecodable)),    // stxr w3, x3, [x17]
    ] {
        let base = Edit::of(&[NOP, NOP, SVC], false);
        let mut edit = base.with(&check(WRITE, 16, &[point(), copy(X0, X0)]));
        let at = edit.find(2, encode(&copy(X0, X0)));
        edit.words[at] = word;
        let result = edit.check().map_err(|refusal| refusal.reason);
        assert_eq!(result, expected, "{:?}", raw(word));
    }
}

/// V レジスタの番地は、決まった距離のアクセスにだけ使える。
#[test]
fn vector_registers_are_reached_only_at_fixed_places() {
    use Reason::{GuestAccess, HostValue, VectorAccess};
    let pointer = load(OFFSET, state::VECTOR_REGISTERS);
    let with = |insns: &[Insn]| body(&[&[pointer], insns].concat());
    for op in [LOAD, STORE] {
        for size in 0..4_u8 {
            for at in (-16..=528).chain([4088]) {
                let end = i64::from(at) + (1 << size);
                if !(-256..256).contains(&at) && at % (1 << size) != 0 {
                    continue;
                }
                let expected = if at >= 0 && end <= 512 {
                    Ok(())
                } else {
                    Err(VectorAccess)
                };
                assert_eq!(with(&[access(op, size, X3, OFFSET, at)]), expected, "{at}");
            }
        }
        assert_eq!(with(&[pair(op, 3, (X3, X0), OFFSET, 496)]), Ok(()));
        assert_eq!(
            with(&[pair(op, 3, (X3, X0), OFFSET, 504)]),
            Err(VectorAccess)
        );
        assert_eq!(
            with(&[pair(op, 3, (X3, X0), OFFSET, -8)]),
            Err(VectorAccess)
        );
        assert_eq!(
            with(&[indexed(op, 3, X3, (OFFSET, X0), 0)]),
            Err(VectorAccess)
        );
        let vector = |at| {
            Insn::Access(Access {
                op,
                size: 4,
                data: DataRegisters::Vector(0),
                address: AddressMode::Offset {
                    base: OFFSET,
                    offset: at,
                },
                aligned: false,
            })
        };
        let fill = Insn::Access(Access {
            op: LOAD,
            size: 4,
            data: DataRegisters::Vector(0),
            address: AddressMode::Offset {
                base: OFFSET,
                offset: 0,
            },
            aligned: false,
        });
        assert_eq!(with(&[fill, vector(496)]), Ok(()));
        assert_eq!(with(&[fill, vector(512)]), Err(VectorAccess));
        assert_eq!(with(&[fill, vector(-1)]), Err(VectorAccess));
    }
    let cases: [(&str, Reason, &[Insn]); 8] = [
        (
            "足した番地",
            HostValue,
            &[add_sub(false, OFFSET, OFFSET, 16)],
        ),
        ("ゲストへ", HostValue, &[copy(X0, OFFSET)]),
        ("状態へ", HostValue, &[store(OFFSET, state::THREAD_POINTER)]),
        (
            "V レジスタへ",
            HostValue,
            &[access(STORE, 3, OFFSET, OFFSET, 0)],
        ),
        (
            "前の値を V レジスタへ",
            HostValue,
            &[access(STORE, 3, TAG, OFFSET, 0)],
        ),
        (
            "番号にする",
            GuestAccess,
            &[indexed(LOAD, 3, X3, (X0, OFFSET), 0)],
        ),
        (
            "欄に書く",
            Reason::Access,
            &[store(X0, state::VECTOR_REGISTERS)],
        ),
        (
            "片方の道だけ",
            GuestAccess,
            &[
                away(true, true, X0, 2),
                constant(OFFSET, 0),
                access(LOAD, 3, X3, OFFSET, 0),
            ],
        ),
    ];
    for (name, reason, insns) in cases {
        assert_eq!(with(insns), Err(reason), "{name}");
    }
}

/// 割り込みのワードは、4 バイトを、その番地のまま読むことしかできない。
#[test]
fn only_the_interrupt_word_is_read_through_its_pointer() {
    let first = SCRATCH[0];
    let with = |insn| body(&[load(first, state::INTERRUPT_WORD), insn]);
    assert_eq!(with(access(LOAD, 2, first, first, 0)), Ok(()));
    let others = [
        indexed(LOAD, 2, first, (first, X0), 0),
        pair(LOAD, 2, (first, TAG), first, 0),
    ];
    for insn in others {
        assert_eq!(with(insn), Err(Reason::Access), "{insn:?}");
    }
}

/// 合流した値を同じ物と見なすのは、どちらの道でも同じ値だったときだけ。
#[test]
fn joined_versions_are_equal_only_if_both_paths_agree() {
    let mut versions = 9;
    let mut merge = Merge {
        pairs: Vec::new(),
        versions: &mut versions,
    };
    let first = merge.version(1, 2);
    assert_eq!(merge.version(1, 2), first);
    for (a, b) in [(1, 3), (4, 2), (2, 1)] {
        assert_ne!(merge.version(a, b), first, "{a} {b}");
    }
}
