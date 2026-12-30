//! aarch64 の機械語。変換器、共通コード、検証器が使う。
//!
//! go-linux の `internal/translate` の `emit.go`、`stubs_unix_arm64.go`、`translate.go`、`verify.go` を手本にした
//! (`LICENSE-go-linux`)。
//!
//! ゲストもホストも A64 なので、ホストの命令も [`Insn`] で表す。ただし [`Reg`] の番号はホストのレジスタを指し、
//! ゲストのレジスタがどこにあるかは [`registers`] が決める。変換器はこの 2 つを混ぜない。
//!
//! 検証器は、変換器も [`asm`] も信用しない。[`asm`] とは別に書かれ、kwemu と突き合わせてある、ゲストの命令の解読
//! ([`crate::decode`]) で読み直す。
//!
//! 命令を足すときは、[`asm::encode`]、[`translate`]、[`verify`] と、それぞれのテストに足す。
//!
//! ホストの機械語を動かす所 (`stubs.rs` の出入口と同期) の他は、どちらの CPU でもコンパイルし、テストする。

use crate::features::Features;
use crate::insn::{Insn, Reg};

pub mod asm;
pub mod registers;
pub mod stubs;
pub mod translate;
pub mod verify;

/// DSB SY と ISB。無条件の分岐と RET の直後に置き、そのまま先へ進む投機実行 (straight-line speculation) を止める。
///
/// Arm の説明では、BR、BLR、RET などの後を止めるのは、SB か、この 2 つの組。SB は使えない CPU があるため、どの CPU にも
/// ある方を使う。どの経路でも、実際には届かない
pub const SPECULATION_BARRIER: [u32; 2] = [0xd503_3f9f, 0xd503_3fdf];

/// ホストの同じ命令を使う拡張。LSE は、普通の読み書きを並べるため要らない (`translate/atomic.rs`)
pub(crate) const NATIVE: Features = Features::from_bits(0b11_1101_1111);

/// [`NATIVE`] のうち、ホストにある物。ない物は、変換せずに kwemu に任せ、検証器も通さない。
///
/// `getauxval` で 1 度だけ調べ、結果を覚える。最初に呼ぶのは [`translate::detect_processor`] で、seccomp より前になる。
///
/// aarch64 でないホストでは、機械語を動かさずに形だけを確かめるため、全てあることにする
pub fn extensions() -> Features {
    #[cfg(feature = "fuzzing")]
    if let Some(extensions) = crate::fuzzing::extensions() {
        return extensions;
    }
    #[cfg(target_arch = "aarch64")]
    {
        static FOUND: std::sync::OnceLock<Features> = std::sync::OnceLock::new();
        *FOUND.get_or_init(detect)
    }
    #[cfg(not(target_arch = "aarch64"))]
    NATIVE
}

#[cfg(target_arch = "aarch64")]
fn detect() -> Features {
    use std::arch::is_aarch64_feature_detected as has;
    // std の "sha2" は SHA1 も、"sha3" は SHA512 も含む
    let found = [
        (has!("aes"), Features::AES),
        (has!("pmull"), Features::PMULL),
        (has!("sha2"), Features::SHA1),
        (has!("sha2"), Features::SHA2),
        (has!("crc"), Features::CRC32),
        (has!("sha3"), Features::SHA512),
        (has!("sha3"), Features::SHA3),
        (has!("jsconv") && flushes_to_inexact_zero(), Features::JSCVT),
        (has!("dotprod"), Features::DOTPROD),
    ];
    let missing = found.iter().filter(|(found, _)| !found);
    missing.fold(NATIVE, |features, (_, feature)| features.without(*feature))
}

/// 非正規化数を FZ で 0 にした FJCVTZS が、Arm ARM と kwemu のとおりに、Z を 0 にして IDC だけを立てるか。
///
/// 違う CPU があるため、go-linux の `jscvt_arm64.s` と同じく、動かして確かめる (`LICENSE-go-linux`)。FEAT_JSCVT のある
/// CPU でだけ呼ぶ
#[cfg(target_arch = "aarch64")]
fn flushes_to_inexact_zero() -> bool {
    let (flags, status): (u64, u64);
    // SAFETY: FPCR と FPSR は元に戻す。FJCVTZS W, D は、呼ぶ条件から、この CPU にある
    unsafe {
        std::arch::asm!(
            "mrs {control}, fpcr",
            "mrs {before}, fpsr",
            "msr fpcr, {flush}",
            "msr fpsr, xzr",
            "fmov d0, {one}",
            ".inst 0x1e7e0000 | {rd}", // fjcvtzs w16, d0
            "mrs {flags}, nzcv",
            "mrs {status}, fpsr",
            "msr fpcr, {control}",
            "msr fpsr, {before}",
            control = out(reg) _,
            before = out(reg) _,
            flush = in(reg) 1_u64 << 24,
            one = in(reg) 1_u64,
            flags = lateout(reg) flags,
            status = lateout(reg) status,
            rd = const 16,
            out("x16") _,
            out("v0") _,
            options(nomem, nostack),
        );
    }
    flags >> 30 & 1 == 0 && status & u64::from(crate::insn::FPSR_MASK) == 1 << 7
}

/// ゲストで有効な拡張 `guest` のうち、変換してよい物
pub fn usable(guest: Features) -> Features {
    usable_with(guest, extensions())
}

/// ホストの拡張が `host` のときの [`usable`]
pub fn usable_with(guest: Features, host: Features) -> Features {
    guest.without(NATIVE.without(host))
}
