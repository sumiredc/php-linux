//! ファジングの対象 (`fuzz/`) に見せる口。製品のビルドでは、feature `fuzzing` を有効にしないため、何も残らない。

pub mod verifier;

use std::cell::Cell;
use std::ops::Range;

use crate::block::{MAX_CODE, MAX_INSNS, Translation};
use crate::code::{CODE_BYTES, LINKS};
use crate::decode::decode;
use crate::features::Features;
use crate::insn::{
    Access, AddressMode, Data, DataRegisters, ElementSource, Insn, Operand, SystemValue, Vector,
};
pub use crate::words::Rng;
use crate::words::random_word;
use crate::x86::processor::Processor;
use crate::{arm64, state, x86};

/// 全ての拡張
const EVERY: Features = Features::from_bits((1 << 10) - 1);

/// 機械語を動かす CPU。変換と検証は、どちらもこのプロセスの CPU によらない
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cpu {
    X86_64,
    Aarch64,
}

/// 変換器に渡すブロック
#[derive(Clone, Debug)]
pub struct Block<'a> {
    pub page: u64,
    /// ページの中の何番目の命令から始まるか。ページに収まらなければ、終わりをページの端に揃える
    pub place: usize,
    /// 変換できない語と、最後でないのにブロックを終える語は、飛ばす
    pub words: &'a [u32],
    /// ゲストにない拡張 (`KW_ISA_*` のビット)
    pub absent: u64,
    /// ホストの CPU にない拡張。x86_64 では [`Processor`] の欄の順、aarch64 では `KW_ISA_*` のビット
    pub missing: u64,
    /// 割り当てる連結の番号の始まり
    pub link: usize,
}

/// 変換した結果の大きさ
#[derive(Clone, Copy, Debug, Default)]
pub struct Made {
    pub insns: usize,
    /// 2 つの版の、長い方の機械語のバイト数
    pub code: usize,
}

/// 拡張の命令の符号 (決まったビット、その位置)。[`Insn::features`] とは別に、Arm の説明書から書いた。先に合う物を使う
const EXTENSIONS: [(u32, u32, Features); 21] = [
    (0x38bf_c000, 0x3fff_fc00, Features::NONE), // LDAPR
    (0x3820_0000, 0x3f20_0c00, Features::LSE),  // LDADD、SWP など
    (0x08a0_7c00, 0x3fa0_7c00, Features::LSE),  // CAS
    (0x0820_7c00, 0xbfa0_7c00, Features::LSE),  // CASP
    (0x1ac0_4000, 0x7fe0_e000, Features::CRC32),
    (0x1e7e_0000, 0xffff_fc00, Features::JSCVT),
    (0x0e80_9400, 0x9fe0_fc00, Features::DOTPROD),
    (0x0f80_e000, 0x9fc0_f400, Features::DOTPROD), // 要素の指定
    (0x4e28_4800, 0xffff_cc00, Features::AES),
    (0x0ee0_e000, 0xbfe0_fc00, Features::PMULL),
    (0x5e00_0000, 0xffe0_cc00, Features::SHA1), // SHA1C など
    (0x5e28_0800, 0xffff_ec00, Features::SHA1), // SHA1H、SHA1SU1
    (0x5e00_4000, 0xffe0_cc00, Features::SHA2), // SHA256H など
    (0x5e28_2800, 0xffff_fc00, Features::SHA2), // SHA256SU0
    (0xce60_8000, 0xffe0_f800, Features::SHA512), // SHA512H、SHA512H2
    (0xce60_8800, 0xffe0_fc00, Features::SHA512), // SHA512SU1
    (0xcec0_8000, 0xffff_fc00, Features::SHA512), // SHA512SU0
    (0xce60_8c00, 0xffe0_fc00, Features::SHA3), // RAX1
    (0xce00_0000, 0xffc0_8000, Features::SHA3), // EOR3、BCAX
    (0xce80_0000, 0xffe0_0000, Features::SHA3), // XAR
    (0, 0, Features::NONE),                     // 他は全て、拡張ではない
];

/// 何もしない命令の符号 (決まったビット、その位置)。Arm の説明書と kwemu に照らした物で、解読器はこの外を NOP にしない
const NOPS: [(u32, u32); 7] = [
    (0xd503_201f, 0xffff_f01f), // ヒント。未割り当ての物も含む
    (0xd503_309f, 0xffff_f0df), // DSB、DMB
    (0xd503_30df, 0xffff_f0ff), // ISB
    (0xd800_0000, 0xff00_0000), // PRFM (リテラル)
    (0xf980_0000, 0xffc0_0000), // PRFM [Xn, #即値]
    (0xf880_0000, 0xffe0_0c00), // PRFUM。書き戻す形と、非特権の形はない
    (0xf8a0_4800, 0xffe0_4c00), // PRFM [Xn, Xm]
];

thread_local! {
    static HOST: Cell<Option<u64>> = const { Cell::new(None) };
}

/// [`Block::missing`] で決めた、x86_64 のホストの CPU
pub(crate) fn processor() -> Option<Processor> {
    let missing = HOST.get()?;
    let has = |bit: u32| missing >> bit & 1 == 0;
    Some(Processor {
        ssse3: has(0),
        sse4_1: has(1),
        fma: has(2),
        f16c: has(3),
        aes: has(4),
        pclmulqdq: has(5),
        sha: has(6),
    })
}

/// [`Block::missing`] で決めた、aarch64 のホストの拡張
pub(crate) fn extensions() -> Option<Features> {
    let missing = HOST.get()?;
    Some(arm64::NATIVE.without(Features::from_bits(missing)))
}

/// 変換器と検証器のうち、ホストの CPU で違う物
struct Host {
    usable: fn(Features) -> Features,
    supports: fn(&Insn) -> bool,
    translate: fn(u64, &[Insn], bool) -> Translation,
    verify: fn(u64, &Translation, bool, Range<u32>) -> Result<(), String>,
    number_link: fn(&mut [u8], usize, u32) -> bool,
    aim_stub: fn(&mut [u8], usize, i64) -> bool,
    /// 機械語の長さの上限
    longest: usize,
}

const X86_64: Host = Host {
    usable: x86::usable,
    supports: x86::translate::supports,
    translate: x86::translate::translate,
    verify: |pc, translation, metered, links| {
        x86::verify::verify(pc, translation, metered, links).map_err(|error| format!("{error:?}"))
    },
    number_link: x86::stubs::number_link,
    aim_stub: x86::stubs::aim_stub,
    longest: MAX_CODE,
};

const AARCH64: Host = Host {
    usable: arm64::usable,
    supports: arm64::translate::supports,
    translate: arm64::translate::translate,
    verify: |pc, translation, metered, links| {
        arm64::verify::verify(pc, translation, metered, links).map_err(|error| format!("{error:?}"))
    },
    number_link: arm64::stubs::number_link,
    aim_stub: arm64::stubs::aim_stub,
    // 見つかった一番長い物 (13,336 バイト。fuzz/seeds/) に、少し余裕を足した。長くする変更をしたら、確かめて上げる
    longest: 14 << 10,
};

/// 命令を解読し、`cpu` の機械語に変換して、置く前と同じ手順で検証器に通す。
///
/// # Panics
///
/// 変換した物を検証器が拒否したとき、同じ入力の結果が違うとき、解読や大きさが決まりに合わないとき。
pub fn check(cpu: Cpu, block: &Block) -> Made {
    HOST.set(Some(block.missing));
    let host = match cpu {
        Cpu::X86_64 => X86_64,
        Cpu::Aarch64 => AARCH64,
    };
    let enabled = (host.usable)(EVERY.without(Features::from_bits(block.absent)));
    let mut insns = Vec::with_capacity(MAX_INSNS);
    let mut ending = None;
    for word in block.words {
        let insn = check_decode(*word, enabled).filter(host.supports);
        let Some(insn) = insn else { continue };
        ending = insn.ends_block().then_some(insn);
        if ending.is_none() {
            insns.push(insn);
        }
        if insns.len() == MAX_INSNS {
            break;
        }
    }
    insns.extend(ending);
    if insns.is_empty() {
        return Made::default();
    }

    let place = block.place.min(1024 - insns.len());
    let pc = (block.page & !0xfff) + 4 * place as u64;
    let whole = (host.translate)(pc, &insns, false);
    let again = (host.translate)(pc, &insns, false);
    assert_eq!(whole, again, "同じ入力の結果が違う");
    let metered = (host.translate)(pc, &insns, true);
    let code = whole.code.len().max(metered.code.len());
    for (translation, metered) in [(whole, false), (metered, true)] {
        check_translation(&host, pc, &insns, translation, metered, block.link);
    }
    Made {
        insns: insns.len(),
        code,
    }
}

/// [`crate::code::CodeArea::place`] と同じ順に、連結の番号を書き、確かめ、共通コードへの飛び先を書く
fn check_translation(
    host: &Host,
    pc: u64,
    insns: &[Insn],
    mut translation: Translation,
    metered: bool,
    link: usize,
) {
    let fail = |translation: &Translation, reason: &str| -> ! {
        panic!("{reason}: {pc:#x} metered: {metered} {insns:x?}\n{translation:x?}")
    };
    if translation.insns != insns.len() || translation.code.len() > host.longest {
        fail(&translation, "命令の数か、機械語の長さが違う");
    }
    if !links_are_known(pc, insns, &translation) {
        fail(&translation, "連結の飛び先が、ゲストの命令と違う");
    }
    let count = translation.links.len();
    let first = link.min(LINKS - count);
    let Translation { code, links, .. } = &mut translation;
    let written = links.iter().zip(first..).all(|(link, slot)| {
        let index = state::link_index(slot as u32);
        (host.number_link)(code, link.at, index)
    });
    if !written {
        fail(&translation, "連結の番号を書けない");
    }
    let slots = first as u32..(first + count) as u32;
    if let Err(refusal) = (host.verify)(pc, &translation, metered, slots) {
        fail(&translation, &format!("検証器が拒否した ({refusal})"));
    }
    // 共通コードは領域の先頭にある。ブロックは、その直後から終わりまでのどこかに置く
    for start in [0, CODE_BYTES - MAX_CODE] {
        for stub in &translation.stubs {
            let offset = -((start + stub.at) as i64);
            assert!((host.aim_stub)(&mut translation.code, stub.at, offset));
        }
    }
}

/// 連結の飛び先は、ブロックの外への分岐か、ブロックの次の命令だけで、分岐 1 つに 1 度まで。検証器は確かめない
fn links_are_known(pc: u64, insns: &[Insn], translation: &Translation) -> bool {
    let mut targets = Vec::with_capacity(insns.len() + 1);
    for (index, insn) in insns.iter().enumerate() {
        if let Insn::Branch { offset, .. }
        | Insn::BranchIf { offset, .. }
        | Insn::CompareBranch { offset, .. }
        | Insn::TestBranch { offset, .. } = insn
        {
            let from = pc.wrapping_add(4 * index as u64);
            targets.push(from.wrapping_add_signed(*offset));
        }
    }
    if !insns.last().is_some_and(Insn::ends_block) {
        targets.push(pc.wrapping_add(4 * insns.len() as u64));
    }
    translation.links.iter().all(|link| {
        let found = targets.iter().position(|target| *target == link.pc);
        found.map(|found| targets.swap_remove(found)).is_some()
    })
}

/// 解読する。有効でない拡張の命令と、決まったビットが違う語を受け付けないことも確かめる
fn check_decode(word: u32, enabled: Features) -> Option<Insn> {
    let known = decode(word, EVERY);
    let insn = decode(word, enabled);
    let expected = known.filter(|insn| enabled.contains(insn.features()));
    assert_eq!(insn, expected, "{word:#010x}");
    if let Some(insn) = known {
        check_form(word, &insn);
        // 速さのため、1 語につき 1 ビットだけ試す。どのビットになるかは、語で決まる
        check_bit(word, &insn, word.wrapping_mul(0x9e37_79b9) >> 27);
    }
    insn
}

fn check_form(word: u32, insn: &Insn) {
    assert!(
        *insn != Insn::Nop || is_nop(word),
        "{word:#010x} は NOP ではない"
    );
    let found = EXTENSIONS
        .iter()
        .find(|(fixed, mask, _)| word & mask == *fixed);
    assert_eq!(
        found.map(|found| found.2),
        Some(insn.features()),
        "{word:#010x} の拡張: {insn:x?}"
    );
}

fn is_nop(word: u32) -> bool {
    NOPS.iter().any(|(fixed, mask)| word & mask == *fixed)
}

/// `word` のビット `at` を、解読器が読み飛ばしていないか。読み飛ばすと、kwemu では違法な語を受け付けうる
fn check_bit(word: u32, insn: &Insn, at: u32) {
    let bit = 1 << at;
    assert!(
        ignored(word, insn) & bit != 0 || decode(word ^ bit, EVERY) != Some(*insn),
        "{word:#010x} のビット {at} を読み飛ばした: {insn:x?}"
    );
}

/// 1 語の符号の形と全てのビットを、[`check()`] と同じように確かめる
pub fn check_word(word: u32) {
    if let Some(insn) = decode(word, EVERY) {
        check_form(word, &insn);
        (0..32).for_each(|at| check_bit(word, &insn, at));
    }
}

/// 1 つだけ変えても、同じ意味の、正しい符号になりうるビット。Arm の説明書と kwemu に照らした物だけを書く
fn ignored(word: u32, insn: &Insn) -> u32 {
    match *insn {
        Insn::Nop => (0..32)
            .map(|at| 1 << at)
            .filter(|bit| is_nop(word ^ bit))
            .sum(),
        Insn::ClearExclusive => 0xf00,
        // SVC の番号
        Insn::Syscall => 0xffff << 5,
        // RET と BR
        Insn::BranchRegister { .. } => 1 << 22,
        // 0 を返す ID レジスタの番号。CRm が 8 以上の物は、解読しない
        Insn::ReadSystem {
            value: SystemValue::Constant(0),
            ..
        } if word >> 12 & 0x7f == 0 => 0x7e0,
        // 順序の指定。CPU が 1 つなので、意味は変わらない
        Insn::Exclusive { .. } => 1 << 15,
        Insn::CompareSwap { .. } => 1 << 22 | 1 << 15,
        Insn::Atomic { .. } => 3 << 22,
        // LDNP と LDP
        Insn::Access(Access {
            data: DataRegisters::GeneralPair(..) | DataRegisters::VectorPair(..),
            ..
        }) => 1 << 24,
        // 1 バイトの [Xn, Xm] の、0 ビットのシフト
        Insn::Access(Access {
            size: 0,
            address: AddressMode::Indexed { .. },
            ..
        }) => 1 << 12,
        // LDUR、LDTR (汎用レジスタだけ) と、距離が 0 の LDR
        Insn::Access(Access {
            address: AddressMode::Offset { offset, .. },
            aligned: false,
            data,
            ..
        }) => {
            let has_unprivileged = matches!(data, DataRegisters::General(_)) && word >> 24 & 1 == 0;
            u32::from(has_unprivileged) << 11 | u32::from(offset == 0) << 24
        }
        Insn::Data(data) => match data {
            // 0 のシフト
            Data::AddSub {
                operand: Operand::Immediate(0),
                ..
            } => 1 << 22,
            // 回す量の、繰り返しの幅を超えるビット
            Data::Logic {
                operand: Operand::Immediate(_),
                ..
            } => {
                let size = (word >> 16 & 0x40 | !(word >> 10) & 0x3f).ilog2();
                (0x3f << size & 0x3f) << 16
            }
            // 32 ビットに収まる MOVZ の幅と、0 のシフト
            Data::Move { .. } => {
                let is_zero = word >> 5 & 0xffff == 0;
                u32::from(word >> 29 & 3 == 2) << 31 | if is_zero { 3 << 21 } else { 0 }
            }
            _ => 0,
        },
        // 0 か、全て 1 の即値の、違う作り方
        Insn::Vector(Vector::Constant {
            value: 0 | u64::MAX,
            ..
        }) => 1 << 29 | 0xf000,
        Insn::Vector(Vector::ChangeBits { value: 0, .. }) => 0xf000,
        // CPU も無視すると決まっているビット
        Insn::Vector(Vector::Duplicate {
            size,
            from: ElementSource::General(_),
            ..
        }) => (0x1e << size & 0x1f) << 16,
        Insn::Vector(Vector::Insert {
            to,
            from: ElementSource::Element(_),
        }) => ((1 << to.size) - 1) << 11,
        _ => 0,
    }
}

/// 解読できる命令の語
pub fn random_insn(rng: &mut Rng) -> u32 {
    loop {
        let word = random_word(rng);
        if decode(word, EVERY).is_some() {
            return word;
        }
    }
}

/// `word` を、全ての拡張を有効にして解読した結果。届いた命令の種類を数えるのに使う
pub fn describe(word: u32) -> Option<String> {
    decode(word, EVERY).map(|insn| format!("{insn:?}"))
}
