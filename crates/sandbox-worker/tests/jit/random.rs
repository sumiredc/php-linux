//! 乱数で作る命令列。手で書いたケースにない、即値、シフト、レジスタの重なりの組み合わせを試す。
//!
//! go-linux の `testdata/translate/random.go` の整数の部分を手本にした (MIT、LICENSE-go-linux)。
//! 命令の種類を足すときは、[`FORMS`] に 1 行加える。
//!
//! `src/jit/differential.rs` も、同じ表から 1 命令ずつの組み合わせを作る ([`any_word`])。

use std::fmt::Write;

/// 命令の形。どの組み合わせも正しい符号になるように、使えない値のある欄は行を分ける
struct Form {
    bits: u32,
    /// 乱数にするビット。レジスタの欄は含めない
    free: u32,
    registers: &'static [Field],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    /// 書き込み先。記録するまで上書きされないように、1 組の中で重ねない
    Rd,
    /// 5 ビット目からの読み込み元。31 は XZR か SP
    Rn,
    Rm,
    Ra,
    /// 下位 5 ビットの読み込み元
    Rt,
}

use Field::{Ra, Rd, Rm, Rn, Rt};

const fn form(bits: u32, free: u32, registers: &'static [Field]) -> Form {
    Form {
        bits,
        free,
        registers,
    }
}

const FORMS: &[Form] = &[
    // 加減算。即値、シフト (ROR は使えず、32 ビットでは 31 まで)、拡張 (左シフトは 4 まで)、桁上がり
    form(0x1100_0000, 0xe07f_fc00, &[Rd, Rn]),
    form(0x0b00_0000, 0x6040_7c00, &[Rd, Rn, Rm]),
    form(0x8b00_0000, 0x6040_fc00, &[Rd, Rn, Rm]),
    form(0x8b80_0000, 0x6000_fc00, &[Rd, Rn, Rm]),
    form(0x0b20_0000, 0xe000_ec00, &[Rd, Rn, Rm]),
    form(0x0b20_1000, 0xe000_e000, &[Rd, Rn, Rm]),
    form(0x1a00_0000, 0xe000_0000, &[Rd, Rn, Rm]),
    // 論理演算。シフト (BIC などの否定を含む) と、即値 (幅 64、32、8 の、1 の並び)
    form(0x0a00_0000, 0x60e0_7c00, &[Rd, Rn, Rm]),
    form(0x8a00_0000, 0x60e0_fc00, &[Rd, Rn, Rm]),
    form(0x9240_0000, 0x603f_7c00, &[Rd, Rn]),
    form(0x1200_0000, 0xe01f_3c00, &[Rd, Rn]),
    form(0x1200_c000, 0xe007_1800, &[Rd, Rn]),
    // MOVN、MOVZ、MOVK、ビットの切り出しと挿入 (SBFM、BFM、UBFM)、EXTR
    form(0x1280_0000, 0x803f_ffe0, &[Rd]),
    form(0x5280_0000, 0xa03f_ffe0, &[Rd]),
    form(0xd2c0_0000, 0x203f_ffe0, &[Rd]),
    form(0x1300_0000, 0x201f_7c00, &[Rd, Rn]),
    form(0x5300_0000, 0x001f_7c00, &[Rd, Rn]),
    form(0x9340_0000, 0x203f_fc00, &[Rd, Rn]),
    form(0xd340_0000, 0x003f_fc00, &[Rd, Rn]),
    form(0x1380_0000, 0x0000_7c00, &[Rd, Rn, Rm]),
    form(0x93c0_0000, 0x0000_fc00, &[Rd, Rn, Rm]),
    // CCMN、CCMP (レジスタと即値)、CSEL など
    form(0x3a40_0000, 0xc01f_f80f, &[Rn]),
    form(0x1a80_0000, 0xc000_f400, &[Rd, Rn, Rm]),
    // RBIT、REV16、REV (32 ビットは REV、64 ビットは REV32)、CLZ、CLS、64 ビットの REV
    form(0x5ac0_0000, 0x8000_0400, &[Rd, Rn]),
    form(0x5ac0_0800, 0x8000_0000, &[Rd, Rn]),
    form(0x5ac0_1000, 0x8000_0400, &[Rd, Rn]),
    form(0xdac0_0c00, 0, &[Rd, Rn]),
    // UDIV、SDIV、レジスタの値だけのシフト
    form(0x1ac0_0800, 0x8000_0400, &[Rd, Rn, Rm]),
    form(0x1ac0_2000, 0x8000_0c00, &[Rd, Rn, Rm]),
    // MADD、MSUB、SMADDL と UMADDL など、SMULH と UMULH
    form(0x1b00_0000, 0x8000_8000, &[Rd, Rn, Rm, Ra]),
    form(0x9b20_0000, 0x0080_8000, &[Rd, Rn, Rm, Ra]),
    form(0x9b40_7c00, 0x0080_0000, &[Rd, Rn, Rm]),
    // 次の命令を飛び越す B.cond、CBZ、CBNZ、TBZ、TBNZ
    form(0x5400_0040, 0x0000_000f, &[]),
    form(0x3400_0040, 0x8100_0000, &[Rt]),
    form(0x3600_0040, 0x81f8_0000, &[Rt]),
    // NZCV の読み書き
    form(0xd53b_4200, 0, &[Rd]),
    form(0xd51b_4200, 0, &[Rt]),
];

/// ゲストのプログラムに混ぜられない物。飛び先や書く値が、記録に使うレジスタや時刻に関わる
const FLOW: &[Form] = &[
    // ADR、ADRP。B と BL。近くの前後へ
    form(0x1000_0000, 0xe0ff_ffe0, &[Rd]),
    form(0x1400_0000, 0x8000_000f, &[]),
    form(0x17ff_fff0, 0x8000_000f, &[]),
    // B.cond、CBZ、CBNZ、TBZ、TBNZ。自分自身へも
    form(0x5400_0000, 0x0000_01ef, &[]),
    form(0x54ff_fe00, 0x0000_01ef, &[]),
    form(0x3400_0000, 0x8100_01e0, &[Rt]),
    form(0x34ff_fe00, 0x8100_01e0, &[Rt]),
    form(0x3600_0000, 0x81f8_01e0, &[Rt]),
    form(0x3607_fe00, 0x81f8_01e0, &[Rt]),
    // BR、BLR、RET
    form(0xd61f_0000, 0x0020_0000, &[Rn]),
    form(0xd65f_0000, 0, &[Rn]),
    // TPIDR の読み書き、CNTVCT、決まった値 (CTR、DCZID、CNTFRQ、MIDR)
    form(0xd51b_d040, 0x0020_0000, &[Rt]),
    form(0xd53b_e040, 0, &[Rd]),
    form(0xd53b_0020, 0, &[Rd]),
    form(0xd53b_00e0, 0, &[Rd]),
    form(0xd53b_e000, 0, &[Rd]),
    form(0xd538_0000, 0, &[Rd]),
    // NOP などのヒント、DSB、DMB、ISB
    form(0xd503_201f, 0, &[]),
    form(0xd503_309f, 0x0000_0f20, &[]),
    form(0xd503_30df, 0x0000_0f00, &[]),
];

/// 1 命令ずつ確かめるための、どの形でも選ぶ語。レジスタの重なり、SP と XZR、固定されたレジスタ (x0〜x3)、
/// 端のシフトの量を多くする
pub fn any_word(random: &mut Random) -> u32 {
    let count = FORMS.len() + FLOW.len();
    let number = random.below(count as u32) as usize;
    let form = FORMS.iter().chain(FLOW).nth(number).unwrap();
    let same = (random.below(4) == 0).then(|| random.register());
    let word = form.fill(random, |random, _| {
        same.unwrap_or_else(|| random.register())
    });
    // 即値のシフトの量。どの形でも、自由なビットは互いに関係なく選べる
    let amount = 0x3f << 10 & form.free;
    if random.below(4) == 0 {
        let edge = [0, 1, 31, 32, 63][random.below(5) as usize] << 10;
        return word & !amount | edge & amount;
    }
    word
}

/// `rd` に書く、分岐を含むかもしれない整数の命令
pub fn integer_word(random: &mut Random, rd: u32) -> u32 {
    FORMS[random.below(FORMS.len() as u32) as usize].word(random, rd)
}

/// 書き込み先に使うレジスタ。残りの x0〜x15 は、組の間、始めの値のまま残る
const FIRST_RD: u32 = 16;
/// 1 組の命令の数
const LENGTH: u32 = 10;

/// `groups` 組の命令列。それぞれ、別の値を入れたレジスタから始め、終わりに記録する。
pub fn integer(groups: u32) -> String {
    let mut random = Random(0x47);
    let mut text = String::new();
    // 全ての形が、どこかの組に必ず入る
    assert!((groups * LENGTH) as usize >= FORMS.len());
    let mut forms = FORMS.iter().cycle();
    for group in 0..groups {
        // 半分の組では、1 命令ごとのフラグも混ぜて残す。残りでは、フラグを挟まずに次の命令につなぐ
        let keep_flags = group % 2 == 0;
        text += "\tadr\tx30, 8f\n";
        for i in (0..28).step_by(2) {
            writeln!(text, "\tldp\tx{i}, x{}, [x30, #{}]", i + 1, i * 8).unwrap();
        }
        text += "\tldr\tx28, [x30, #224]\n\tmsr\tnzcv, x28\n";
        for i in 0..LENGTH {
            let form = if random.below(2) == 0 {
                forms.next().unwrap()
            } else {
                &FORMS[random.below(FORMS.len() as u32) as usize]
            };
            writeln!(
                text,
                "\t.inst\t{:#010x}",
                form.word(&mut random, FIRST_RD + i)
            )
            .unwrap();
            if keep_flags {
                text += "\tmrs\tx28, nzcv\n\teor\tx29, x28, x29, ror #7\n";
            }
        }
        // 最後の命令が分岐なら、nop だけを飛び越す
        write!(
            text,
            "\tnop\n\tCHECK\t\"group-{group}\"\n\tb\t9f\n\t.balign 8\n8:\n"
        )
        .unwrap();
        for _ in 0..28 {
            writeln!(text, "\t.quad\t{:#x}", random.value()).unwrap();
        }
        writeln!(text, "\t.quad\t{:#x}\n9:", random.below(16) << 28).unwrap();
    }
    text
}

impl Form {
    /// 書き込み先の 31 (XZR か SP) は使わない。SP を壊すと、記録できない
    fn word(&self, random: &mut Random, rd: u32) -> u32 {
        self.fill(random, |random, field| match field {
            Rd => rd,
            _ => random.source(),
        })
    }

    fn fill(&self, random: &mut Random, choose: impl Fn(&mut Random, Field) -> u32) -> u32 {
        let mut word = self.bits | random.next() as u32 & self.free;
        for register in self.registers {
            let shift = match register {
                Rd | Rt => 0,
                Rn => 5,
                Ra => 10,
                Rm => 16,
            };
            word |= choose(random, *register) << shift;
        }
        word
    }
}

/// splitmix64。種を固定し、いつも同じ命令列にする
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }

    pub fn below(&mut self, limit: u32) -> u32 {
        (self.next() % u64::from(limit)) as u32
    }

    fn source(&mut self) -> u32 {
        if self.below(8) == 0 {
            31
        } else {
            self.below(28)
        }
    }

    fn register(&mut self) -> u32 {
        match self.below(8) {
            0 => 31,
            1..=3 => self.below(4),
            _ => self.below(31),
        }
    }

    /// フラグや幅で結果が変わりやすい値を多くする。
    pub fn value(&mut self) -> u64 {
        const EDGES: [u64; 9] = [
            0,
            1,
            u64::MAX,
            1 << 63,
            (1 << 63) - 1,
            1 << 31,
            (1 << 31) - 1,
            0xffff_ffff,
            0x8000_0000_ffff_ffff,
        ];
        match self.below(6) {
            0 => EDGES[self.below(9) as usize],
            1 => u64::from(self.below(64)),
            2 => u64::from(self.below(64)).wrapping_sub(32),
            _ => self.next(),
        }
    }
}
