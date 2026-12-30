//! 乱数で作る命令列。手で書いたケースにない、即値、シフト、レジスタの重なりの組み合わせを試す。
//!
//! go-linux の `testdata/translate/random.go` の整数の部分を手本にした (MIT、LICENSE-go-linux)。
//! 命令の種類を足すときは、[`FORMS`] に 1 行加える。
//!
//! `src/jit/differential.rs` も、同じ表から 1 命令ずつの組み合わせを作る ([`any_word`])。

use std::fmt::Write;
use std::sync::LazyLock;

/// 命令の形。どの組み合わせも正しい符号になるように、使えない値のある欄は行を分ける
pub struct Form {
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
    // CRC32B と CRC32H、CRC32W、CRC32X。CRC32C も
    form(0x1ac0_4000, 0x0000_1400, &[Rd, Rn, Rm]),
    form(0x1ac0_4800, 0x0000_1000, &[Rd, Rn, Rm]),
    form(0x9ac0_4c00, 0x0000_1000, &[Rd, Rn, Rm]),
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

/// スカラーの浮動小数点。Rd と Rn は、命令によって汎用レジスタか V レジスタになる
pub const FLOATS: &[Form] = &[
    // FMUL、FDIV、FADD、FSUB、FMAX、FMIN、FMAXNM、FMINNM と、FNMUL
    form(0x1e20_0800, 0x0040_7000, &[Rd, Rn, Rm]),
    form(0x1e20_8800, 0x0040_0000, &[Rd, Rn, Rm]),
    // FMOV、FABS、FNEG、FSQRT
    form(0x1e20_4000, 0x0041_8000, &[Rd, Rn]),
    // FRINTN、FRINTP、FRINTM、FRINTZ と、FRINTA、FRINTX と FRINTI
    form(0x1e24_4000, 0x0041_8000, &[Rd, Rn]),
    form(0x1e26_4000, 0x0040_0000, &[Rd, Rn]),
    form(0x1e27_4000, 0x0040_8000, &[Rd, Rn]),
    // FCVT。単精度から、倍精度から、半精度から
    form(0x1e22_c000, 0, &[Rd, Rn]),
    form(0x1e23_c000, 0, &[Rd, Rn]),
    form(0x1e62_4000, 0, &[Rd, Rn]),
    form(0x1e63_c000, 0, &[Rd, Rn]),
    form(0x1ee2_4000, 0, &[Rd, Rn]),
    form(0x1ee2_c000, 0, &[Rd, Rn]),
    // FMADD、FMSUB、FNMADD、FNMSUB
    form(0x1f00_0000, 0x0060_8000, &[Rd, Rn, Rm, Ra]),
    // FCMP、FCMPE と、0.0 との比較、FCCMP、FCCMPE、FCSEL
    form(0x1e20_2000, 0x0040_0010, &[Rn, Rm]),
    form(0x1e20_2008, 0x0040_0010, &[Rn]),
    form(0x1e20_0400, 0x0040_f01f, &[Rn, Rm]),
    form(0x1e20_0c00, 0x0040_f000, &[Rd, Rn, Rm]),
    // FMOV の即値と、汎用レジスタとの間
    form(0x1e20_1000, 0x005f_e000, &[Rd]),
    form(0x1e26_0000, 0x0001_0000, &[Rd, Rn]),
    form(0x9e66_0000, 0x0001_0000, &[Rd, Rn]),
    form(0x9eae_0000, 0x0001_0000, &[Rd, Rn]),
    // FCVTNS、FCVTPS、FCVTMS、FCVTZS と、FCVTAS。符号なしも
    form(0x1e20_0000, 0x8059_0000, &[Rd, Rn]),
    form(0x1e24_0000, 0x8041_0000, &[Rd, Rn]),
    // SCVTF、UCVTF
    form(0x1e22_0000, 0x8041_0000, &[Rd, Rn]),
    // 小数部のビット数がある、SCVTF と FCVTZS。32 ビットは 32 まで
    form(0x1e02_8000, 0x0041_7c00, &[Rd, Rn]),
    form(0x9e02_0000, 0x0041_fc00, &[Rd, Rn]),
    form(0x1e18_8000, 0x0041_7c00, &[Rd, Rn]),
    form(0x9e18_0000, 0x0041_fc00, &[Rd, Rn]),
    // 整数も V レジスタに置く、同じ変換
    form(0x5e21_a800, 0x20c0_1000, &[Rd, Rn]),
    form(0x5e21_c800, 0x2040_0000, &[Rd, Rn]),
    form(0x5e21_d800, 0x2040_0000, &[Rd, Rn]),
    // FJCVTZS
    form(0x1e7e_0000, 0, &[Rd, Rn]),
    // FPCR と FPSR を読む
    form(0xd53b_4400, 0x0000_0020, &[Rd]),
];

/// ベクトルの移動、並べ替え、論理演算。Rd と Rn は、命令によって汎用レジスタか V レジスタになる
pub const VECTORS: &[Form] = &[
    // AND、BIC、ORR、ORN、EOR、BSL、BIT、BIF
    form(0x0e20_1c00, 0x60c0_0000, &[Rd, Rn, Rm]),
    // MOVI、MVNI、ORR と BIC の即値、FMOV。cmode と Q の組に、使えない物がある
    form(0x0f00_0400, 0x6007_73e0, &[Rd]),
    form(0x0f00_8400, 0x6007_63e0, &[Rd]),
    form(0x0f00_9400, 0x6007_23e0, &[Rd]),
    form(0x0f00_d400, 0x6007_03e0, &[Rd]),
    form(0x0f00_f400, 0x4007_03e0, &[Rd]),
    form(0x6f00_f400, 0x0007_03e0, &[Rd]),
    // DUP。要素から (ビット 11 が 0) と、汎用レジスタから
    form(0x0e01_0400, 0x401e_0800, &[Rd, Rn]),
    form(0x0e02_0400, 0x401c_0800, &[Rd, Rn]),
    form(0x0e04_0400, 0x4018_0800, &[Rd, Rn]),
    form(0x4e08_0400, 0x0010_0800, &[Rd, Rn]),
    // スカラーの DUP
    form(0x5e01_0400, 0x001e_0000, &[Rd, Rn]),
    form(0x5e02_0400, 0x001c_0000, &[Rd, Rn]),
    form(0x5e04_0400, 0x0018_0000, &[Rd, Rn]),
    form(0x5e08_0400, 0x0010_0000, &[Rd, Rn]),
    // INS。汎用レジスタから、要素から
    form(0x4e01_1c00, 0x001e_0000, &[Rd, Rn]),
    form(0x4e02_1c00, 0x001c_0000, &[Rd, Rn]),
    form(0x4e04_1c00, 0x0018_0000, &[Rd, Rn]),
    form(0x4e08_1c00, 0x0010_0000, &[Rd, Rn]),
    form(0x6e01_0400, 0x001e_7800, &[Rd, Rn]),
    form(0x6e02_0400, 0x001c_7800, &[Rd, Rn]),
    form(0x6e04_0400, 0x0018_7800, &[Rd, Rn]),
    form(0x6e08_0400, 0x0010_7800, &[Rd, Rn]),
    // UMOV、SMOV
    form(0x0e01_3c00, 0x001e_0000, &[Rd, Rn]),
    form(0x0e02_3c00, 0x001c_0000, &[Rd, Rn]),
    form(0x0e04_3c00, 0x0018_0000, &[Rd, Rn]),
    form(0x4e08_3c00, 0x0010_0000, &[Rd, Rn]),
    form(0x0e01_2c00, 0x401e_0000, &[Rd, Rn]),
    form(0x0e02_2c00, 0x401c_0000, &[Rd, Rn]),
    form(0x4e04_2c00, 0x0018_0000, &[Rd, Rn]),
    // UZP と ZIP、TRN。8 バイトの要素は Q が 1 のときだけ
    form(0x0e00_1800, 0x4040_6000, &[Rd, Rn, Rm]),
    form(0x0e80_1800, 0x0000_6000, &[Rd, Rn, Rm]),
    form(0x4e80_1800, 0x0040_6000, &[Rd, Rn, Rm]),
    form(0x0e00_2800, 0x4040_4000, &[Rd, Rn, Rm]),
    form(0x0e80_2800, 0x0000_4000, &[Rd, Rn, Rm]),
    form(0x4e80_2800, 0x0040_4000, &[Rd, Rn, Rm]),
    // EXT、TBL と TBX
    form(0x2e00_0000, 0x0000_3800, &[Rd, Rn, Rm]),
    form(0x6e00_0000, 0x0000_7800, &[Rd, Rn, Rm]),
    form(0x0e00_0000, 0x4000_7000, &[Rd, Rn, Rm]),
    // REV64、REV32、REV16、NOT と RBIT
    form(0x0e20_0800, 0x4040_0000, &[Rd, Rn]),
    form(0x0ea0_0800, 0x4000_0000, &[Rd, Rn]),
    form(0x2e20_0800, 0x4040_0000, &[Rd, Rn]),
    form(0x0e20_1800, 0x4000_0000, &[Rd, Rn]),
    form(0x2e20_5800, 0x4040_0000, &[Rd, Rn]),
];

/// ベクトルの整数の計算。SDOT と UDOT の他は、どの CPU にもある
pub static ARITHMETIC: LazyLock<Vec<Form>> = LazyLock::new(|| {
    const Q: u32 = 1 << 30;
    const U: u32 = 1 << 29;
    /// Q の位置も 1 になる
    const SCALAR: u32 = 0x5000_0000;
    const PAIR: &[Field] = &[Rd, Rn];
    const THREE: &[Field] = &[Rd, Rn, Rm];
    let mut forms = Vec::new();
    // `sizes` の要素の大きさごとに 1 行。8 バイトの要素は、Q が 1 のときだけ
    let mut add = |bits: u32, free: u32, sizes: &[u32], registers| {
        for &size in sizes {
            let (one, free) = if size == 3 { (Q, free & !Q) } else { (0, free) };
            forms.push(form(bits | one | size << 22, free, registers));
        }
    };

    // SQADD と SQSUB、CMGT と CMGE、SSHL など、ADD と CMTST。U が 1 の、符号なしや別の演算も
    for (op, free) in [(1, 4), (6, 1), (8, 3), (16, 1)] {
        let bits = 0x0e20_0400 | op << 11;
        add(bits, Q | U | free << 11, &[0, 1, 2, 3], THREE);
        let sizes: &[_] = if op == 1 { &[0, 1, 2, 3] } else { &[3] };
        add(bits | SCALAR, U | free << 11, sizes, THREE);
    }
    add(0x5e20_4c00, U | 0x1000, &[0, 1, 2, 3], THREE); // スカラーの SQSHL と SQRSHL
    // SHADD と SRHADD、SHSUB、SMAX と SMIN、SABD と SABA、MLA、SMAXP と SMINP
    for (op, free) in [(0, 2), (4, 0), (12, 1), (14, 1), (18, 0), (20, 1)] {
        let bits = 0x0e20_0400 | op << 11;
        add(bits, Q | U | free << 11, &[0, 1, 2], THREE);
    }
    add(0x0e20_9c00, Q, &[0, 1, 2], THREE); // MUL
    add(0x2e20_9c00, Q, &[0], THREE); // PMUL
    add(0x0e20_b400, Q | U, &[1, 2], THREE); // SQDMULH
    add(0x5e20_b400, U, &[1, 2], THREE);
    add(0x0e20_bc00, Q, &[0, 1, 2, 3], THREE); // ADDP

    // SUQADD、SQABS と SQNEG、0 との比較 (CMLT は U が 0 だけ)、ABS と NEG
    for (op, free) in [(3, U), (7, U), (8, U), (9, U), (10, 0), (11, U)] {
        let bits = 0x0e20_0800 | op << 12;
        add(bits, Q | free, &[0, 1, 2, 3], PAIR);
        let sizes: &[_] = if op < 8 { &[0, 1, 2, 3] } else { &[3] };
        add(bits | SCALAR, free, sizes, PAIR);
    }
    // SADDLP と SADALP、CLS と CLZ、XTN と SQXTUN、SQXTN
    for (op, free) in [(2, 4), (4, 0), (18, 0), (20, 0)] {
        let bits = 0x0e20_0800 | op << 12;
        add(bits, Q | U | free << 12, &[0, 1, 2], PAIR);
    }
    add(0x0e20_5800, Q, &[0], PAIR); // CNT
    add(0x2e21_3800, Q, &[0, 1, 2], PAIR); // SHLL
    add(0x7e21_2800, 0, &[0, 1, 2], PAIR); // スカラーの SQXTUN、SQXTN
    add(0x5e21_4800, U, &[0, 1, 2], PAIR);
    // SADDLV、SMAXV、SMINV、ADDV
    for (op, free) in [(3, U), (10, U), (26, U), (27, 0)] {
        let bits = 0x0e30_0800 | op << 12;
        add(bits, Q | free, &[0, 1], PAIR);
        add(bits | Q, free, &[2], PAIR);
    }
    add(0x5e31_b800, 0, &[3], PAIR); // スカラーの ADDP

    // SADDL、SADDW、SSUBL、SSUBW、ADDHN、SABAL、SUBHN、SABDL と、SMLAL と SMLSL、SMULL
    for (op, free) in [(0, 7), (8, 2), (12, 0)] {
        let bits = 0x0e20_0000 | op << 12;
        add(bits, Q | U | free << 12, &[0, 1, 2], THREE);
    }
    // SQDMLAL と SQDMLSL、SQDMULL
    for (op, free) in [(9, 2), (13, 0)] {
        let bits = 0x0e20_0000 | op << 12;
        add(bits, Q | free << 12, &[1, 2], THREE);
        add(bits | SCALAR, free << 12, &[1, 2], THREE);
    }
    add(0x0e20_e000, Q, &[0], THREE); // PMULL

    // MLA と MLS、SMLAL と SMLSL、MUL、SMULL の、要素を指定する形。M の位置は Rm の一番上のビット
    const PLACE: u32 = 0x0020_0800;
    for (op, one, free) in [(0, U, 4 << 12), (2, 0, U | 4 << 12), (8, 0, 0), (10, 0, U)] {
        let bits = 0x0f00_0000 | one | op << 12;
        add(bits, Q | PLACE | free, &[1, 2], THREE);
    }
    // SQDMLAL と SQDMLSL、SQDMULL、SQDMULH と SQRDMULH
    for (op, free) in [(3, 4), (11, 0), (12, 1)] {
        let bits = 0x0f00_0000 | op << 12;
        add(bits, Q | PLACE | free << 12, &[1, 2], THREE);
        add(bits | SCALAR, PLACE | free << 12, &[1, 2], THREE);
    }
    // SDOT と UDOT
    add(0x0e00_9400, Q | U, &[2], THREE);
    add(0x0f00_e000, Q | U | PLACE, &[2], THREE);

    // 即値のシフト。一番上の 1 のビットが、要素の大きさになる
    let mut add = |bits: u32, free: u32, sizes: &[u32]| {
        for &size in sizes {
            let (one, free) = if size == 3 { (Q, free & !Q) } else { (0, free) };
            let width = 8 << size;
            let free = free | (width - 1) << 16;
            forms.push(form(bits | one | width << 16, free, PAIR));
        }
    };
    // SSHR、SSRA、SRSHR、SRSRA と、SRI、SHL と SLI、SQSHLU、SQSHL
    for (op, one, free) in [
        (0, 0, U | 6 << 11),
        (8, U, 0),
        (10, 0, U),
        (12, U, 0),
        (14, 0, U),
    ] {
        let bits = 0x0f00_0400 | one | op << 11;
        add(bits, Q | free, &[0, 1, 2, 3]);
        let sizes: &[_] = if op >= 12 { &[0, 1, 2, 3] } else { &[3] };
        add(bits | SCALAR, free, sizes);
    }
    // SHRN と RSHRN、SQSHRN など。スカラーでは飽和する物だけ
    add(0x0f00_8400, Q | U | 0x1800, &[0, 1, 2]);
    add(0x7f00_8400, 0x0800, &[0, 1, 2]);
    add(0x5f00_9400, U | 0x0800, &[0, 1, 2]);
    add(0x0f00_a400, Q | U, &[0, 1, 2]); // SSHLL
    forms
});

/// ベクトルの浮動小数点の計算と、そのスカラーの形。要素は単精度か倍精度
pub static FLOAT_VECTORS: LazyLock<Vec<Form>> = LazyLock::new(|| {
    const Q: u32 = 1 << 30;
    const U: u32 = 1 << 29;
    /// 要素の大きさの上位のビット。ここでは、別の演算になる
    const A: u32 = 1 << 23;
    const DOUBLE: u32 = 1 << 22;
    /// Q の位置も 1 になる
    const SCALAR: u32 = 0x5000_0000;
    const PAIR: &[Field] = &[Rd, Rn];
    const THREE: &[Field] = &[Rd, Rn, Rm];
    let mut forms = Vec::new();
    // 単精度と、128 ビットだけの倍精度。`scalar` があれば、その自由なビットで、スカラーの形も
    let mut add = |bits: u32, free: u32, scalar: Option<u32>, registers| {
        forms.push(form(bits, free | Q, registers));
        forms.push(form(bits | Q | DOUBLE, free, registers));
        if let Some(free) = scalar {
            forms.push(form(bits | SCALAR, free | DOUBLE, registers));
        }
    };

    // FMAXNM、FMINNM、FMAXNMP、FMINNMP と、FMAX など。FMLA と FMLS
    add(0x0e20_c400, U | A, None, THREE);
    add(0x0e20_f400, U | A, None, THREE);
    add(0x0e20_cc00, A, None, THREE);
    // FADD、FSUB、FADDP、FABD、FMULX、FMUL、FDIV、FRECPS、FRSQRTS
    add(0x0e20_d400, A, None, THREE);
    add(0x2e20_d400, 0, None, THREE);
    add(0x2ea0_d400, 0, Some(0), THREE);
    add(0x0e20_dc00, 0, Some(0), THREE);
    add(0x2e20_dc00, 0, None, THREE);
    add(0x2e20_fc00, 0, None, THREE);
    add(0x0e20_fc00, A, Some(A), THREE);
    // FCMEQ、FCMGE と FCMGT、FACGE と FACGT
    add(0x0e20_e400, 0, Some(0), THREE);
    add(0x2e20_e400, A, Some(A), THREE);
    add(0x2e20_ec00, A, Some(A), THREE);

    // 0 との比較 (FCMLT は U が 0 だけ)、FABS、FNEG、FSQRT
    add(0x0ea0_c800, U | 0x1000, Some(U | 0x1000), PAIR);
    add(0x0ea0_e800, 0, Some(0), PAIR);
    add(0x0ea0_f800, U, None, PAIR);
    add(0x2ea1_f800, 0, None, PAIR);
    // FRINTN、FRINTP、FRINTM、FRINTZ と、FRINTA、FRINTX と FRINTI
    add(0x0e21_8800, A | 0x1000, None, PAIR);
    add(0x2e21_8800, 0, None, PAIR);
    add(0x2e21_9800, A, None, PAIR);
    // FCVTNS、FCVTPS、FCVTMS、FCVTZS と、FCVTAS、SCVTF。符号なしも。スカラーの形は FLOATS にある
    add(0x0e21_a800, U | A | 0x1000, None, PAIR);
    add(0x0e21_c800, U, None, PAIR);
    add(0x0e21_d800, U, None, PAIR);

    // 要素を指定する FMLA と FMLS、FMUL、FMULX。倍精度では、L が 0
    const HIGH: u32 = 1 << 11;
    for (bits, free) in [(0x0f80_1000, 0x4000), (0x0f80_9000, U)] {
        forms.push(form(bits, free | Q | HIGH | 1 << 21, THREE));
        forms.push(form(bits | Q | DOUBLE, free | HIGH, THREE));
        forms.push(form(bits | SCALAR, free | HIGH | 1 << 21, THREE));
        forms.push(form(bits | SCALAR | DOUBLE, free | HIGH, THREE));
    }
    // FMAXNMV と FMINNMV、FMAXV と FMINV。スカラーの FMAXNMP など、FADDP
    forms.push(form(0x6e30_c800, A, PAIR));
    forms.push(form(0x6e30_f800, A, PAIR));
    forms.push(form(0x7e30_c800, A | DOUBLE, PAIR));
    forms.push(form(0x7e30_f800, A | DOUBLE, PAIR));
    forms.push(form(0x7e30_d800, DOUBLE, PAIR));
    // FCVTN と FCVTL。半精度も
    forms.push(form(0x0e21_6800, Q | DOUBLE | 0x1000, PAIR));
    // 小数部のビット数がある、SCVTF と FCVTZS
    for (bits, free) in [(0x0f20_0000, 0x1f << 16), (0x4f40_0000, 0x3f << 16)] {
        for op in [0xe400, 0xfc00] {
            let vector = if bits & Q == 0 { Q } else { 0 };
            forms.push(form(bits | op, free | U | vector, PAIR));
            forms.push(form(bits | op | SCALAR, free | U, PAIR));
        }
    }
    forms
});

/// 暗号の拡張
pub const CRYPTO: &[Form] = &[
    // AESE、AESD、AESMC、AESIMC
    form(0x4e28_4800, 0x0000_3000, &[Rd, Rn]),
    // PMULL と PMULL2
    form(0x0ee0_e000, 0x4000_0000, &[Rd, Rn, Rm]),
    // SHA1C と SHA1P、SHA1M、SHA1SU0、SHA1H と SHA1SU1
    form(0x5e00_0000, 0x0000_1000, &[Rd, Rn, Rm]),
    form(0x5e00_2000, 0x0000_1000, &[Rd, Rn, Rm]),
    form(0x5e28_0800, 0x0000_1000, &[Rd, Rn]),
    // SHA256H と SHA256H2、SHA256SU1、SHA256SU0
    form(0x5e00_4000, 0x0000_1000, &[Rd, Rn, Rm]),
    form(0x5e00_6000, 0, &[Rd, Rn, Rm]),
    form(0x5e28_2800, 0, &[Rd, Rn]),
    // SHA512H と SHA512H2、SHA512SU1 と RAX1、SHA512SU0
    form(0xce60_8000, 0x0000_0400, &[Rd, Rn, Rm]),
    form(0xce60_8800, 0x0000_0400, &[Rd, Rn, Rm]),
    form(0xcec0_8000, 0, &[Rd, Rn]),
    // EOR3 と BCAX、XAR
    form(0xce00_0000, 0x0020_0000, &[Rd, Rn, Rm, Ra]),
    form(0xce80_0000, 0x0000_fc00, &[Rd, Rn, Rm]),
];

/// [`FLOAT_VECTORS`] の番号と語
pub fn any_float_vector_word(random: &mut Random) -> (Option<usize>, u32) {
    any_of(&FLOAT_VECTORS, random)
}

/// [`CRYPTO`] の番号と語
pub fn any_crypto_word(random: &mut Random) -> (Option<usize>, u32) {
    any_of(CRYPTO, random)
}

/// 1 命令ずつ確かめるための、[`VECTORS`] の番号と語
pub fn any_vector_word(random: &mut Random) -> (Option<usize>, u32) {
    any_of(VECTORS, random)
}

/// [`ARITHMETIC`] の番号と語
pub fn any_arithmetic_word(random: &mut Random) -> (Option<usize>, u32) {
    any_of(&ARITHMETIC, random)
}

fn any_of(table: &[Form], random: &mut Random) -> (Option<usize>, u32) {
    let number = random.below(table.len() as u32) as usize;
    let same = (random.below(4) == 0).then(|| random.register());
    let word = table[number].fill(random, |random, _| {
        same.unwrap_or_else(|| random.register())
    });
    (Some(number), word)
}

/// V レジスタの 64 ビット。半分は、TBL の番号になる小さいバイトを並べる
pub fn vector_value(random: &mut Random) -> u64 {
    let value = random.next();
    match random.below(4) {
        0 => value & 0x1f1f_1f1f_1f1f_1f1f,
        1 => value & 0x7f7f_7f7f_7f7f_7f7f,
        _ => value,
    }
}

/// 整数の計算に使う 64 ビット。どれかの要素の大きさで見て、範囲の端の値や、シフトの量の端が並ぶ
pub fn lanes_value(random: &mut Random) -> u64 {
    if random.below(4) == 0 {
        return random.next();
    }
    let bits = 8 << random.below(4);
    let sign = 1 << (bits - 1);
    let mut value = 0;
    for at in (0..64).step_by(bits) {
        let near = u64::from(random.below(5)).wrapping_sub(2);
        let lane = match random.below(6) {
            0 => near,
            1 => sign ^ near,
            2 => 1 << random.below(bits as u32),
            // 左右のシフトの量。要素のビット数の辺りも
            3 => (u64::from(random.below(3)) * bits as u64).wrapping_add(near),
            4 => (bits as u64).wrapping_neg().wrapping_add(near),
            _ => random.next(),
        };
        value |= (lane & u64::MAX >> (64 - bits)) << at;
    }
    value
}

/// [`FLOATS`] の中の、倍精度から半精度への FCVT の番号
pub const DOUBLE_TO_HALF: usize = 9;

/// FPCR と FPSR に書く。[`integer`] と同じ記録の仕方では、続く CHECK の結果が変わるため、1 命令ずつの確認にだけ使う
const FLOAT_CONTROL: &[Form] = &[form(0xd51b_4400, 0x0000_0020, &[Rt])];

/// 1 命令ずつ確かめるための、浮動小数点の語と、[`FLOATS`] の中の番号。
///
/// 番号のない物は、浮動小数点とベクトルの符号から何でも選ぶ。違法な命令や、変換しない命令を取り違えれば見つかる
pub fn any_float_word(random: &mut Random) -> (Option<usize>, u32) {
    if random.below(4) == 0 {
        // 半分は、スカラーの符号に近い物にする
        let scalar = if random.below(2) == 0 { 0x1000_0000 } else { 0 };
        return (
            None,
            random.next() as u32 & 0xf1ff_ffff | 0x0e00_0000 | scalar,
        );
    }
    let number = random.below(FLOATS.len() as u32 + FLOAT_CONTROL.len() as u32) as usize;
    let form = FLOATS.iter().chain(FLOAT_CONTROL).nth(number).unwrap();
    let same = (random.below(4) == 0).then(|| random.register());
    let word = form.fill(random, |random, _| {
        same.unwrap_or_else(|| random.register())
    });
    ((number < FLOATS.len()).then_some(number), word)
}

/// FPCR の値。丸めの 4 つを同じだけ、FZ、DN、AHP は少なめにする
pub fn float_control(random: &mut Random) -> u32 {
    let rounding = random.below(4) << 22;
    let special = if random.below(4) == 0 {
        random.below(8) << 24
    } else {
        0
    };
    rounding | special
}

/// V レジスタの下位 64 ビット。倍精度、単精度、半精度のどれかの、結果が変わりやすい値を多くする
pub fn float_value(random: &mut Random) -> u64 {
    let (exponent, fraction) = [(11, 52), (8, 23), (5, 10)][random.below(5) as usize % 3];
    let value = special_float(random, exponent, fraction);
    // 残りの上位は、読まれない
    let used = 1 + exponent + fraction;
    if used == 64 {
        value
    } else {
        value | random.next() << used
    }
}

/// 指数と仮数がこのビット数の値。残りの上位は 0 にする
fn special_float(random: &mut Random, exponent: u32, fraction: u32) -> u64 {
    let bias = (1 << (exponent - 1)) - 1;
    let most = 2 * bias + 1;
    let power: i64 = match random.below(12) {
        // 0 と非正規化数、NaN と無限大、正規化数の両端
        0 => 0,
        1 => most,
        2 => [1, 2, most - 1][random.below(3) as usize],
        // 積や商が、非正規化数との境になる
        3 => bias / 2 + i64::from(random.below(4)),
        // 整数や小数部のある整数の範囲の端
        4 => bias + [30, 31, 32, 52, 53, 62, 63, 64][random.below(8) as usize],
        // 他の精度の範囲の端
        5 => bias - [14, 15, 24, 25, 126, 127, 149, 150][random.below(8) as usize],
        6 => bias + [15, 16, 127, 128][random.below(4) as usize],
        7 | 8 => i64::from(random.below(most as u32 + 1)),
        _ => bias - 2 + i64::from(random.below(12)),
    }
    .clamp(0, most);
    let all = (1_u64 << fraction) - 1;
    let bit = 1 << random.below(fraction);
    let low = match random.below(8) {
        0 | 1 => 0,
        2 => 1,
        3 => all,
        4 => bit,
        // 丸めの、ちょうど中間と、その隣
        5 => (random.next() & all & !(2 * bit - 1)) | bit,
        6 => (random.next() & all & !(2 * bit - 1)) | (bit - 1),
        _ => random.next() & all,
    };
    let sign = u64::from(random.below(2));
    sign << (exponent + fraction) | (power as u64) << fraction | low
}

/// 浮動小数点のベクトルの 64 ビット。要素のどれか 1 つでも特別な値なら kwemu に任せるため、`calm` なら、どの要素も
/// 普通の値にする。`signs` は、負の値も入れるか
pub fn float_lanes(random: &mut Random, calm: bool, signs: bool) -> u64 {
    let (exponent, fraction) = [(11, 52), (8, 23), (8, 23), (5, 10)][random.below(4) as usize];
    let bits = 1 + exponent + fraction;
    let mut value = 0;
    for at in (0..64).step_by(bits as usize) {
        let lane = if calm {
            let bias = (1_u64 << (exponent - 1)) - 1;
            let sign = u64::from(signs) & random.next();
            // 0.125 以上 512 未満
            let power = bias - 3 + u64::from(random.below(12));
            // 整数や、丸めが要らない値も入れる
            let low = random.next() >> (64 - fraction) & (u64::MAX << random.below(fraction));
            sign << (exponent + fraction) | power << fraction | low
        } else {
            special_float(random, exponent, fraction)
        };
        value |= lane << at;
    }
    value
}

/// 浮動小数点に変える整数。丸めが要る値を多くする
pub fn float_integer(random: &mut Random) -> u64 {
    let value = random.value();
    match random.below(3) {
        0 => value,
        1 => value >> random.below(64),
        _ => (1_u64 << random.below(64))
            .wrapping_add(value % 5)
            .wrapping_sub(2),
    }
}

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

/// 読み書きの 1 命令。最初のバイトの番地は、`base` の値 (なければ pc) + `offset` + 拡張した `index` の値
pub struct MemoryWord {
    pub word: u32,
    /// 31 は SP。リテラルなら None
    pub base: Option<u32>,
    pub offset: i64,
    pub index: Option<Index>,
    pub bytes: u64,
    pub store: bool,
    /// 番地が `bytes` に揃っていなければ、揃っていない事を知らせる出来事になる
    pub aligned: bool,
    /// STXR など。モニタが合うときだけ書く
    pub conditional: bool,
    /// DC ZVA。番地の下位 6 ビットを使わない
    pub zero: bool,
    /// 書き戻すレジスタに読み込む。結果が決まっていないため、変換しない
    pub overlaps: bool,
    /// LD1 や ST4 など
    pub structure: bool,
}

pub struct Index {
    pub register: u32,
    option: u32,
    amount: u32,
}

impl MemoryWord {
    /// 最初のバイトが `target` になる、`base` の値
    pub fn base_for(&self, target: u64, index: u64) -> u64 {
        let index = self.index.as_ref().map_or(0, |by| {
            let extended = match by.option {
                2 => u64::from(index as u32),
                6 => index as i32 as u64,
                _ => index,
            };
            extended << by.amount
        });
        target.wrapping_sub(index).wrapping_sub(self.offset as u64)
    }
}

/// 使うレジスタの分け方。`data` が `bases` と重なれば、番地と値が同じ物も作る
pub struct Registers<'a> {
    pub bases: &'a [u32],
    pub indexes: &'a [u32],
    pub data: &'a [u32],
}

/// 整数とベクトルの読み書きと、構造体の読み書き、排他アクセス、LSE のアトミックの、どれか。`near` なら即値を小さくする。
///
/// 組の読み込みで 2 つが同じ物は、結果が決まっていないため作らない
pub fn memory_word(random: &mut Random, registers: &Registers, near: bool) -> MemoryWord {
    let pick = |random: &mut Random, from: &[u32]| from[random.below(from.len() as u32) as usize];
    let base = pick(random, registers.bases);
    let vector = random.below(3) == 0;
    let first = random.below(registers.data.len() as u32) as usize;
    let second =
        (first + 1 + random.below(registers.data.len() as u32 - 1) as usize) % registers.data.len();
    let (rt, rt2) = if vector {
        let first = random.below(32);
        (first, (first + 1 + random.below(31)) % 32)
    } else {
        (registers.data[first], registers.data[second])
    };
    let mut result = MemoryWord {
        word: 0,
        base: Some(base),
        offset: 0,
        index: None,
        bytes: 0,
        store: false,
        aligned: false,
        conditional: false,
        zero: false,
        overlaps: false,
        structure: false,
    };
    let v = u32::from(vector) << 26;
    // 符号付きの即値。`near` なら -8〜7
    let signed = |random: &mut Random, bits: u32| {
        let bits = if near { 4 } else { bits };
        random.below(1 << bits) as i32 - (1 << (bits - 1))
    };
    let kind = random.below(31);
    match kind {
        // LDP、STP、LDPSW、LDNP、STNP。前後の更新も
        0..6 => {
            let store = random.below(2) == 0;
            let opc = random.below(if vector || !store { 3 } else { 2 });
            let opc = if vector || !store { opc } else { opc * 2 };
            let size = match (vector, opc) {
                (true, _) => 2 + opc,
                (false, 2) => 3,
                (false, _) => 2,
            };
            let sign = !vector && opc == 1;
            let mode = random.below(if sign { 3 } else { 4 }) + u32::from(sign);
            let imm = signed(random, 7);
            result.word = 0x2800_0000 | opc << 30 | v | mode << 23 | u32::from(!store) << 22;
            result.word |= (imm as u32 & 0x7f) << 15 | rt2 << 10 | base << 5 | rt;
            result.offset = if mode == 1 { 0 } else { i64::from(imm) << size };
            result.bytes = 2 << size;
            result.store = store;
            // 番地の 31 は SP で、値の XZR とは重ならない
            let same = base != 31 && (rt == base || rt2 == base);
            result.overlaps = !store && !vector && matches!(mode, 1 | 3) && same;
        }
        // LDAR、STLR
        6 | 7 => {
            let (size, load) = (random.below(4), random.below(2));
            let rt = registers.data[first];
            result.word = 0x089f_fc00 | size << 30 | load << 22 | base << 5 | rt;
            result.bytes = 1 << size;
            result.store = load == 0;
            result.aligned = true;
        }
        20..25 => {
            atomic_word(random, registers.data, &mut result);
            result.word |= base << 5;
        }
        25..31 => {
            let by = pick(random, registers.indexes);
            let (word, bytes) = structure_word(random, by);
            result.word = word | base << 5;
            result.bytes = bytes;
            result.store = word >> 22 & 1 == 0;
            result.structure = true;
        }
        8 => {
            // 31 は SP ではなく XZR になる
            let base = registers.bases.iter().find(|base| **base != 31).unwrap();
            result.word = 0xd50b_7420 | base;
            (result.base, result.bytes) = (Some(*base), 64);
            (result.store, result.zero) = (true, true);
        }
        // リテラル
        9 => {
            let opc = random.below(3);
            let imm = random.below(64) as i32 - 32;
            result.word = 0x1800_0000 | opc << 30 | v | (imm as u32 & 0x7_ffff) << 5 | rt;
            (result.base, result.offset) = (None, 4 * i64::from(imm));
            result.bytes = match (vector, opc) {
                (true, _) => 4 << opc,
                (false, 1) => 8,
                _ => 4,
            };
        }
        _ => {
            let (size, opc, bytes) = if vector {
                let log = random.below(5);
                let load = random.below(2);
                (log & 3, (log >> 2) << 1 | load, log)
            } else {
                let size = random.below(4);
                let opc = random.below([4, 4, 3, 2][size as usize]);
                (size, opc, size)
            };
            result.word = size << 30 | v | opc << 22 | base << 5 | rt;
            result.bytes = 1 << bytes;
            result.store = opc == 0 || vector && opc == 2;
            match kind {
                10..13 => {
                    let imm = random.below(if near { 4 } else { 1 << 12 });
                    result.word |= 0x3900_0000 | imm << 10;
                    result.offset = i64::from(imm) << bytes;
                }
                13..16 => {
                    let option = [2, 3, 6, 7][random.below(4) as usize];
                    let shift = random.below(2);
                    let register = pick(random, registers.indexes);
                    result.word |= 0x3820_0800 | register << 16 | option << 13 | shift << 12;
                    result.index = Some(Index {
                        register,
                        option,
                        amount: shift * bytes,
                    });
                }
                _ => {
                    let mode = [0, 1, 3][random.below(3) as usize];
                    let imm = signed(random, 9);
                    result.word |= 0x3800_0000 | (imm as u32 & 0x1ff) << 12 | mode << 10;
                    result.offset = if mode == 1 { 0 } else { imm.into() };
                    let same = base != 31 && rt == base;
                    result.overlaps = !result.store && !vector && mode != 0 && same;
                }
            }
        }
    }
    result
}

/// LD1〜LD4、ST1〜ST4、LD1R〜LD4R と、その大きさ。書き戻しは、大きさか `by` の値を足す。
/// 番地のレジスタの欄は 0 のままにする
fn structure_word(random: &mut Random, by: u32) -> (u32, u64) {
    let (q, load) = (random.below(2), random.below(2));
    let first = random.below(32);
    let back = match random.below(3) {
        0 => 0,
        1 => 1 << 23 | 31 << 16,
        _ => 1 << 23 | by << 16,
    };
    let word = 0x0c00_0000 | q << 30 | back | load << 22 | first;
    let size = random.below(4);
    if random.below(2) == 0 {
        // 種類と、レジスタの数
        let (kind, count) =
            [(0, 4), (2, 4), (4, 3), (6, 3), (7, 1), (8, 2), (10, 2)][random.below(7) as usize];
        let whole = [2, 6, 7, 10].contains(&kind);
        // 8 バイトの要素を交互に並べる物は、Q が 1 のときだけ
        let q = if size == 3 && !whole { 1 } else { q };
        let word = word | q << 30 | kind << 12 | size << 10;
        return (word, (8 << q) * count);
    }
    let count = random.below(4);
    let word = word | 1 << 24 | (count & 1) << 21 | (count >> 1) << 13;
    let bytes = u64::from(count + 1) << size;
    if random.below(3) == 0 {
        return (word | 1 << 22 | 0xc000 | size << 10, bytes);
    }
    // S と size の欄は、要素の番号になる
    let field = match size {
        0 => random.below(8) << 10,
        1 => 0x4000 | random.below(4) << 11,
        2 => 0x8000 | random.below(2) << 12,
        _ => 0x8400,
    };
    (word | field, bytes)
}

/// 排他アクセス、LDADD など、CAS、CASP。番地のレジスタの欄は 0 のままにする
fn atomic_word(random: &mut Random, data: &[u32], result: &mut MemoryWord) {
    let mut pick = || data[random.below(data.len() as u32) as usize];
    let (rs, rt, rt2) = (pick(), pick(), pick());
    // CASP の組は偶数番から始まる
    let pairs: Vec<_> = (0..32)
        .step_by(2)
        .filter(|first| data.contains(first) && data.contains(&(first + 1)))
        .collect();
    let (size, order) = (random.below(4), random.below(4));
    // LDAXR などの、順序の 2 つのビット
    let (first, second) = (order & 1, order >> 1);
    result.aligned = true;
    result.store = true;
    result.bytes = 1 << size;
    result.word = match random.below(10) {
        // LDXR、STXR と、その組
        kind @ 0..5 => {
            let load = kind < 2;
            let pair = random.below(3) == 0;
            let size = if pair { size | 2 } else { size };
            result.bytes = (1 + u64::from(pair)) << size;
            result.store = !load;
            result.conditional = !load;
            let rs = if load { 31 } else { rs };
            let rt2 = if pair { rt2 } else { 31 };
            size << 30
                | 0x0800_0000
                | u32::from(load) << 22
                | u32::from(pair) << 21
                | rs << 16
                | first << 15
                | rt2 << 10
                | rt
        }
        5 if !pairs.is_empty() => {
            let mut pick = || pairs[random.below(pairs.len() as u32) as usize];
            let (rs, rt) = (pick(), pick());
            result.bytes = 8 << (size & 1);
            (size & 1) << 30 | 0x0820_7c00 | second << 22 | rs << 16 | first << 15 | rt
        }
        5 | 6 => size << 30 | 0x08a0_7c00 | second << 22 | rs << 16 | first << 15 | rt,
        _ => {
            let op = random.below(9);
            size << 30 | 0x3820_0000 | order << 22 | rs << 16 | op << 12 | rt
        }
    };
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

/// [`integer`] と同じ形の、浮動小数点の命令列。
pub fn float(groups: u32) -> String {
    with_vectors("float", FLOATS, groups, Random(0x57), |random| {
        (float_value(random), random.next())
    })
}

/// [`integer`] と同じ形の、ベクトルの移動、並べ替え、論理演算の命令列。
pub fn vector(groups: u32) -> String {
    with_vectors("vector", VECTORS, groups, Random(0x58), |random| {
        (vector_value(random), vector_value(random))
    })
}

/// [`integer`] と同じ形の、ベクトルの整数の計算の命令列。
pub fn arithmetic(groups: u32) -> String {
    with_vectors("arithmetic", &ARITHMETIC, groups, Random(0x59), |random| {
        (lanes_value(random), lanes_value(random))
    })
}

/// [`integer`] と同じ形の、ベクトルの浮動小数点の命令列。
pub fn float_vector(groups: u32) -> String {
    let random = Random(0x60);
    with_vectors("float-vector", &FLOAT_VECTORS, groups, random, |random| {
        let calm = random.below(4) > 0;
        [(); 2].map(|()| float_lanes(random, calm, true)).into()
    })
}

/// [`integer`] と同じ形の、暗号の命令列。
pub fn crypto(groups: u32) -> String {
    with_vectors("crypto", CRYPTO, groups, Random(0x61), |random| {
        (random.next(), random.next())
    })
}

/// 1 組の前に FPCR と V レジスタも置く。V レジスタの値は `value` で決める
fn with_vectors(
    name: &str,
    table: &[Form],
    groups: u32,
    mut random: Random,
    value: fn(&mut Random) -> (u64, u64),
) -> String {
    let mut text = String::new();
    assert!((groups * LENGTH / 2) as usize >= table.len());
    let mut forms = table.iter().cycle();
    for group in 0..groups {
        text += "\tadr\tx30, 8f\n\tldr\tx28, [x30, #672]\n\tmsr\tfpcr, x28\n";
        for i in (0..28).step_by(2) {
            let next = i + 1;
            writeln!(text, "\tldp\tx{i}, x{next}, [x30, #{}]", i * 8).unwrap();
            writeln!(text, "\tldp\tq{i}, q{next}, [x30, #{}]", 224 + i * 16).unwrap();
        }
        for i in 0..LENGTH {
            let form = if i % 2 == 0 {
                forms.next().unwrap()
            } else {
                &table[random.below(table.len() as u32) as usize]
            };
            let word = form.word(&mut random, FIRST_RD + i);
            writeln!(text, "\t.inst\t{word:#010x}").unwrap();
        }
        // 番地の計算のために、16 バイトに揃える
        write!(
            text,
            "\tCHECK\t\"{name}-{group}\"\n\tmsr\tfpcr, xzr\n\tb\t9f\n\t.balign 16\n8:\n"
        )
        .unwrap();
        for _ in 0..28 {
            writeln!(text, "\t.quad\t{:#x}", float_integer(&mut random)).unwrap();
        }
        for _ in 0..28 {
            let (low, high) = value(&mut random);
            writeln!(text, "\t.quad\t{low:#x}, {high:#x}").unwrap();
        }
        writeln!(text, "\t.quad\t{:#x}\n9:", float_control(&mut random)).unwrap();
    }
    text
}

impl Form {
    /// どの組み合わせでも変わらないビット
    pub fn bits(&self) -> u32 {
        self.bits
    }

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

    /// 番地に使うレジスタ。31 は SP
    pub fn pointer(&mut self) -> u32 {
        self.register()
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
