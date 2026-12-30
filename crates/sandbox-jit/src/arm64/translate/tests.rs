use super::super::usable;
use super::super::verify::verify;
use super::*;
use crate::decode::decode;
use crate::features::Features;
use crate::insn::LogicOp;

#[cfg(target_arch = "aarch64")]
mod run;

const PC: u64 = 0x40_1000;
const LAST_PAGE: u64 = (1 << 48) - 4096;

pub struct Rng(pub u64);

impl Rng {
    /// SplitMix64
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ z >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ z >> 31
    }

    pub fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }

    pub fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

/// 変換する命令の形 (決まったビット、その位置)。go-linux の `verify_test.go` の表に、
/// 読み書きと、浮動小数点とベクトルの大きな枠を足した物
const FORMS: [(u32, u32); 68] = [
    (0x1100_0000, 0x1f80_0000), // 足し算 (即値)
    (0x0b00_0000, 0x1f20_0000), // 足し算 (ずらしたレジスタ)
    (0x0b20_0000, 0x1fe0_0000), // 足し算 (拡張したレジスタ)
    (0x0a00_0000, 0x1f00_0000), // 論理演算
    (0x1200_0000, 0x1f80_0000), // 論理演算 (即値)
    (0x1280_0000, 0x1f80_0000), // MOVZ、MOVN、MOVK
    (0x1300_0000, 0x1f80_0000), // SBFM、BFM、UBFM
    (0x1380_0000, 0x7fa0_0000), // EXTR
    (0x1a00_0000, 0x1fe0_fc00), // ADC、SBC
    (0x3a40_0000, 0x3fe0_0410), // CCMN、CCMP
    (0x1a80_0000, 0x3fe0_0800), // CSEL など
    (0x5ac0_0000, 0x7fff_e000), // RBIT、REV、CLZ、CLS
    (0x1ac0_0800, 0x7fe0_f800), // UDIV、SDIV
    (0x1ac0_2000, 0x7fe0_f000), // LSLV など
    (0x1b00_0000, 0x7fe0_0000), // MADD、MSUB
    (0x9b20_0000, 0xff60_0000), // SMADDL など
    (0x9b40_7c00, 0xff60_fc00), // SMULH、UMULH
    (0x1000_0000, 0x1f00_0000), // ADR、ADRP
    (0x1400_0000, 0x7c00_0000), // B、BL
    (0x5400_0000, 0xff00_0010), // B.cond
    (0x3400_0000, 0x7e00_0000), // CBZ、CBNZ
    (0x3600_0000, 0x7e00_0000), // TBZ、TBNZ
    (0xd61f_0000, 0xff9f_fc1f), // BR、BLR、RET
    (0xd400_0001, 0xffe0_001f), // SVC
    (0xd53b_d040, 0xffff_ffe0), // MRS TPIDR_EL0
    (0xd51b_d040, 0xffff_ffe0), // MSR TPIDR_EL0
    (0xd53b_4200, 0xffff_ffe0), // MRS NZCV
    (0xd51b_4200, 0xffff_ffe0), // MSR NZCV
    (0xd53b_e040, 0xffff_ffe0), // MRS CNTVCT_EL0
    (0x1ac0_4000, 0x7fe0_e000), // CRC32 など
    (0x3800_0000, 0x3b20_0000), // LDUR、STUR、前後の更新 (ベクトルも)
    (0x3820_0800, 0x3b20_0c00), // [Xn, Xm]
    (0x3900_0000, 0x3b00_0000), // [Xn, #即値]
    (0x2800_0000, 0x3e00_0000), // LDP、STP
    (0x2c00_0000, 0x3e00_0000), // ベクトルの LDP、STP
    (0x1800_0000, 0x3b00_0000), // リテラル
    (0x0800_0000, 0x3fa0_0000), // LDXR、STXR
    (0x0820_0000, 0x3fa0_0000), // その組と CASP
    (0x0820_7c00, 0xbfa0_7c00), // CASP
    (0x089f_fc00, 0x3fbf_fc00), // LDAR、STLR
    (0x08a0_7c00, 0x3fa0_7c00), // CAS
    (0x3820_0000, 0x3f20_0c00), // LDADD など
    (0x3820_8000, 0x3f20_fc00), // SWP
    (0xd50b_7420, 0xffff_ffe0), // DC ZVA
    (0xd503_305f, 0xffff_f0ff), // CLREX
    (0xd53b_4400, 0xffff_ffc0), // MRS FPCR、FPSR
    (0xd51b_4400, 0xffff_ffc0), // MSR FPCR、FPSR
    (0x1e20_0000, 0x7fa0_0000), // スカラーの浮動小数点と、汎用レジスタとの変換
    (0x1e00_0000, 0x7fa0_0000), // 固定小数点
    (0x9e66_0000, 0xfff6_fc00), // FMOV (汎用レジスタ)
    (0x1f00_0000, 0xff80_0000), // FMADD など
    (0x0e20_0400, 0x9f20_0400), // 同じ大きさの 3 つ
    (0x5e20_0400, 0xdf20_0400),
    (0x0e20_0000, 0x9f20_0c00), // 広げる、狭める
    (0x0e20_0800, 0x9f3e_0c00), // 1 つ
    (0x5e20_0800, 0xdf3e_0c00),
    (0x0e30_0800, 0x8f3e_0c00), // 横断
    (0x0f00_0400, 0x9f80_0400), // 即値のシフトと、値
    (0x5f00_0400, 0xdf80_0400),
    (0x0f00_0000, 0x8f00_0400), // 要素を指定する
    (0x0e00_0400, 0x9fe0_8400), // DUP など
    (0x0e00_0000, 0xbf20_8c00), // TBL
    (0x4e28_0800, 0x9f3e_0c00), // AES
    (0x5e00_0000, 0xdf20_8c00), // SHA
    (0xce00_0000, 0xff00_0000), // SHA512、SHA3
    (0x0c00_0000, 0xbfbf_0000), // 構造体の全体
    (0x0d00_0000, 0xbf9f_0000), // 1 つの要素
    (0x0c80_0000, 0xbe80_0000), // 書き戻す形
];

/// 変換する拡張。このホストにない物は除く
pub fn features() -> Features {
    usable(Features::from_bits((1 << 10) - 1))
}

/// ホストのレジスタにない物と、31 番
const SPILLED: [u32; 10] = [16, 17, 18, 24, 25, 26, 27, 28, 29, 31];

/// 変換する命令の形が多い、乱数の語。違法な物も混ざる
pub fn random_word(rng: &mut Rng) -> u32 {
    if rng.below(16) == 0 {
        return rng.next() as u32;
    }
    let (fixed, mask) = rng.pick(&FORMS);
    let mut word = rng.next() as u32;
    for shift in [0, 5, 10, 16] {
        if rng.below(3) == 0 {
            word = word & !(31 << shift) | rng.pick(&SPILLED) << shift;
        }
    }
    // 近くへの分岐を増やす
    if rng.below(2) == 0 && [0x5400_0000, 0x3400_0000, 0x3600_0000].contains(&fixed) {
        let place = if fixed == 0x3600_0000 {
            0x3fff
        } else {
            0x7_ffff
        };
        word = word & !(place << 5) | (rng.below(24) as u32).wrapping_sub(4) << 5 & place << 5;
    }
    word & !mask | fixed
}

/// 変換できる命令。`last` の他は、ブロックを終えない
pub fn random_insn(rng: &mut Rng, last: bool) -> Insn {
    loop {
        let insn = decode(random_word(rng), features());
        let usable = |insn: &Insn| last || !insn.ends_block();
        if let Some(insn) = insn.filter(usable) {
            return insn;
        }
    }
}

pub fn random_block(rng: &mut Rng) -> Vec<Insn> {
    let count = 1 + rng.below(MAX_INSNS);
    (1..=count)
        .map(|index| random_insn(rng, index == count))
        .collect()
}

pub fn decoded(words: &[u32]) -> Vec<Insn> {
    let decoded = words.iter().map(|word| decode(*word, features()));
    decoded.map(Option::unwrap).collect()
}

fn check(pc: u64, translation: &Translation) {
    let result = verify(
        pc,
        translation,
        translation.metered,
        0..translation.links.len() as u32,
    );
    assert_eq!(result, Ok(()), "{pc:#x} {translation:x?}");
}

/// 作った物は、必ず検証器を通る。
#[test]
fn every_block_passes_the_verifier() {
    let offsets = [0, 4, -4, 8, -4092, 4096, -4096, (1 << 27) - 4, -(1 << 27)];
    let endings = offsets
        .map(|offset| Insn::Branch {
            link: false,
            offset,
        })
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

#[test]
fn random_blocks_pass_the_verifier() {
    let mut rng = Rng(0x6262);
    for _ in 0..5000 {
        let insns = random_block(&mut rng);
        // ブロックはページをまたがない
        let page = rng.next() >> 16 & !0xfff;
        let pc = page + 4 * rng.below(1025 - insns.len()) as u64;
        for metered in [false, true] {
            check(pc, &translate(pc, &insns, metered));
        }
    }
}

/// どの命令も、どのレジスタでも、1 つだけのブロックにできる。
#[test]
fn every_instruction_passes_the_verifier() {
    let mut rng = Rng(3);
    for _ in 0..30_000 {
        let insn = random_insn(&mut rng, true);
        for metered in [false, true] {
            check(PC, &translate(PC, &[insn], metered));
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
    let mut builder = Builder::new(pc, insns, metered);
    for index in 0..insns {
        builder.begin(index);
        if index == from {
            let branch = Insn::CompareBranch {
                sf: true,
                nonzero: true,
                rt: Reg::X(0),
                offset: 0,
            };
            builder.side_exit(branch, target);
        }
    }
    builder.jump_to(pc.wrapping_add(4 * insns as u64));
    builder.finish()
}

/// ホストの V レジスタは、読む物だけを V0 から順に読み、結果の全体を書き戻す。
#[test]
fn vector_instructions_are_renamed() {
    let body = |word: u32| {
        let translation = translate(PC, &decoded(&[word]), false);
        let words = translation.code.as_chunks::<4>().0.iter();
        let words: Vec<_> = words.map(|word| u32::from_le_bytes(*word)).collect();
        words[2..translation.links[0].at / 4].to_vec()
    };
    let file = 0xf840_0000 | (state::VECTOR_REGISTERS as u32 & 0x1ff) << 12 | 25 << 5 | 27;
    let load = |host, guest: u32| {
        // 近い距離は LDUR になる
        if guest < 16 {
            0x3cc0_0000 | guest << 16 | 27 << 5 | host
        } else {
            0x3dc0_0000 | guest << 10 | 27 << 5 | host
        }
    };
    let store = |host, guest| load(host, guest) & !(1 << 22);
    // add v31.4s, v9.4s, v20.4s
    let expected = [file, load(0, 9), load(1, 20), 0x4ea1_8400, store(0, 31)];
    assert_eq!(body(0x4eb4_853f), expected);
    // add v9.4s, v9.4s, v9.4s
    let expected = [file, load(0, 9), 0x4ea0_8400, store(0, 9)];
    assert_eq!(body(0x4ea9_8529), expected);
    // mla v31.4s, v9.4s, v20.4s は、前の値も読む
    let expected = [
        file,
        load(0, 9),
        load(1, 20),
        load(2, 31),
        0x4ea1_9402,
        store(2, 31),
    ];
    assert_eq!(body(0x4eb4_953f), expected);
    // tbl v2.16b, {v31.16b, v0.16b}, v0.16b は、番号が一周する
    let expected = [file, load(0, 31), load(1, 0), 0x4e01_2000, store(0, 2)];
    assert_eq!(body(0x4e00_23e2), expected);
    // dup v3.16b, w1
    assert_eq!(body(0x4e01_0c23), [file, 0x4e01_0c20, store(0, 3)]);
}

/// 1 つのブロックで一番長くなる物も、長さの上限と、課金の分岐 (TBNZ) の届く 32 KiB に収まる。
#[test]
fn the_longest_blocks_fit() {
    let mut rng = Rng(5);
    let mut longest = 0;
    let far = decoded(&[0x5480_0000])[0]; // b.eq 遠く
    let insns = (0..3000).map(|_| random_insn(&mut rng, false));
    for insn in insns.chain([far]) {
        for metered in [false, true] {
            // 作れる一番大きい番地
            let pc = LAST_PAGE | 1 << 63;
            let translation = translate(pc, &[insn; MAX_INSNS], metered);
            check(pc, &translation);
            longest = longest.max(translation.code.len());
        }
    }
    assert!((3000..16 << 10).contains(&longest), "{longest}");
}

/// ホストのレジスタにある物は、そのまま同じ語になる。他は、作業用のレジスタで読み書きする。
#[test]
fn instructions_keep_their_words() {
    let body = |word: u32| {
        let translation = translate(PC, &decoded(&[word]), false);
        let words = translation.code.as_chunks::<4>().0.iter();
        let words: Vec<_> = words.map(|word| u32::from_le_bytes(*word)).collect();
        // 課金の 2 つの後から、連結の番号の前まで
        words[2..translation.links[0].at / 4].to_vec()
    };
    for word in [
        0xab02_0c20, // adds x0, x1, x2, lsl #3
        0xf240_1c1f, // tst x0, #0xff
        0x1b0c_b56e, // madd w14, w11, w12, w13
        0xdac0_1017, // clz x23, x0
        0xfa5e_1024, // ccmp x1, x30, #4, ne
    ] {
        assert_eq!(body(word), [word], "{word:#x}");
    }
    let load = |rt, guest: i32| 0xf840_0320 | ((guest * 8 - 256) as u32 & 0x1ff) << 12 | rt;
    let store = |rt, guest: i32| load(rt, guest) & !(1 << 22);
    // add sp, sp, #16
    let expected = [load(16, 31), 0x9100_4210, store(16, 31)];
    assert_eq!(body(0x9100_43ff), expected);
    // madd x29, x28, x27, x28
    let expected = [load(16, 28), load(17, 27), 0x9b11_4210, store(16, 29)];
    assert_eq!(body(0x9b1b_739d), expected);
    // 作業用のレジスタと同じ番号でも、状態に書く。add x16, x16, x17
    let expected = [load(16, 16), load(17, 17), 0x8b11_0210, store(16, 16)];
    assert_eq!(body(0x8b11_0210), expected);
    // bfi x18, x0, #8, #8 は、前の値も読む
    let expected = [load(16, 18), 0xb378_1c10, store(16, 18)];
    assert_eq!(body(0xb378_1c12), expected);
}

#[test]
fn flags_are_kept_as_they_are() {
    for flags in 0..16 {
        let nzcv = flags << 28;
        assert_eq!(unpack_flags(pack_flags(nzcv)), nzcv);
        assert_eq!(pack_flags(nzcv | 0x0fff_ffff), nzcv.into());
        assert_eq!(unpack_flags(1 << 32 | 1 | u64::from(nzcv)), nzcv);
    }
}

/// 論理演算の即値が、変換の間に変わらない。
#[test]
fn logical_immediates_survive() {
    let insns = decoded(&[0x9203_e41f]); // and sp, x0, #0xe000e000e000e000 のような周期のある値
    let Insn::Data(Data::Logic {
        op: LogicOp::And,
        operand,
        ..
    }) = insns[0]
    else {
        panic!("{insns:?}");
    };
    let code = translate(PC, &insns, false).code;
    let word = u32::from_le_bytes(*code[8..].first_chunk().unwrap());
    let again = decode(word, features());
    let Some(Insn::Data(Data::Logic { operand: host, .. })) = again else {
        panic!("{again:?}");
    };
    assert_eq!(host, operand);
}
