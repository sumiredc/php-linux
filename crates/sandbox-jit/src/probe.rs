//! ゲストで有効な拡張を調べる。
//!
//! 有効でない拡張の命令は `KW_EV_ILLEGAL` になるため、JIT が勝手に動かしてはならない。有効な拡張はカーネルが起動時に
//! 選び (`kw_set_isa`)、ゲストからは ID_AA64ISAR0_EL1 と ID_AA64ISAR1_EL1 で見える。そこで、最初にゲストを動かす前に、
//! それを読む短いコードを kwemu に実行させる。kwemu が使う値をそのまま読むため、版が変わっても食い違わない。
//!
//! コードは、これから動くページの先頭に少しの間だけ書く。レジスタ、`kw_cpu` の公開された欄、排他モニタ、書いた所を
//! 元に戻し、kwemu には覚えたコードを確かめ直させるので、カーネルからもゲストからも見えない。
//!
//! 同じ所で、JIT が使う kwemu の排他モニタの位置も確かめる ([`crate::contract::MONITOR_ADDRESS`])。

use crate::contract::*;
use crate::features::Features;
use crate::guest::{Guest, Permission};

const PAGE: u64 = 4096;

/// X3 はページの先頭
const PROGRAM: [u32; 4] = [
    0xd538_0600, // mrs x0, ID_AA64ISAR0_EL1
    0xd538_0621, // mrs x1, ID_AA64ISAR1_EL1
    0xc87f_1462, // ldxp x2, x5, [x3]
    0xd503_3f5f, // clrex
];

/// 有効な拡張。今は調べられなければ None で、次の `kw_run` でやり直す。
///
/// `kwemu` は `guest` と同じ引数で元の `kw_run` を、`flush` は元の `kw_flush_tlb_all` を呼ぶ。
pub fn probe(
    guest: &Guest,
    kwemu: impl Fn() -> u32,
    flush: impl Fn(),
) -> Result<Option<Features>, &'static str> {
    if !guest.is_valid() {
        return Ok(None);
    }
    // SAFETY: Guest が範囲を確かめた
    let interrupted = guest
        .interrupt_word()
        .is_none_or(|word| unsafe { word.read_volatile() != 0 });
    let start = guest.regs(PC) & !(PAGE - 1);
    let page = guest
        .page(start)
        .filter(|page| page.allows(Permission::Execute) && page.allows(Permission::Read));
    let Some(page) = page.filter(|_| !interrupted) else {
        return Ok(None);
    };

    let saved = guest.save(page.address);
    guest.write_code(page.address, &PROGRAM);
    // 前の項目と、覚えたコードを使わせない
    flush();
    guest.set_regs(PC, start);
    guest.set_regs(8 * 3, start);
    let run = |insns| {
        guest.set_cpu(BUDGET, insns);
        (kwemu(), guest.cpu(BUDGET))
    };
    let monitor = || (guest.cpu(MONITOR_ADDRESS), guest.monitor_size());
    let first = run(3);
    let (opened, values) = (monitor(), [guest.regs(0), guest.regs(8)]);
    let second = run(1);
    let closed = monitor();
    guest.restore(page.address, &saved);
    flush();

    if [first.0, second.0].contains(&KIND_INTERRUPTED) {
        return Ok(None);
    }
    if (first, second) != ((KIND_BUDGET, 0), (KIND_BUDGET, 0)) {
        return Err("kwemu が ID レジスタを読めない");
    }
    if (opened, closed) != ((start, 16), (u64::MAX, 16)) {
        return Err("kwemu の排他モニタの場所が想定と違う");
    }
    Ok(Some(Features::from_registers(values[0], values[1])))
}
