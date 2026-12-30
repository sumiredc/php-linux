//! 検証器の対象に見せる口。検証器を呼ぶ所と、実行ループ、共通コードとの約束の値だけを出す。
//!
//! 復号と検証器の中身は出さない。使うと、同じ誤りを共有した解釈器が、検証器の欠陥を見逃す。

use std::ops::Range;

use super::{AARCH64, Cpu, EVERY, HOST, Host, X86_64};
pub use crate::block::{LinkRef, Site, Stub, StubRef, Translation};
use crate::block::{MAX_CODE as MAX, MAX_INSNS};
use crate::decode::decode;
use crate::features::Features;
use crate::insn::{Insn, Reg};
use crate::{arm64, state, x86};

/// [`crate::state::State`] の基準からの距離など。機械語が触ってよい物は、解釈器が自分で決める
pub mod layout {
    pub use crate::state::{
        COUNTER, EXIT_PC, EXIT_REASON, FLAGS, FP_CONTROL, FP_HOST, FP_STATUS, INTERRUPT_WORD,
        LINKS, MONITOR_ADDRESS, MONITOR_SIZE, MXCSR, SECOND_HITS, THREAD_POINTER, TLB, TLB_SETS,
        TLB_WAYS, VECTOR_REGISTERS,
    };

    /// X0 の位置。SP まで 8 バイトずつ並ぶ
    pub const REGISTERS: i32 = -(crate::state::BASE as i32);
}

pub const MAX_CODE: usize = MAX;

/// x86_64 で、ホストのレジスタに置くゲストのレジスタ (31 は SP) と、その番号
pub fn pins() -> impl Iterator<Item = (usize, usize)> {
    x86::registers::PINS.iter().map(|(guest, host)| {
        let number = match guest {
            Reg::X(number) => usize::from(*number),
            _ => 31,
        };
        (number, *host as usize)
    })
}

/// aarch64 で、ゲストのレジスタ (31 は SP) を置くホストのレジスタ
pub fn home(guest: u8) -> Option<u8> {
    let guest = if guest == 31 { Reg::Sp } else { Reg::X(guest) };
    match arm64::registers::home(guest)? {
        Reg::X(number) => Some(number),
        _ => None,
    }
}

/// 連結の番号 ([`crate::state::link_index`])
pub fn link_index(slot: u32) -> u32 {
    state::link_index(slot)
}

fn host(cpu: Cpu) -> Host {
    match cpu {
        Cpu::X86_64 => X86_64,
        Cpu::Aarch64 => AARCH64,
    }
}

/// `missing` ([`super::Block::missing`]) の拡張がない CPU で動かす物として、検証器に通す
pub fn verify(
    cpu: Cpu,
    missing: u64,
    pc: u64,
    translation: &Translation,
    metered: bool,
    links: Range<u32>,
) -> Result<(), String> {
    HOST.set(Some(missing));
    (host(cpu).verify)(pc, translation, metered, links)
}

/// 変換できる語だけを変換し、連結の番号を `link` から書く。1 つもなければ None
pub fn translate(
    cpu: Cpu,
    missing: u64,
    pc: u64,
    words: &[u32],
    metered: bool,
    link: u32,
) -> Option<Translation> {
    HOST.set(Some(missing));
    let host = host(cpu);
    let enabled: Features = (host.usable)(EVERY);
    let mut insns: Vec<Insn> = Vec::new();
    for word in words {
        let insn = decode(*word, enabled).filter(host.supports);
        insns.extend(insn);
        if insns.len() == MAX_INSNS || insn.is_some_and(|insn| insn.ends_block()) {
            break;
        }
    }
    if insns.is_empty() {
        return None;
    }
    let mut translation = (host.translate)(pc, &insns, metered);
    for (number, link) in (link..).zip(&translation.links) {
        let index = state::link_index(number);
        assert!((host.number_link)(&mut translation.code, link.at, index));
    }
    Some(translation)
}
