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
//!
//! まだない物: 浮動小数点とベクトルの計算 (#64)。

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

/// ホストにもある、ゲストの命令のために使う拡張。ない物は、変換せずに kwemu に任せる。
///
/// CRC32 だけは、ホストの同じ命令がないと速くならない。LSE は、普通の読み書きを並べるため要らない (`translate/atomic.rs`)。
///
/// std は `getauxval` で 1 度だけ調べ、結果を覚える。最初に呼ぶのは [`crate::code::CodeArea::new`] で、seccomp より前になる
pub fn extensions() -> Features {
    #[cfg(target_arch = "aarch64")]
    if !std::arch::is_aarch64_feature_detected!("crc") {
        return Features::NONE;
    }
    Features::CRC32
}

/// ゲストで有効な拡張 `guest` のうち、変換してよい物
pub fn usable(guest: Features) -> Features {
    usable_with(guest, extensions())
}

/// ホストの拡張が `host` のときの [`usable`]
pub fn usable_with(guest: Features, host: Features) -> Features {
    if host.contains(Features::CRC32) {
        guest
    } else {
        guest.without(Features::CRC32)
    }
}
