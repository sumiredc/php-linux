//! kwemu に続けて任せる命令を決める。
//!
//! kwemu が実行したコードを書き換えると、JIT の覚えた内容 ([`crate::versions`]) が古くなる。kwemu は書いた番地を
//! 教えないため、任せる前に、命令とレジスタから求める。求められなければ、書き換えると見なす。

use crate::decode::decode;
use crate::features::Features;
use crate::host::translate as host;
use crate::insn::{
    Access, AccessOp, AddressMode, Data, DataRegisters, ExclusiveOp, Insn, Reg, Structure,
};
use crate::tlb::{Target, target};

/// `features` は、ゲストで有効な拡張 ([`crate::probe`])。有効でない拡張の命令は None になり、kwemu が違法な命令にする
pub fn translatable(word: u32, features: Features) -> Option<Insn> {
    decode(word, features).filter(host::supports)
}

/// どこまで任せるか
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extent {
    /// 1 命令だけ
    One,
    /// 次に変換できる命令の前まで。1 つ目は必ず任せる
    Untranslated,
    /// 分岐まで。変換できる命令も、まだ任せる
    Cold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stretch {
    pub count: u64,
    /// 実行したコードの内容が変わるかもしれない
    pub changes_code: bool,
}

/// 続けて任せる命令の数。`words` は `pc` からの、同じページの命令で、`registers` は今の X0〜X30 と SP。
/// `reaches_code` は、その範囲への書き込みが、実行したページに届くかもしれないかを答える。
///
/// 任せる命令は、必ず `pc` のページに収まる。コードを変えうる命令の後は、続きが `words` と違うかもしれないため、そこで
/// 終わる。書く番地が途中の命令で決まるなら、その前で終わる。
pub fn stretch(
    pc: u64,
    words: &[u32],
    features: Features,
    extent: Extent,
    registers: &[u64; 32],
    mut reaches_code: impl FnMut(Target) -> bool,
) -> Stretch {
    // 前の命令が書いたレジスタ
    let mut written = 0;
    let end = |count, changes_code| Stretch {
        count: count as u64,
        changes_code,
    };
    for (index, word) in words.iter().enumerate() {
        let insn = decode(*word, features);
        let stop = match extent {
            Extent::One => true,
            Extent::Untranslated => insn.as_ref().is_some_and(host::supports),
            Extent::Cold => false,
        };
        if index > 0 && stop {
            return end(index, false);
        }
        let pc = pc.wrapping_add(4 * index as u64);
        let changes_code = match effect(pc, *word, insn.as_ref(), registers) {
            Effect::None => false,
            Effect::Unknown => true,
            Effect::Store { used, .. } if used & written != 0 => return end(index, false),
            Effect::Store { target, .. } => reaches_code(target),
        };
        let branches = matches!(
            insn,
            Some(
                Insn::Branch { .. }
                    | Insn::BranchIf { .. }
                    | Insn::CompareBranch { .. }
                    | Insn::TestBranch { .. }
                    | Insn::BranchRegister { .. }
                    | Insn::Syscall
            )
        );
        if changes_code || branches {
            return end(index + 1, changes_code);
        }
        written |= writes(*word, insn.as_ref());
    }
    end(words.len(), false)
}

/// 命令がコードを変えうるか
enum Effect {
    None,
    /// メモリに書く。番地は `used` のレジスタで決まる
    Store {
        target: Target,
        used: u32,
    },
    /// 範囲が分からないか、カーネルの書いたコードが見えるようになる
    Unknown,
}

/// レジスタの番号のビット。31 は SP
fn bit(reg: Reg) -> u32 {
    match reg {
        Reg::X(number) => 1 << number,
        Reg::Sp => 1 << 31,
        Reg::Zr => 0,
    }
}

/// 命令の、`at` ビット目からのレジスタの欄。31 は、SP のこともあると見なす
fn field(word: u32, at: u32) -> u32 {
    1 << (word >> at & 31)
}

/// 読み書きの命令の符号
fn is_access(word: u32) -> bool {
    word >> 27 & 1 == 1 && word >> 25 & 1 == 0
}

/// 番地が必ず `[Xn]` で、多くて 64 バイトの命令。排他アクセスと CAS、LD1〜LD4 と ST1〜ST4、LSE
fn uses_plain_base(word: u32) -> bool {
    word & 0x3f00_0000 == 0x0800_0000
        || word & 0xbe00_0000 == 0x0c00_0000
        || word & 0x3b20_0c00 == 0x3820_0000
}

/// [`uses_plain_base`] の命令が書く範囲
fn plain_base(word: u32, registers: &[u64; 32]) -> Effect {
    Effect::Store {
        target: Target {
            address: registers[(word >> 5 & 31) as usize],
            bytes: 64,
            write: true,
        },
        used: field(word, 5),
    }
}

fn effect(pc: u64, word: u32, insn: Option<&Insn>, registers: &[u64; 32]) -> Effect {
    const IC_IVAU: u32 = 0xd50b_7520;
    if word & !31 == IC_IVAU {
        return Effect::Unknown;
    }
    let used = match insn {
        Some(Insn::Access(Access { op, address, .. })) => match address {
            _ if *op != AccessOp::Store => return Effect::None,
            AddressMode::Offset { base, .. }
            | AddressMode::PreIndex { base, .. }
            | AddressMode::PostIndex { base, .. } => bit(*base),
            AddressMode::Indexed { base, index, .. } => bit(*base) | bit(*index),
            AddressMode::Literal { .. } => 0,
        },
        Some(Insn::ZeroBlock { address }) => bit(*address),
        Some(Insn::Exclusive {
            op: ExclusiveOp::Load,
            ..
        }) => return Effect::None,
        Some(Insn::Structure(Structure { load: true, .. })) => return Effect::None,
        Some(Insn::Structure(Structure { base, .. })) => bit(*base),
        // 有効でない LSE の命令も、ここに来る
        None if uses_plain_base(word) => return plain_base(word, registers),
        None if is_access(word) => return Effect::Unknown,
        None => return Effect::None,
        Some(
            Insn::Exclusive { base, .. }
            | Insn::Atomic { base, .. }
            | Insn::CompareSwap { base, .. },
        ) => bit(*base),
        // 命令を足したときに見落とさないように、書かない物も並べる
        Some(
            Insn::Data(_)
            | Insn::Float(_)
            | Insn::Vector(_)
            | Insn::FloatVector(_)
            | Insn::Crypto(_)
            | Insn::Address { .. }
            | Insn::Branch { .. }
            | Insn::BranchIf { .. }
            | Insn::CompareBranch { .. }
            | Insn::TestBranch { .. }
            | Insn::BranchRegister { .. }
            | Insn::Syscall
            | Insn::Nop
            | Insn::ReadSystem { .. }
            | Insn::WriteSystem { .. }
            | Insn::ClearExclusive,
        ) => return Effect::None,
    };
    match insn.and_then(|insn| target(registers, pc, insn)) {
        Some(target) => Effect::Store { target, used },
        None => Effect::Unknown,
    }
}

/// 命令が書くかもしれない汎用レジスタ。分岐の後には続けないため、BL の X30 は入れない
fn writes(word: u32, insn: Option<&Insn>) -> u32 {
    match insn {
        Some(Insn::Access(Access {
            op, data, address, ..
        })) => {
            let loaded = match data {
                _ if *op == AccessOp::Store => 0,
                DataRegisters::General(reg) => bit(*reg),
                DataRegisters::GeneralPair(first, second) => bit(*first) | bit(*second),
                DataRegisters::Vector(_) | DataRegisters::VectorPair(..) => 0,
            };
            let base = match address {
                AddressMode::PreIndex { base, .. } | AddressMode::PostIndex { base, .. } => {
                    bit(*base)
                }
                _ => 0,
            };
            loaded | base
        }
        Some(Insn::Structure(Structure { base, advance, .. })) => advance.map_or(0, |_| bit(*base)),
        // CMP など。31 は SP ではない
        Some(Insn::Data(Data::AddSub {
            set_flags: true,
            rd,
            ..
        })) => bit(*rd),
        Some(Insn::Nop) => 0,
        // 書き戻し、組、CASP の 2 つ目まで
        _ if is_access(word) => {
            let fields = [0, 5, 10, 16].map(|at| field(word, at));
            let second = |register: u32| register.rotate_left(1);
            fields.into_iter().fold(0, |all, one| all | one) | second(fields[0]) | second(fields[3])
        }
        // 他の命令が書く汎用レジスタは、Rd か Rt だけ
        _ => field(word, 0),
    }
}

#[cfg(test)]
mod tests;
