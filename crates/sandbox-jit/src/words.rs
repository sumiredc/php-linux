//! ゲストの命令の語の作り方。テストとファジングが使う。

pub struct Rng(pub u64);

impl Rng {
    /// SplitMix64
    #[allow(
        clippy::should_implement_trait,
        reason = "feature `fuzzing` でだけ公開される"
    )]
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
const FORMS: [(u32, u32); 83] = [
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
    // 上の枠にもあるが、決まったビットが多く、めったに当たらない物
    (0x1e20_4000, 0xff20_7c00), // FMOV、FCVT、FRINTN など
    (0x1e20_2000, 0xff20_fc07), // FCMP
    (0x1e7e_0000, 0xffff_fc00), // FJCVTZS
    (0x9eae_0000, 0xfffe_fc00), // 上位 64 ビットの FMOV
    (0x0e00_0800, 0xbf20_8c00), // ZIP、UZP、TRN
    (0x2e00_0000, 0xbfe0_8400), // EXT
    (0x0c9f_0000, 0xbfbf_0000), // 構造体の、読んだ大きさだけ進める形
    (0x0d9f_0000, 0xbf9f_0000),
    (0x0e80_9400, 0x9fe0_fc00), // SDOT、UDOT
    (0xcec0_8000, 0xffff_fc00), // SHA512SU0
    (0x5e00_0400, 0xffe0_fc00), // スカラーの DUP
    (0x5e28_0800, 0xffff_cc00), // SHA1H、SHA1SU1、SHA256SU0
    (0xd538_0000, 0xffff_f000), // ID レジスタ
    (0xd503_201f, 0xffff_e01f), // ヒントとバリア
    (0xd500_0000, 0xffc0_0000), // ヒント、バリア、システムレジスタ
];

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
