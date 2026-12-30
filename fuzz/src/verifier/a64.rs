//! aarch64 の解釈器。検証器が使うゲストの命令の解読 (`decode.rs`) を使わず、Arm の説明書の符号の表から、語のまま動かす。
//! テストで、実際の CPU と比べる。
//!
//! 浮動小数点やベクトルの計算の結果は、読んだ値から決まる別の値にする。理由は [`super::x86`] と同じ。

use sandbox_jit::fuzzing::verifier::{Stub, Translation, home};

use super::world::{End, Outcome, Tag, Visible, World, blend, mask, mix};

/// 共通コードに渡す理由と、番地か番号
const REASON: usize = 16;
const ARGUMENT: usize = 17;
/// OS のために空けてある
const PLATFORM: usize = 18;
const STATE: usize = 25;
/// 命令数の残り
const BUDGET: usize = 26;
/// ホストの V レジスタは、これより前だけを使う。V8〜V15 は、呼び出し側のために残す
const VECTORS: usize = 8;

/// DSB SY と ISB
const BARRIER: [u32; 2] = [0xd503_3f9f, 0xd503_3fdf];

/// ホストの CPU にあるとは限らない拡張の番号 (`KW_ISA_*`)
const AES: u32 = 0;
const PMULL: u32 = 1;
const SHA1: u32 = 2;
const SHA2: u32 = 3;
const CRC32: u32 = 4;
const SHA512: u32 = 6;
const SHA3: u32 = 7;
const JSCVT: u32 = 8;
const DOTPROD: u32 = 9;

/// 汎用レジスタだけの計算
#[derive(Clone, Copy, Debug, PartialEq)]
enum Integer {
    AddImmediate,
    AddShifted,
    AddExtended,
    LogicImmediate,
    LogicShifted,
    MoveWide,
    Bitfield,
    Extract,
    AddCarry,
    CompareIf,
    Select,
    /// RBIT、REV、CLZ など
    Unary,
    Divide,
    ShiftBy,
    Crc32,
    MultiplyAdd,
    MultiplyLong,
    MultiplyHigh,
    CodeAddress,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Memory {
    /// 0〜4095 個分の距離
    Scaled,
    /// 符号付き 9 ビットの距離
    Unscaled,
    Indexed,
    Pair,
    Structures,
    OneStructure,
}

/// V レジスタの計算の形。どのレジスタを読むか。Rd の前の値も読む物は、[`refine`] が決める
#[derive(Clone, Copy, Debug, PartialEq)]
enum Vector {
    /// Rn だけ
    One,
    /// Rn と Rm
    Two,
    /// Rn、Rm、Ra
    Three,
    /// Rn の要素と、番号の範囲が大きさで変わる Rm の要素
    ByElement,
    /// Rn から続く 1〜4 個と、Rm
    Table,
    FromGeneral,
    ToGeneral,
    /// 比べて、フラグに書く
    Compare,
    /// 今のフラグにより、比べるか、即値をフラグに書く
    CompareIf,
    /// 今のフラグで選ぶ
    Select,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Integer(Integer),
    Memory(Memory),
    Vector(Vector),
    Jump,
    JumpIf,
    CompareJump,
    TestJump,
    JumpRegister,
    ReadFlags,
    ReadStatus,
    WriteFlags,
    Barrier,
}

/// 決まったビット、その位置、意味
type Row = (u32, u32, Kind);

const fn integer(value: u32, mask: u32, kind: Integer) -> Row {
    (value, mask, Kind::Integer(kind))
}

const fn memory(value: u32, mask: u32, kind: Memory) -> Row {
    (value, mask, Kind::Memory(kind))
}

const fn vector(value: u32, mask: u32, kind: Vector) -> Row {
    (value, mask, Kind::Vector(kind))
}

/// 検証器が許す命令の全て。先に合う物を使う。足りなければ対象が失敗し、余れば
/// `the_known_instructions_are_the_allowed_ones` が失敗する
const ROWS: [Row; 72] = [
    integer(0x1100_0000, 0x1f80_0000, Integer::AddImmediate),
    integer(0x1200_0000, 0x1f80_0000, Integer::LogicImmediate),
    integer(0x1280_0000, 0x1f80_0000, Integer::MoveWide),
    integer(0x1300_0000, 0x1f80_0000, Integer::Bitfield),
    integer(0x1380_0000, 0x7fa0_0000, Integer::Extract),
    integer(0x1000_0000, 0x9f00_0000, Integer::CodeAddress),
    integer(0x0b00_0000, 0x1f20_0000, Integer::AddShifted),
    integer(0x0b20_0000, 0x1fe0_0000, Integer::AddExtended),
    integer(0x0a00_0000, 0x1f00_0000, Integer::LogicShifted),
    integer(0x1a00_0000, 0x1fe0_fc00, Integer::AddCarry),
    integer(0x3a40_0000, 0x3fe0_0410, Integer::CompareIf),
    integer(0x1a80_0000, 0x3fe0_0800, Integer::Select),
    integer(0x5ac0_0000, 0x7fff_e000, Integer::Unary),
    integer(0x1ac0_0800, 0x7fe0_f800, Integer::Divide),
    integer(0x1ac0_2000, 0x7fe0_f000, Integer::ShiftBy),
    integer(0x1ac0_4000, 0x7fe0_e000, Integer::Crc32),
    integer(0x1b00_0000, 0x7fe0_0000, Integer::MultiplyAdd),
    integer(0x9b20_0000, 0xff60_0000, Integer::MultiplyLong),
    integer(0x9b40_0000, 0xff60_8000, Integer::MultiplyHigh),
    (0x1400_0000, 0xfc00_0000, Kind::Jump),
    (0x5400_0000, 0xff00_0010, Kind::JumpIf),
    (0x3400_0000, 0x7e00_0000, Kind::CompareJump),
    (0x3600_0000, 0x7e00_0000, Kind::TestJump),
    (0xd61f_0000, 0xffff_fc1f, Kind::JumpRegister),
    (0xd53b_4200, 0xffff_ffe0, Kind::ReadFlags),
    (0xd53b_4420, 0xffff_ffe0, Kind::ReadStatus),
    (0xd51b_4200, 0xffff_ffe0, Kind::WriteFlags),
    (BARRIER[0], u32::MAX, Kind::Barrier),
    (BARRIER[1], u32::MAX, Kind::Barrier),
    memory(0x3900_0000, 0x3b00_0000, Memory::Scaled),
    // LDTR と STTR も、EL0 では同じ
    memory(0x3800_0000, 0x3b20_0400, Memory::Unscaled),
    memory(0x3820_0800, 0x3b20_0c00, Memory::Indexed),
    // LDNP と STNP も同じ
    memory(0x2800_0000, 0x3a80_0000, Memory::Pair),
    memory(0x0c00_0000, 0xbfbf_0000, Memory::Structures),
    memory(0x0d00_0000, 0xbf9f_0000, Memory::OneStructure),
    // スカラーの浮動小数点
    vector(0x1e20_0000, 0x7f20_fc00, Vector::ToGeneral), // FromGeneral も ([`refine`])
    vector(0x1e00_0000, 0x7f20_0000, Vector::ToGeneral), // 固定小数点
    vector(0x1e20_2000, 0xff20_fc07, Vector::Compare),
    vector(0x1e20_4000, 0xff20_7c00, Vector::One),
    vector(0x1e20_0400, 0xff20_0c00, Vector::CompareIf),
    vector(0x1e20_0800, 0xff20_0c00, Vector::Two),
    vector(0x1e20_0c00, 0xff20_0c00, Vector::Select),
    vector(0x1f00_0000, 0xff00_0000, Vector::Three),
    // 複製と挿入
    vector(0x0e00_0400, 0xbfe0_fc00, Vector::One),
    vector(0x5e00_0400, 0xffe0_fc00, Vector::One),
    vector(0x0e00_0c00, 0xbfe0_fc00, Vector::FromGeneral),
    vector(0x4e00_1c00, 0xffe0_fc00, Vector::FromGeneral),
    vector(0x0e00_2c00, 0xbfe0_ec00, Vector::ToGeneral), // SMOV と UMOV
    vector(0x6e00_0400, 0xffe0_8400, Vector::One),
    vector(0x0e00_0000, 0xbfe0_8c00, Vector::Table),
    vector(0x0e00_0800, 0xbf20_8c00, Vector::Two), // ZIP、UZP、TRN
    vector(0x2e00_0000, 0xbfe0_8400, Vector::Two), // EXT
    // 暗号。大きな枠より先に見る
    vector(0x4e28_4800, 0xffff_cc00, Vector::One),
    vector(0x5e00_0000, 0xffe0_8c00, Vector::Two),
    vector(0x5e28_0800, 0xffff_cc00, Vector::One),
    vector(0xce60_8000, 0xffe0_f000, Vector::Two),
    vector(0xcec0_8000, 0xffff_fc00, Vector::One),
    vector(0xce00_0000, 0xffc0_8000, Vector::Three),
    vector(0xce80_0000, 0xffe0_0000, Vector::Two),
    // SIMD
    vector(0x0e80_9400, 0x9fe0_fc00, Vector::Two), // SDOT、UDOT
    vector(0x0e20_0400, 0x9f20_0400, Vector::Two), // 同じ大きさの 3 つ
    vector(0x5e20_0400, 0xdf20_0400, Vector::Two),
    vector(0x0e20_0000, 0x9f20_0c00, Vector::Two), // 広げる、狭める
    vector(0x0e20_0800, 0x9f3e_0c00, Vector::One), // 1 つ
    vector(0x5e20_0000, 0xdf20_0c00, Vector::Two),
    vector(0x5e20_0800, 0xdf3e_0c00, Vector::One),
    vector(0x0e30_0800, 0x9f3e_0c00, Vector::One), // 横断
    vector(0x5e30_0800, 0xdf3e_0c00, Vector::One),
    vector(0x0f00_0400, 0x9f80_0400, Vector::One), // 即値のシフト
    vector(0x5f00_0400, 0xdf80_0400, Vector::One),
    vector(0x0f00_0000, 0x9f00_0400, Vector::ByElement),
    vector(0x5f00_0000, 0xdf00_0400, Vector::ByElement),
];

fn bits(word: u32, from: u32, count: u32) -> u32 {
    word >> from & ((1 << count) - 1)
}

/// `from` から始まるレジスタの番号
fn register(word: u32, from: u32) -> usize {
    bits(word, from, 5) as usize
}

/// 符号付きの欄
fn signed(word: u32, from: u32, count: u32) -> i64 {
    i64::from((word << (32 - from - count)) as i32 >> (32 - count))
}

#[derive(Clone, Copy, Debug)]
struct Inst {
    word: u32,
    kind: Kind,
    stub: Option<Stub>,
}

/// V レジスタの命令の、詳しい形
#[derive(Clone, Copy, Debug)]
struct Shape {
    form: Vector,
    /// Rd の前の値も結果に関わる
    keep: bool,
    needs: Option<u32>,
}

/// 大きな枠の行の中の、使われる符号と、Rd を残す物。Arm の説明書の、SIMD と浮動小数点の表から
fn refine(word: u32, form: Vector) -> Option<Shape> {
    let shape = |form, keep| {
        Some(Shape {
            form,
            keep,
            needs: None,
        })
    };
    let needs = |form, keep, needs| {
        Some(Shape {
            form,
            keep,
            needs: Some(needs),
        })
    };
    let u = word >> 29 & 1 == 1;
    let q = word >> 30 & 1 == 1;
    let scalar = word >> 28 & 1 == 1;
    let size = bits(word, 22, 2);
    match word {
        // 汎用レジスタとの変換
        _ if word & 0x7f20_fc00 == 0x1e20_0000 => {
            let (mode, opcode) = (bits(word, 19, 2), bits(word, 16, 3));
            match (mode, opcode) {
                (_, 0 | 1) | (0, 4 | 5) => shape(Vector::ToGeneral, false),
                (0, 2 | 3) => shape(Vector::FromGeneral, false),
                (0 | 1, 6) => shape(Vector::ToGeneral, false),
                (3, 6) => needs(Vector::ToGeneral, false, JSCVT),
                (0, 7) => shape(Vector::FromGeneral, false),
                // 上位の 64 ビットだけを書く
                (1, 7) => shape(Vector::FromGeneral, true),
                _ => None,
            }
        }
        _ if word & 0x7f20_0000 == 0x1e00_0000 => match (bits(word, 19, 2), bits(word, 16, 3)) {
            (0, 2 | 3) => shape(Vector::FromGeneral, false),
            (3, 0 | 1) => shape(Vector::ToGeneral, false),
            _ => None,
        },
        // 他のスカラーの浮動小数点
        _ if word & 0x5e00_0000 == 0x1e00_0000 => shape(form, false),
        // INS
        _ if word & 0xffe0_fc00 == 0x4e00_1c00 || word & 0xffe0_8400 == 0x6e00_0400 => {
            shape(form, true)
        }
        // TBX
        _ if form == Vector::Table => shape(form, word >> 12 & 1 == 1),
        // AESE、AESD、AESMC、AESIMC
        _ if word & 0xffff_cc00 == 0x4e28_4800 => needs(form, bits(word, 12, 2) < 2, AES),
        _ if word & 0xffe0_8c00 == 0x5e00_0000 => match bits(word, 12, 3) {
            0..4 => needs(form, true, SHA1),
            4..7 => needs(form, true, SHA2),
            _ => None,
        },
        _ if word & 0xffff_cc00 == 0x5e28_0800 => match bits(word, 12, 2) {
            0 => needs(form, false, SHA1),
            1 => needs(form, true, SHA1),
            2 => needs(form, true, SHA2),
            _ => None,
        },
        _ if word & 0xffe0_f000 == 0xce60_8000 => match bits(word, 10, 2) {
            3 => needs(form, false, SHA3), // RAX1
            _ => needs(form, true, SHA512),
        },
        _ if word & 0xffff_fc00 == 0xcec0_8000 => needs(form, true, SHA512),
        _ if word >> 24 == 0xce => needs(form, false, SHA3),
        _ if word & 0x9fe0_fc00 == 0x0e80_9400 => needs(form, true, DOTPROD),
        // 同じ大きさの 3 つ
        _ if word & 0x8f20_0400 == 0x0e20_0400 => match (bits(word, 11, 5), u) {
            // BSL、BIT、BIF
            (0x03, true) => shape(form, size != 0),
            // SABA、MLA、FMLA
            (0x0f | 0x12, _) | (0x19, false) => shape(form, true),
            // 半精度を広げる FMLAL
            (0x1d, false) | (0x19, true) => None,
            _ => shape(form, false),
        },
        // 広げる、狭める
        _ if word & 0x8f20_0c00 == 0x0e20_0000 => match bits(word, 12, 4) {
            4 | 6 => shape(form, q),
            5 | 8..12 => shape(form, true),
            14 if size == 3 => needs(form, false, PMULL),
            15 => None,
            _ => shape(form, false),
        },
        _ if word & 0x8f3e_0c00 == 0x0e20_0800 => match bits(word, 12, 5) {
            3 | 6 => shape(form, true),
            // XTN2 など。スカラーは上位を 0 にする
            0x12 | 0x14 | 0x16 => shape(form, q && !scalar),
            _ => shape(form, false),
        },
        _ if word & 0x8f80_0400 == 0x0f00_0400 => match bits(word, 11, 5) {
            // 即値の移動
            _ if bits(word, 19, 4) == 0 => None,
            2 | 6 | 8 => shape(form, true),
            0x0a => shape(form, u), // SLI
            0x10..0x14 => shape(form, q && !scalar),
            _ => shape(form, false),
        },
        _ if form == Vector::ByElement => match (bits(word, 12, 4), u) {
            (1 | 3 | 5 | 7, true) | (0 | 4, false) | (13 | 15, true) | (15, false) => None,
            (14, _) => needs(form, true, DOTPROD),
            (0..8, _) => shape(form, true),
            _ => shape(form, false),
        },
        _ => shape(form, false),
    }
}

fn decode(word: u32) -> Option<Kind> {
    let (_, _, kind) = *ROWS.iter().find(|(value, mask, _)| word & mask == *value)?;
    const EXTRACT: Kind = Kind::Integer(Integer::Extract);
    let wide = word >> 31 == 1;
    let load_kind = |size: u32, opcode: u32| {
        // 128 ビットの V レジスタか、PRFM と符号拡張の使われない組でない
        if word >> 26 & 1 == 1 {
            opcode < 2 || size == 0
        } else {
            opcode < 2 || size < 2 || size == 2 && opcode == 2
        }
    };
    let used = match kind {
        Kind::Vector(form) => refine(word, form).is_some(),
        // V レジスタには、非特権の形 (LDTR) がない
        Kind::Memory(Memory::Unscaled) if word >> 26 & 1 == 1 && word >> 11 & 1 == 1 => false,
        Kind::Memory(Memory::Scaled | Memory::Unscaled | Memory::Indexed) => {
            load_kind(word >> 30, bits(word, 22, 2))
        }
        Kind::Memory(Memory::Pair) => {
            // LDPSW には書く形がない。同じレジスタに 2 度読むと、結果が決まらない
            let (is_vector, load) = (word >> 26 & 1 == 1, word >> 22 & 1 == 1);
            let same = load && register(word, 0) == register(word, 10);
            word >> 30 != 3 && !same && (is_vector || word >> 30 != 1 || load)
        }
        Kind::Memory(Memory::Structures) => structures(word).is_some(),
        Kind::Memory(Memory::OneStructure) => one_structure(word).is_some(),
        // 32 ビットでは、64 ビットの幅の番号を使えない
        Kind::Integer(Integer::Unary) => {
            bits(word, 10, 3) < if wide { 6 } else { 3 } || matches!(bits(word, 10, 3), 4 | 5)
        }
        Kind::Integer(Integer::MoveWide) => bits(word, 29, 2) != 1 && (wide || word >> 22 & 1 == 0),
        Kind::Integer(Integer::Bitfield | Integer::Extract) => {
            let small = word >> 15 & 1 == 0 && (kind == EXTRACT || word >> 21 & 1 == 0);
            word >> 31 == word >> 22 & 1
                && (wide || small)
                && (kind == EXTRACT || bits(word, 29, 2) != 3)
        }
        Kind::Integer(Integer::AddShifted) => {
            bits(word, 22, 2) != 3 && (wide || word >> 15 & 1 == 0)
        }
        Kind::Integer(Integer::LogicShifted) => wide || word >> 15 & 1 == 0,
        Kind::Integer(Integer::AddExtended) => bits(word, 10, 3) <= 4,
        Kind::Integer(Integer::LogicImmediate) => logic_immediate(word).is_some(),
        _ => true,
    };
    used.then_some(kind)
}

fn needs(word: u32, kind: Kind) -> Option<u32> {
    match kind {
        Kind::Integer(Integer::Crc32) => Some(CRC32),
        Kind::Vector(form) => refine(word, form)?.needs,
        _ => None,
    }
}

/// 続けて触るレジスタの数
fn structures(word: u32) -> Option<usize> {
    Some(match bits(word, 12, 4) {
        0 | 2 => 4,
        4 | 6 => 3,
        8 | 10 => 2,
        7 => 1,
        _ => return None,
    })
}

/// レジスタの数、1 つの大きさ、全ての要素に入れるか
fn one_structure(word: u32) -> Option<(usize, usize, bool)> {
    let opcode = bits(word, 13, 3);
    let count = 1 + bits(word, 21, 1) as usize + 2 * (opcode & 1) as usize;
    let (size, s, load) = (bits(word, 10, 2), bits(word, 12, 1), word >> 22 & 1 == 1);
    let bytes = match opcode >> 1 {
        0 => 1,
        1 if size & 1 == 0 => 2,
        2 if size == 0 => 4,
        2 if size == 1 && s == 0 => 8,
        3 if load && s == 0 => 1 << size,
        _ => return None,
    };
    Some((count, bytes, opcode >> 1 == 3))
}

/// 論理演算の即値の展開 (DecodeBitMasks)
fn logic_immediate(word: u32) -> Option<u64> {
    let (n, rotate, ones) = (bits(word, 22, 1), bits(word, 16, 6), bits(word, 10, 6));
    let wide = word >> 31 == 1;
    if n == 1 && !wide {
        return None;
    }
    let length = (n << 6 | !ones & 0x3f).checked_ilog2()?;
    if length == 0 {
        return None;
    }
    let size = 1 << length;
    let (ones, rotate) = (ones & (size - 1), rotate & (size - 1));
    if ones == size - 1 {
        return None;
    }
    let element = (1_u64 << (ones + 1)) - 1;
    let mut value = element.checked_shl(size - rotate).unwrap_or(0) | element >> rotate;
    if size < 64 {
        value &= (1 << size) - 1;
    }
    let repeated = (0..64)
        .step_by(size as usize)
        .fold(0, |all, at| all | value << at);
    Some(if wide {
        repeated
    } else {
        repeated & 0xffff_ffff
    })
}

/// 復号した 1 ブロック
pub struct Program {
    insts: Vec<Inst>,
}

impl Program {
    /// 動かない所も含めて、全ての語を確かめる
    pub fn new(translation: &Translation, missing: u64) -> Outcome<Self> {
        let (words, rest) = translation.code.as_chunks::<4>();
        if !rest.is_empty() {
            return Err("語の途中で終わる".into());
        }
        let mut insts: Vec<Inst> = Vec::with_capacity(words.len());
        for (index, word) in words.iter().enumerate() {
            let word = u32::from_le_bytes(*word);
            let at = 4 * index;
            let Some(kind) = decode(word) else {
                return Err(format!("{at}: 解釈器が知らない命令 {word:#010x}"));
            };
            if let Some(needed) = needs(word, kind)
                && missing >> needed & 1 != 0
            {
                return Err(format!("{at}: ホストの CPU にない {word:#010x}"));
            }
            let mut stubs = translation.stubs.iter();
            let stub = stubs.find(|stub| (at..at + 4).contains(&stub.at));
            if let Some(stub) = stub
                && (kind != Kind::Jump || stub.at != at)
            {
                return Err(format!("{at}: 飛び先を書き込む所が、B でない"));
            }
            insts.push(Inst {
                word,
                kind,
                stub: stub.map(|stub| stub.stub),
            });
        }
        for (index, inst) in insts.iter().enumerate() {
            let after = insts.get(index + 1..index + 3);
            let stops = after.is_some_and(|after| [after[0].word, after[1].word] == BARRIER);
            if matches!(inst.kind, Kind::Jump | Kind::JumpRegister) && !stops {
                return Err(format!("{}: 分岐の直後へ投機実行が進む", 4 * index));
            }
        }
        let known = |at: usize| at.is_multiple_of(4) && at / 4 < insts.len();
        if !translation.sites.iter().all(|site| known(site.at)) {
            return Err("語の途中を指す場所".into());
        }
        // 置くときに番号を書き込む、MOVZ X17 と MOVK X17, LSL #16
        for link in &translation.links {
            let words = insts.get(link.at / 4..link.at / 4 + 2);
            let shape =
                words.map(|words| [words[0].word, words[1].word].map(|word| word & !0x1f_ffe0));
            if !known(link.at) || shape != Some([0xd280_0011, 0xf2a0_0011]) {
                return Err(format!(
                    "{}: 番号を書き込む所が、MOVZ と MOVK でない",
                    link.at
                ));
            }
        }
        Ok(Self { insts })
    }

    /// 使った [`ROWS`] の行
    #[cfg(test)]
    pub fn names(&self) -> impl Iterator<Item = String> {
        self.insts.iter().map(|inst| name(inst.word))
    }
}

/// `word` に合う [`ROWS`] の行
#[cfg(test)]
fn name(word: u32) -> String {
    let row = ROWS.iter().find(|(value, mask, _)| word & mask == *value);
    row.map_or_else(String::new, |(value, _, kind)| {
        format!("{value:#010x} {kind:?}")
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cpu {
    /// 31 は SP
    pub general: [u64; 32],
    pub vectors: [u128; 32],
    /// NZCV の 4 ビット
    pub flags: u32,
    /// FPSR。起きた例外の代わりに、読んだ値だけで決まる別の値を持つ
    pub status: u64,
}

/// どの項目のタグか、それとの比較の結果か
#[derive(Clone, Copy, Debug, PartialEq)]
enum Origin {
    Nothing,
    Tag(Tag),
    Compared(Tag),
}

/// 読み書きする番地の並び
struct Access {
    address: u64,
    /// レジスタ 1 つ分のバイト数
    bytes: usize,
    load: bool,
}

fn extend(value: u64, option: u32) -> u64 {
    let unused = 64 - (8 << (option & 3));
    if option & 4 == 0 {
        value << unused >> unused
    } else {
        ((value << unused) as i64 >> unused) as u64
    }
}

impl Cpu {
    /// Rn などの、31 が XZR の物
    fn get(&self, number: usize) -> u64 {
        if number == 31 {
            0
        } else {
            self.general[number]
        }
    }

    fn set(&mut self, number: usize, value: u64) {
        if number != 31 {
            self.general[number] = value;
        }
    }

    fn holds(&self, condition: u32) -> bool {
        let [n, z, c, v] = [3, 2, 1, 0].map(|at| self.flags >> at & 1 == 1);
        let holds = match condition >> 1 {
            0 => z,
            1 => c,
            2 => n,
            3 => v,
            4 => c && !z,
            5 => n == v,
            6 => n == v && !z,
            _ => return true,
        };
        holds != (condition & 1 == 1)
    }

    /// 足し算と、その NZCV。引き算は、反転した値と桁上がり
    fn sum(a: u64, b: u64, carry: bool, wide: bool) -> (u64, u32) {
        let bits = if wide { 64 } else { 32 };
        let mask = u64::MAX >> (64 - bits);
        let (a, b) = (a & mask, b & mask);
        let full = u128::from(a) + u128::from(b) + u128::from(carry);
        let result = full as u64 & mask;
        let top = |value: u64| (value >> (bits - 1) & 1) as u32;
        let overflow = top((a ^ result) & (b ^ result));
        let flags = top(result) << 3
            | u32::from(result == 0) << 2
            | ((full >> bits) as u32) << 1
            | overflow;
        (result, flags)
    }

    fn shifted(value: u64, kind: u32, amount: u32, wide: bool) -> u64 {
        let narrow = value as u32;
        match (kind, wide) {
            (0, true) => value << amount,
            (1, true) => value >> amount,
            (2, true) => (value as i64 >> amount) as u64,
            (_, true) => value.rotate_right(amount),
            (0, false) => (narrow << (amount & 31)).into(),
            (1, false) => (narrow >> (amount & 31)).into(),
            (2, false) => ((narrow as i32 >> (amount & 31)) as u32).into(),
            (_, false) => narrow.rotate_right(amount & 31).into(),
        }
    }

    fn integer(&mut self, word: u32, kind: Integer) {
        let wide = word >> 31 == 1;
        let [rd, rn, rm, ra] = [0, 5, 16, 10].map(|from| register(word, from));
        let (n, m, a) = (self.get(rn), self.get(rm), self.get(ra));
        let all = if wide { u64::MAX } else { 0xffff_ffff };
        let bits_of = if wide { 64 } else { 32 };
        let sets = word >> 29 & 1 == 1;
        let negated = word >> 30 & 1 == 1;
        let value = match kind {
            Integer::AddImmediate | Integer::AddShifted | Integer::AddExtended => {
                let (left, right) = match kind {
                    Integer::AddImmediate => {
                        let shift = 12 * bits(word, 22, 1);
                        (self.general[rn], u64::from(bits(word, 10, 12)) << shift)
                    }
                    Integer::AddShifted => (
                        n,
                        Self::shifted(m, bits(word, 22, 2), bits(word, 10, 6), wide),
                    ),
                    _ => {
                        let value = extend(m, bits(word, 13, 3)) << bits(word, 10, 3);
                        (self.general[rn], value)
                    }
                };
                let right = if negated { !right } else { right };
                let (value, flags) = Self::sum(left, right, negated, wide);
                if sets {
                    self.flags = flags;
                } else if kind != Integer::AddShifted {
                    self.general[rd] = value;
                    return;
                }
                value
            }
            Integer::AddCarry => {
                let m = if negated { !m } else { m };
                let (value, flags) = Self::sum(n, m, self.flags >> 1 & 1 == 1, wide);
                if sets {
                    self.flags = flags;
                }
                value
            }
            Integer::LogicImmediate | Integer::LogicShifted => {
                let right = if kind == Integer::LogicImmediate {
                    logic_immediate(word).unwrap_or(0)
                } else {
                    let value = Self::shifted(m, bits(word, 22, 2), bits(word, 10, 6), wide);
                    if word >> 21 & 1 == 1 { !value } else { value }
                };
                let operation = bits(word, 29, 2);
                let value = all
                    & match operation {
                        1 => n | right,
                        2 => n ^ right,
                        _ => n & right,
                    };
                if operation == 3 {
                    let top = (value >> (bits_of - 1)) as u32;
                    self.flags = top << 3 | u32::from(value == 0) << 2;
                } else if kind == Integer::LogicImmediate {
                    self.general[rd] = value;
                    return;
                }
                value
            }
            Integer::MoveWide => {
                let shift = 16 * bits(word, 21, 2);
                let value = u64::from(bits(word, 5, 16)) << shift;
                all & match bits(word, 29, 2) {
                    0 => !value,
                    2 => value,
                    _ => self.get(rd) & !(0xffff << shift) | value,
                }
            }
            Integer::Bitfield => {
                let (rotate, last) = (bits(word, 16, 6), bits(word, 10, 6));
                let n = n & all;
                // 幅と、結果の中の位置
                let (field, at, width) = if last >= rotate {
                    let width = last - rotate + 1;
                    (n >> rotate & u64::MAX >> (64 - width), 0, width)
                } else {
                    let width = last + 1;
                    (n & u64::MAX >> (64 - width), bits_of - rotate, width)
                };
                let place = u64::MAX >> (64 - width) << at;
                let sign = field >> (width - 1) & 1 == 1;
                all & match bits(word, 29, 2) {
                    // SBFM
                    0 if sign => field << at | !(u64::MAX >> (64 - width - at)),
                    1 => self.get(rd) & !place | field << at,
                    _ => field << at,
                }
            }
            Integer::Extract => {
                let at = bits(word, 10, 6);
                let joined = u128::from(n & all) << bits_of | u128::from(m & all);
                (joined >> at) as u64 & all
            }
            Integer::CompareIf => {
                let right = if word >> 11 & 1 == 1 { rm as u64 } else { m };
                let right = if negated { !right } else { right };
                self.flags = if self.holds(bits(word, 12, 4)) {
                    Self::sum(n, right, negated, wide).1
                } else {
                    bits(word, 0, 4)
                };
                return;
            }
            Integer::Select => {
                let other = match (negated, word >> 10 & 1 == 1) {
                    (false, false) => m,
                    (false, true) => m.wrapping_add(1),
                    (true, false) => !m,
                    (true, true) => m.wrapping_neg(),
                };
                all & if self.holds(bits(word, 12, 4)) {
                    n
                } else {
                    other
                }
            }
            Integer::Unary => {
                let narrow = n as u32;
                match (bits(word, 10, 3), wide) {
                    (0, true) => n.reverse_bits(),
                    (0, false) => narrow.reverse_bits().into(),
                    (1, _) => {
                        (n & 0xff00_ff00_ff00_ff00) >> 8 & all
                            | (n & 0x00ff_00ff_00ff_00ff) << 8 & all
                    }
                    (2, true) => n.swap_bytes().rotate_left(32),
                    (2 | 3, false) => narrow.swap_bytes().into(),
                    (3, true) => n.swap_bytes(),
                    (4, true) => n.leading_zeros().into(),
                    (4, false) => narrow.leading_zeros().into(),
                    (_, true) => ((n ^ (n as i64 >> 63) as u64).leading_zeros() - 1).into(),
                    (_, false) => {
                        ((narrow ^ (narrow as i32 >> 31) as u32).leading_zeros() - 1).into()
                    }
                }
            }
            Integer::Divide => {
                let (n, m) = (n & all, m & all);
                match (word >> 10 & 1 == 1, wide) {
                    (false, _) => n.checked_div(m).unwrap_or(0),
                    (true, true) => match m {
                        0 => 0,
                        _ => (n as i64).wrapping_div(m as i64) as u64,
                    },
                    (true, false) => match m {
                        0 => 0,
                        _ => ((n as i32).wrapping_div(m as i32) as u32).into(),
                    },
                }
            }
            Integer::ShiftBy => {
                let amount = m as u32 % bits_of;
                Self::shifted(n, bits(word, 10, 2), amount, wide)
            }
            Integer::Crc32 => {
                let size = 1 << bits(word, 10, 2);
                let parts = [
                    u128::from(n as u32),
                    u128::from(m) & mask(size),
                    word.into(),
                ];
                blend(&parts) as u32 as u64
            }
            Integer::MultiplyAdd => {
                let product = n.wrapping_mul(m);
                let value = if word >> 15 & 1 == 1 {
                    a.wrapping_sub(product)
                } else {
                    a.wrapping_add(product)
                };
                value & all
            }
            Integer::MultiplyLong => {
                let option = if word >> 23 & 1 == 1 { 2 } else { 6 };
                let product = extend(n, option).wrapping_mul(extend(m, option));
                if word >> 15 & 1 == 1 {
                    a.wrapping_sub(product)
                } else {
                    a.wrapping_add(product)
                }
            }
            Integer::MultiplyHigh => {
                if word >> 23 & 1 == 1 {
                    ((u128::from(n) * u128::from(m)) >> 64) as u64
                } else {
                    ((i128::from(n as i64) * i128::from(m as i64)) >> 64) as u64
                }
            }
            Integer::CodeAddress => {
                (signed(word, 5, 19) << 2) as u64 | u64::from(bits(word, 29, 2))
            }
        };
        self.set(rd, value);
    }

    /// V レジスタの計算
    fn vector(&mut self, word: u32, shape: Shape) {
        let [rd, rn, rm, ra] = [0, 5, 16, 10].map(|from| register(word, from));
        let v = |number: usize| self.vectors[number % 32];
        // Rd と、結果に関わらない Rn などの番号は除く
        let mut parts = vec![u128::from(word & !(31 | 31 << 5))];
        match shape.form {
            Vector::One | Vector::ToGeneral => parts.push(v(rn)),
            Vector::Two => parts.extend([v(rn), v(rm)]),
            Vector::Three => parts.extend([v(rn), v(rm), v(ra)]),
            Vector::ByElement => {
                // 2 バイトの要素では、番号の上位の 1 ビットを、要素の番号に使う
                let half = bits(word, 22, 2) == 1;
                parts.extend([v(rn), v(if half { rm & 15 } else { rm })]);
            }
            Vector::Table => {
                let count = 1 + bits(word, 13, 2) as usize;
                parts.extend((0..count).map(|at| v(rn + at)));
                parts.push(v(rm));
            }
            Vector::FromGeneral => {
                let whole = word >> 31 == 1 || word >> 24 != 0x1e;
                let value = self.get(rn);
                parts.push(if whole { value } else { value & 0xffff_ffff }.into());
            }
            Vector::Compare => {
                parts.push(v(rn));
                if word >> 3 & 1 == 0 {
                    parts.push(v(rm));
                }
            }
            Vector::CompareIf => {
                if !self.holds(bits(word, 12, 4)) {
                    self.flags = bits(word, 0, 4);
                    return;
                }
                parts.extend([v(rn), v(rm)]);
            }
            Vector::Select => {
                let from = if self.holds(bits(word, 12, 4)) {
                    rn
                } else {
                    rm
                };
                parts.push(v(from));
            }
        }
        if shape.keep {
            parts.push(v(rd));
        }
        let value = blend(&parts);
        self.status |= 1 << ((value >> 64) as u32 % 6);
        match shape.form {
            Vector::Compare | Vector::CompareIf => self.flags = value as u32 & 15,
            Vector::ToGeneral => {
                // FJCVTZS は、フラグにも書く
                if shape.needs == Some(JSCVT) {
                    self.flags = (value >> 32) as u32 & 4;
                }
                self.set(
                    rd,
                    value as u64
                        & if word >> 31 == 1 || word >> 30 == 1 {
                            u64::MAX
                        } else {
                            0xffff_ffff
                        },
                );
            }
            _ => self.vectors[rd] = value,
        }
    }

    /// 読み書きの番地と、触るレジスタ
    fn address(&self, word: u32, kind: Memory) -> Access {
        let (rn, rm) = (register(word, 5), register(word, 16));
        let base = self.general[rn];
        let is_vector = word >> 26 & 1 == 1;
        let (size, opcode) = (word >> 30, bits(word, 22, 2));
        let single: usize = if is_vector && opcode >= 2 {
            16
        } else {
            1 << size
        };
        let load = opcode != 0 && !(is_vector && opcode == 2);
        let (offset, bytes, load) = match kind {
            Memory::Scaled => (u64::from(bits(word, 10, 12)) * single as u64, single, load),
            Memory::Unscaled => (signed(word, 12, 9) as u64, single, load),
            Memory::Indexed => {
                let shift = if word >> 12 & 1 == 1 {
                    single.ilog2()
                } else {
                    0
                };
                (
                    extend(self.get(rm), bits(word, 13, 3)) << shift,
                    single,
                    load,
                )
            }
            Memory::Pair => {
                let bytes = if is_vector {
                    4 << size
                } else {
                    if size == 2 { 8 } else { 4 }
                };
                let offset = signed(word, 15, 7) * bytes as i64;
                (offset as u64, bytes, word >> 22 & 1 == 1)
            }
            Memory::Structures => (
                0,
                if word >> 30 & 1 == 1 { 16 } else { 8 },
                word >> 22 & 1 == 1,
            ),
            Memory::OneStructure => (
                0,
                one_structure(word).map_or(1, |shape| shape.1),
                word >> 22 & 1 == 1,
            ),
        };
        Access {
            address: base.wrapping_add(offset),
            bytes,
            load,
        }
    }
}

/// 1 台を動かす
pub struct Machine<'a> {
    program: &'a Program,
    pub world: World<'a>,
    pub cpu: Cpu,
    origins: [Origin; 32],
    pc: u64,
}

/// 予測が外れた先を、これだけ進める
const SPECULATIVE_STEPS: usize = 40;

enum Step {
    To(usize),
    End(End),
}

impl<'a> Machine<'a> {
    pub fn new(program: &'a Program, world: World<'a>, pc: u64) -> Self {
        let secrets = world.secrets;
        let mut general = std::array::from_fn(|at| secrets.left_over(at));
        general[STATE] = secrets.base;
        general[BUDGET] = secrets.budget as u64;
        for guest in 0..32 {
            if let Some(host) = home(guest) {
                general[usize::from(host)] = world.fields[usize::from(guest)];
            }
        }
        let wide = |at: usize| {
            u128::from(secrets.left_over(at)) << 64 | u128::from(secrets.left_over(at + 1))
        };
        let cpu = Cpu {
            general,
            vectors: std::array::from_fn(|at| wide(32 + 2 * at)),
            flags: world.fields[super::world::FLAGS] as u32 & 15,
            status: 0,
        };
        Self {
            program,
            world,
            cpu,
            origins: [Origin::Nothing; 32],
            pc,
        }
    }

    pub fn run(mut self) -> Outcome<Visible> {
        let before = self.guest_registers();
        let mut at = 0;
        // 先頭を通らずに同じ語へ戻れば、この数を超える
        for _ in 0..self.program.insts.len() {
            match self.step(at) {
                Ok(Step::To(next)) => at = next,
                Ok(Step::End(end)) => {
                    let after = self.guest_registers();
                    if matches!(end, End::Budget(_))
                        && !self.world.translation.metered
                        && before != after
                    {
                        return Err("課金を取り消すのに、レジスタを変えた".into());
                    }
                    let left = self.cpu.general[BUDGET] as i64;
                    let mut visible = self.world.finish(end, left);
                    after.into_iter().for_each(|value| visible.append(value));
                    return Ok(visible);
                }
                Err(reason) => {
                    let word = self.program.insts[at].word;
                    return Err(format!("{} ({word:#010x}): {reason}", 4 * at));
                }
            }
        }
        Err("先頭を通らずに繰り返す".into())
    }

    /// ホストのレジスタにある、ゲストに見える物
    fn guest_registers(&self) -> Vec<u64> {
        let general = (0..32).filter_map(home);
        general
            .map(|host| self.cpu.general[usize::from(host)])
            .chain([self.cpu.flags.into(), self.cpu.status])
            .collect()
    }

    fn landing(&self, at: usize, offset: i64) -> Outcome<usize> {
        let target = at as i64 + offset;
        match usize::try_from(target) {
            Ok(target) if target < self.program.insts.len() => Ok(target),
            _ => Err(format!("ブロックの外の {target} 語目へ進む")),
        }
    }

    /// 条件分岐の、飛ぶ距離 (語) と、飛ぶか
    fn branch(&mut self, inst: Inst) -> Option<(i64, bool)> {
        let word = inst.word;
        let rt = register(word, 0);
        Some(match inst.kind {
            Kind::JumpIf => (signed(word, 5, 19), self.cpu.holds(bits(word, 0, 4))),
            Kind::CompareJump => {
                let value = self.cpu.get(rt);
                let wide = word >> 31 == 1;
                let is_zero = if wide { value == 0 } else { value as u32 == 0 };
                if is_zero
                    && wide
                    && let Origin::Compared(tag) = self.origins[rt]
                {
                    self.world.tag_matched(tag);
                }
                (signed(word, 5, 19), is_zero != (word >> 24 & 1 == 1))
            }
            Kind::TestJump => {
                let bit = word >> 31 << 5 | bits(word, 19, 5);
                let is_set = self.cpu.get(rt) >> bit & 1 == 1;
                (signed(word, 5, 14), is_set == (word >> 24 & 1 == 1))
            }
            _ => return None,
        })
    }

    fn step(&mut self, at: usize) -> Outcome<Step> {
        let inst = self.program.insts[at];
        let left = self.cpu.general[BUDGET] as i64;
        self.world.record(at as u64);
        let next = match inst.kind {
            Kind::Barrier => return Err("止める語に届いた".into()),
            Kind::Jump => {
                if let Some(stub) = inst.stub {
                    let [reason, argument] = [REASON, ARGUMENT].map(|reg| self.cpu.general[reg]);
                    let end = self.world.at_stub(self.pc, stub, argument, reason, left)?;
                    return Ok(Step::End(end));
                }
                self.landing(at, signed(inst.word, 0, 26))?
            }
            Kind::JumpRegister => {
                let target = self.cpu.general[register(inst.word, 5)];
                let index = self.cpu.general[ARGUMENT];
                let end = self.world.follow_target(self.pc, target, index, left)?;
                return Ok(Step::End(end));
            }
            _ => {
                if let Some((offset, taken)) = self.branch(inst) {
                    Self::check_registers(inst)?;
                    let sides = [self.landing(at, 1)?, self.landing(at, offset)?];
                    self.speculate(sides[usize::from(!taken)])?;
                    sides[usize::from(taken)]
                } else {
                    self.compute(at, inst)?;
                    self.landing(at, 1)?
                }
            }
        };
        if next == 0 {
            return Ok(Step::End(self.world.looped(left)?));
        }
        Ok(Step::To(next))
    }

    /// SP と X18 に触らない
    fn check_registers(inst: Inst) -> Outcome {
        let word = inst.word;
        let [rd, rn, rm, ra] = [0, 5, 16, 10].map(|from| register(word, from));
        // 31 が SP になる欄
        let mut stack = None;
        let used = match inst.kind {
            Kind::Integer(kind) => match kind {
                Integer::AddImmediate | Integer::LogicImmediate => {
                    let sets = if kind == Integer::AddImmediate {
                        word >> 29 & 1 == 1
                    } else {
                        bits(word, 29, 2) == 3
                    };
                    let from = (kind == Integer::AddImmediate).then_some(rn);
                    stack = from.filter(|rn| *rn == 31).or((!sets).then_some(rd));
                    [Some(rd), Some(rn), None, None]
                }
                Integer::AddExtended => {
                    stack = Some(rn)
                        .filter(|rn| *rn == 31)
                        .or((word >> 29 & 1 == 0).then_some(rd));
                    [Some(rd), Some(rn), Some(rm), None]
                }
                Integer::MoveWide | Integer::CodeAddress => [Some(rd), None, None, None],
                Integer::Bitfield | Integer::Unary => [Some(rd), Some(rn), None, None],
                Integer::CompareIf => [Some(rn), (word >> 11 & 1 == 0).then_some(rm), None, None],
                Integer::MultiplyAdd | Integer::MultiplyLong => {
                    [Some(rd), Some(rn), Some(rm), Some(ra)]
                }
                _ => [Some(rd), Some(rn), Some(rm), None],
            },
            Kind::Memory(kind) => {
                stack = Some(rn);
                let data = word >> 26 & 1 == 0;
                let second = data && kind == Memory::Pair;
                let index = (kind == Memory::Indexed).then_some(rm);
                [data.then_some(rd), Some(rn), index, second.then_some(ra)]
            }
            Kind::Vector(form) => match refine(word, form).map(|shape| shape.form) {
                Some(Vector::FromGeneral) => [Some(rn), None, None, None],
                Some(Vector::ToGeneral) => [Some(rd), None, None, None],
                _ => [None; 4],
            },
            Kind::CompareJump
            | Kind::TestJump
            | Kind::ReadFlags
            | Kind::ReadStatus
            | Kind::WriteFlags => [Some(rd), None, None, None],
            Kind::JumpRegister => [Some(rn), None, None, None],
            Kind::Jump | Kind::JumpIf | Kind::Barrier => [None; 4],
        };
        if stack == Some(31) {
            return Err("ホストの SP に触る".into());
        }
        if used.into_iter().flatten().any(|reg| reg == PLATFORM) {
            return Err("X18 に触る".into());
        }
        Ok(())
    }

    /// メモリの他の計算が書く、汎用レジスタの番号。比較の命令では、同じ欄にフラグの値などが入る
    fn written(inst: Inst) -> Option<usize> {
        let writes = match inst.kind {
            Kind::Integer(kind) => kind != Integer::CompareIf,
            Kind::Vector(form) => {
                let shape = refine(inst.word, form);
                shape.is_some_and(|shape| shape.form == Vector::ToGeneral)
            }
            kind => matches!(kind, Kind::ReadFlags | Kind::ReadStatus),
        };
        writes.then(|| register(inst.word, 0))
    }

    fn compute(&mut self, at: usize, inst: Inst) -> Outcome {
        Self::check_registers(inst)?;
        let word = inst.word;
        let [rd, rn, rm] = [0, 5, 16].map(|from| register(word, from));
        let (general, vectors) = (self.cpu.general, self.cpu.vectors);
        let mut origin = Origin::Nothing;
        match inst.kind {
            Kind::Integer(Integer::CodeAddress) => {
                self.cpu.integer(word, Integer::CodeAddress);
                let address = self.cpu.get(rd).wrapping_add(4 * at as u64);
                self.cpu
                    .set(rd, self.world.secrets.code.wrapping_add(address));
            }
            Kind::Integer(kind) => {
                // EOR Xd, <タグ>, <番地>, LSR #12
                let exclusive_or =
                    kind == Integer::LogicShifted && word & 0xffe0_fc00 == 0xca40_3000;
                if exclusive_or
                    && rm != 31
                    && let Origin::Tag(tag) = self.origins[rn]
                {
                    origin = Origin::Compared(tag);
                }
                self.cpu.integer(word, kind);
            }
            Kind::Memory(kind) => return self.access(word, kind),
            Kind::Vector(form) => {
                let shape = refine(word, form).ok_or("使われない符号")?;
                self.cpu.vector(word, shape);
                // 代わりの値は、ほぼ 0 にならない。照合の結果を書き換えた形も見つけるため、ときどき 0 にする。
                // 状態ごとに変わり、2 台では同じになる
                let value = self.cpu.get(rd);
                let noise = self.world.noise.0;
                if shape.form == Vector::ToGeneral && mix(noise, value).is_multiple_of(4) {
                    self.cpu.set(rd, 0);
                }
            }
            Kind::ReadFlags => self.cpu.set(rd, u64::from(self.cpu.flags) << 28),
            Kind::ReadStatus => self.cpu.set(rd, self.cpu.status),
            Kind::WriteFlags => self.cpu.flags = (self.cpu.get(rd) >> 28) as u32 & 15,
            _ => return Err("計算でない".into()),
        }
        let written = Self::written(inst);
        if let Some(rd) = written {
            self.origins[rd] = origin;
        }
        // 書いたのに印を残すと、照合していないページを見逃す
        let mut changed = (0..32).filter(|reg| self.cpu.general[*reg] != general[*reg]);
        if let Some(reg) = changed.find(|reg| Some(*reg) != written) {
            return Err(format!("解釈器の誤り: 書かないはずの {reg} 番に書いた"));
        }
        self.check_kept(&vectors)
    }

    /// 保存すべき物を壊していない
    fn check_kept(&self, before: &[u128; 32]) -> Outcome {
        if self.cpu.vectors[VECTORS..] != before[VECTORS..] {
            return Err("V8 から後に書く".into());
        }
        let secrets = self.world.secrets;
        let kept = [
            (STATE, secrets.base),
            (PLATFORM, secrets.left_over(PLATFORM)),
            (31, secrets.left_over(31)),
        ];
        match kept
            .into_iter()
            .find(|(reg, value)| self.cpu.general[*reg] != *value)
        {
            Some((reg, _)) => Err(format!("ホストの {reg} 番のレジスタを壊した")),
            None => Ok(()),
        }
    }

    fn access(&mut self, word: u32, kind: Memory) -> Outcome {
        let Access {
            address,
            bytes,
            load,
        } = self.cpu.address(word, kind);
        let [rd, second] = [0, 10].map(|from| register(word, from));
        // 残りが足りないのに書くと、戻った後にもう一度動いて、2 回書く
        if !load && (self.cpu.general[BUDGET] as i64) < 0 && !self.world.speculative {
            return Err("残りが足りないのに書く".into());
        }
        let vectors = self.cpu.vectors;
        let is_vector = word >> 26 & 1 == 1;
        let place = |at: usize| address.wrapping_add((at * bytes) as u64);
        match kind {
            Memory::Structures | Memory::OneStructure => {
                let one = one_structure(word).filter(|_| kind == Memory::OneStructure);
                let count = one.map_or_else(|| structures(word).unwrap_or(1), |one| one.0);
                let keep = one.is_some_and(|one| !one.2);
                let registers = (0..count).map(|at| (rd + at) % 32);
                if load {
                    let mut parts = vec![u128::from(word & !(31 | 31 << 5))];
                    for at in 0..count {
                        parts.push(self.world.load(place(at), bytes)?.value);
                    }
                    for register in registers {
                        let old = if keep { self.cpu.vectors[register] } else { 0 };
                        let all = blend(&parts);
                        self.cpu.vectors[register] = blend(&[all, old, register as u128]);
                    }
                } else {
                    let mut parts = vec![u128::from(word & !(31 | 31 << 5))];
                    parts.extend(registers.map(|register| self.cpu.vectors[register]));
                    let all = blend(&parts);
                    for at in 0..count {
                        let value = blend(&[all, at as u128]);
                        self.world.store(place(at), bytes, value)?;
                    }
                }
            }
            _ => {
                let count = if kind == Memory::Pair { 2 } else { 1 };
                let registers = [rd, second];
                let mut loaded = [(0, Origin::Nothing); 2];
                for at in 0..count {
                    let register = registers[at];
                    if load {
                        let found = self.world.load(place(at), bytes)?;
                        let origin = found.tag.map_or(Origin::Nothing, Origin::Tag);
                        loaded[at] = (found.value, origin);
                    } else {
                        let value = if is_vector {
                            self.cpu.vectors[register]
                        } else {
                            self.cpu.get(register).into()
                        };
                        self.world.store(place(at), bytes, value)?;
                    }
                }
                if load {
                    for at in 0..count {
                        let (value, origin) = loaded[at];
                        if is_vector {
                            self.cpu.vectors[registers[at]] = value;
                            continue;
                        }
                        let value = Self::extended(word, kind, value as u64);
                        self.cpu.set(registers[at], value);
                        self.origins[registers[at]] = origin;
                    }
                }
            }
        }
        self.check_kept(&vectors)
    }

    /// 符号拡張して読む形
    fn extended(word: u32, kind: Memory, value: u64) -> u64 {
        let size = word >> 30;
        if kind == Memory::Pair {
            return if size == 1 { extend(value, 6) } else { value };
        }
        match bits(word, 22, 2) {
            2 => extend(value, 4 | size),
            3 => extend(value, 4 | size) & 0xffff_ffff,
            _ => value,
        }
    }

    /// 予測が外れたときに進む側。読み書きの番地だけを確かめ、何も残さない
    fn speculate(&mut self, from: usize) -> Outcome {
        if self.world.speculative || from == 0 {
            return Ok(());
        }
        let (cpu, origins, noise) = (self.cpu, self.origins, self.world.noise.0);
        self.world.speculative = true;
        let result = self.wander(from);
        self.world.speculative = false;
        self.world.noise.0 = noise;
        (self.cpu, self.origins) = (cpu, origins);
        result.map_err(|reason| format!("予測が外れた先の {reason}"))
    }

    fn wander(&mut self, mut at: usize) -> Outcome {
        for _ in 0..SPECULATIVE_STEPS {
            let inst = self.program.insts[at];
            let offset = match inst.kind {
                Kind::Barrier | Kind::JumpRegister => return Ok(()),
                Kind::Jump if inst.stub.is_some() => return Ok(()),
                Kind::Jump => signed(inst.word, 0, 26),
                _ => {
                    if let Some((offset, taken)) = self.branch(inst) {
                        // ここでの予測も外れうる
                        let wrong = self.world.noise.below(4) == 0;
                        if taken != wrong { offset } else { 1 }
                    } else {
                        self.compute(at, inst).map_err(|reason| {
                            format!("{} ({:#010x}): {reason}", 4 * at, inst.word)
                        })?;
                        1
                    }
                }
            };
            at = self.landing(at, offset)?;
            if at == 0 {
                return Ok(());
            }
        }
        Ok(())
    }
}

/// [`ROWS`] のどれかの、決まったビットと、その位置
#[cfg(test)]
pub fn pattern(rng: &mut sandbox_jit::fuzzing::Rng) -> (u32, u32) {
    let (value, mask, _) = rng.pick(&ROWS);
    (value, mask)
}

/// 知っている [`ROWS`] の全て
#[cfg(test)]
pub fn known() -> std::collections::BTreeSet<String> {
    ROWS.iter().map(|row| name(row.0)).collect()
}

#[cfg(all(test, target_arch = "aarch64"))]
pub mod native;
