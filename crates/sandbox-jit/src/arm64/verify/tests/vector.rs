//! ホストの V レジスタを使う命令の、崩した形。

use super::*;
use crate::arm64::asm::tests::is_native;
use crate::arm64::translate::tests::{features, random_insn};
use crate::arm64::translate::uses;
use crate::insn::{Shape, Structure};

/// V レジスタの計算を 1 つだけ持つブロック
fn computation(rng: &mut Rng) -> (Insn, Edit) {
    loop {
        let insn = random_insn(rng, false);
        if is_native(&insn) {
            let block = translate(PC, &[insn, Insn::Nop], false);
            return (insn, Edit::new(block));
        }
    }
}

/// `[X27, #距離]` から V レジスタの全体を読む LDR と LDUR
fn loads_vector(word: u32) -> bool {
    let near = word & 0xffe0_0c00 == 0x3cc0_0000;
    let far = word & 0xffc0_0000 == 0x3dc0_0000;
    (near || far) && word >> 5 & 31 == 27
}

const HARMLESS: u32 = 0x9100_0421; // add x1, x1, #1

/// どの命令でも、読む V レジスタの 1 つでも、先に全体を書いていなければ通らない。
#[test]
fn every_source_must_be_written_first() {
    let mut rng = Rng(0x6401);
    let mut removed = 0;
    for _ in 0..6000 {
        let (insn, edit) = computation(&mut rng);
        assert_eq!(edit.check(), Ok(()), "{insn:?}");
        for at in 0..edit.words.len() {
            if loads_vector(edit.words[at]) {
                edit.refused(&format!("{insn:?}"), Reason::VectorRegister, |e| {
                    e.words[at] = HARMLESS;
                });
                removed += 1;
            }
        }
        let (read, ..) = uses(&insn);
        let distinct: std::collections::BTreeSet<_> = read.into_iter().collect();
        let loads = edit.words.iter().filter(|word| loads_vector(**word));
        assert_eq!(loads.count(), distinct.len(), "{insn:?}");
    }
    assert!(removed > 6000, "{removed}");
}

/// V8〜V31 は、読むことも書くこともできない。
#[test]
fn only_the_low_registers_are_used() {
    let mut rng = Rng(0x6402);
    let mut refused = 0;
    for _ in 0..6000 {
        let (insn, edit) = computation(&mut rng);
        let at = edit.words.iter().position(|word| {
            crate::decode::decode(*word, features()).is_some_and(|insn| is_native(&insn))
        });
        let at = at.expect("計算の語がある");
        for shift in [0, 5, 10, 16] {
            for bit in [3, 4] {
                let word = edit.words[at] ^ 1 << (shift + bit);
                let Some(changed) = crate::decode::decode(word, features()) else {
                    continue;
                };
                if !is_native(&changed) {
                    continue;
                }
                let (read, _, written, _) = uses(&changed);
                if read
                    .into_iter()
                    .chain(written)
                    .any(|register| register >= 8)
                {
                    edit.refused(&format!("{insn:?}"), Reason::VectorRegister, |e| {
                        e.words[at] = word;
                    });
                    refused += 1;
                }
            }
        }
    }
    assert!(refused > 10_000, "{refused}");
}

/// 片方の道だけで書いた物は、読めない。前の命令の値は、同じブロックの中なら読める。
#[test]
fn joined_paths_keep_only_common_vectors() {
    let base = Edit::of(&[NOP, NOP, SVC], false);
    let fill = decoded(&[0x4e08_0c20])[0]; // dup v0.2d, x1
    let read = decoded(&[0x9e66_0000])[0]; // fmov x0, d0
    let skip = |insns: usize| if_zero(true, X0, 0, insns);
    let check = |insns: &[Insn]| base.with(insns).check().map_err(|refusal| refusal.reason);
    assert_eq!(check(&[fill, read]), Ok(()));
    assert_eq!(check(&[fill, skip(2), fill, read]), Ok(()));
    assert_eq!(check(&[skip(2), fill, read]), Err(Reason::VectorRegister));
    assert_eq!(check(&[read]), Err(Reason::VectorRegister));
}

/// ゲストの値でない物は、V レジスタに入らず、V レジスタの値はホストのレジスタに入らない。
#[test]
fn host_values_do_not_enter_vectors() {
    let base = Edit::of(&[NOP, NOP, SVC], false);
    let check = |insns: &[Insn]| base.with(insns).check().map_err(|refusal| refusal.reason);
    let pointer = load(SCRATCH[1], state::VECTOR_REGISTERS);
    // dup v0.2d, x17、fmov d0, x17、ins v0.d[0], x17、scvtf d0, x17
    for word in [0x4e08_0e20, 0x9e67_0220, 0x9e62_0220] {
        let insn = decoded(&[word])[0];
        assert_eq!(check(&[pointer, insn]), Err(Reason::HostValue), "{word:#x}");
    }
    let fill = decoded(&[0x4e08_0c20])[0];
    for (rd, reason) in [
        (25, Reason::ReservedRegister),
        (26, Reason::ReservedRegister),
    ] {
        let insn = decoded(&[0x9e66_0000 | rd])[0]; // fmov xd, d0
        assert_eq!(check(&[fill, insn]), Err(reason), "{rd}");
    }
}

/// ホストにない拡張の命令は通さない。
#[test]
fn missing_extensions_are_refused() {
    let cases = [
        (0x4e28_4820, Features::AES),     // aese v0.16b, v1.16b
        (0x0ee2_e020, Features::PMULL),   // pmull v0.1q, v1.1d, v2.1d
        (0x5e02_0020, Features::SHA1),    // sha1c q0, s1, v2.4s
        (0x5e02_4020, Features::SHA2),    // sha256h q0, q1, v2.4s
        (0x9ac3_4c20, Features::CRC32),   // crc32x w0, w1, x3
        (0xce62_8020, Features::SHA512),  // sha512h q0, q1, v2.2d
        (0xce02_0c20, Features::SHA3),    // eor3 v0.16b, v1.16b, v2.16b, v3.16b
        (0x1e7e_0020, Features::JSCVT),   // fjcvtzs w0, d1
        (0x4e82_9420, Features::DOTPROD), // sdot v0.4s, v1.16b, v2.16b
    ];
    let all = Features::from_bits(u64::MAX);
    for (word, feature) in cases {
        let insn = crate::decode::decode(word, all).unwrap();
        let block = translate(PC, &[insn], false);
        let check = |host| {
            let links = 0..block.links.len() as u32;
            verify_for(host, PC, &block, false, links).map_err(|refusal| refusal.reason)
        };
        assert_eq!(check(all), Ok(()), "{word:#x}");
        let missing = check(all.without(feature));
        assert_eq!(missing, Err(Reason::Undecodable), "{word:#x}");
    }
}

/// 構造体の読み書きは、照合したページの中の番地から、照合した大きさまで。
#[test]
fn structures_stay_within_the_checked_bytes() {
    // ld4 {v1.16b-v4.16b}, [x1]、st4、ld3 {v1.b-v3.b}[2], [x1]、ld1r {v1.2d}, [x1]
    for word in [0x4c40_0021, 0x4c00_0021, 0x0d40_2821, 0x4d40_cc21_u32] {
        let guest = decoded(&[word])[0];
        let Insn::Structure(structure) = guest else {
            panic!("{guest:?}");
        };
        let edit = Edit::new(translate(PC, &[guest, Insn::Nop], false));
        assert_eq!(edit.check(), Ok(()), "{word:#x}");
        let host = Structure {
            first: 0,
            base: SCRATCH[1],
            ..structure
        };
        let at = edit.find(0, encode(&Insn::Structure(host)));
        let refused = |name: &str, reason, host| {
            edit.refused(name, reason, |e| e.put(at, Insn::Structure(host)));
        };
        refused(
            "番地そのもの",
            Reason::GuestAccess,
            Structure { base: X1, ..host },
        );
        refused(
            "SP から",
            Reason::ReservedRegister,
            Structure {
                base: Reg::Sp,
                ..host
            },
        );
        refused(
            "V7 を越える",
            Reason::VectorRegister,
            Structure { first: 8, ..host },
        );
        if host.count > 1 {
            refused(
                "V8 に届く",
                Reason::VectorRegister,
                Structure { first: 6, ..host },
            );
        }
        edit.refused("書き戻す", Reason::Access, |e| {
            // Rm が 31 の、後で足す形
            e.words[at] |= 1 << 23 | 31 << 16;
        });
        // 照合を 1 バイト短くする。最後のバイトの番地を作る足し算
        let last = add_sub(false, SCRATCH[2], X1, structure.bytes() as u64 - 1);
        let short = add_sub(false, SCRATCH[2], X1, structure.bytes() as u64 - 2);
        let check = edit.find(0, encode(&last));
        edit.refused("照合より長い", Reason::GuestAccess, |e| {
            e.put(check, short);
        });
    }
    // 1 つの要素だけを読むと、他の要素の前の値が残る
    let one = Edit::of(&[0x0d40_2821, NOP], false);
    let load = one
        .words
        .iter()
        .position(|word| loads_vector(*word))
        .unwrap();
    one.refused("前の値", Reason::VectorRegister, |e| {
        e.words[load] = HARMLESS;
    });
    // 読み込みの照合では書けない
    let load = Edit::of(&[0x4c40_7021, NOP], false); // ld1 {v1.16b}, [x1]
    let Insn::Structure(insn) = decoded(&[0x4c40_7220])[0] else {
        panic!();
    };
    assert_eq!(insn.shape, Shape::Whole { q: true });
    let at = load.find(0, encode(&Insn::Structure(insn)));
    let mut store = load.clone();
    store.put(
        at - 1,
        decoded(&[0x4e08_0c20])[0], // dup v0.2d, x1
    );
    store.put(
        at,
        Insn::Structure(Structure {
            load: false,
            ..insn
        }),
    );
    // V レジスタの番地を読む語を `dup` で消したため、後の `str` も同じ理由で断られる。位置も比べる
    let refusal = store.check().unwrap_err();
    assert_eq!((refusal.at, refusal.reason), (4 * at, Reason::GuestAccess));
}
