//! ホストのレジスタの割り当て。変換器、共通コード、検証器がここだけを見る。
//!
//! 割り当ては go-linux の `internal/translate/state.go` と同じ (`LICENSE-go-linux`)。
//!
//! ゲストのレジスタの多くは、同じ番号のホストのレジスタに置く ([`home`])。他は [`crate::state::State`] に置き、
//! 使う命令ごとに作業用のレジスタを通す。ゲストの NZCV は、ホストの NZCV に置く。
//!
//! X18、X28、X29、SP は、機械語では読み書きしない。X18 は OS のために空けてある環境があり、X29 と SP は Rust のフレームを
//! 指す。

use crate::insn::Reg;

/// 状態 ([`crate::state::State`]) の基準を指す。書き換えない
pub const STATE: Reg = Reg::X(25);
/// 命令数の残り。課金と払い戻しだけで変える
pub const BUDGET: Reg = Reg::X(26);

/// 作業用のレジスタ。ブロックの始まりでは不定と見なす
pub const SCRATCH: [Reg; 4] = [Reg::X(16), Reg::X(17), Reg::X(24), Reg::X(27)];

/// 計算に使う、ホストの V レジスタの数。V0〜V7 で、どれも呼び出し規約では保存しなくてよい。1 命令の間だけ使う。
///
/// 番号の小さい物にするのは、2 バイトの要素を指定する掛け算が、V0〜V15 しか指定できないため
pub const VECTORS: u8 = 8;

/// [`crate::block::Stub::Exit`] に渡す理由
pub const REASON: Reg = SCRATCH[0];
/// 共通コードに渡す pc か番地 ([`crate::block::Stub`])
pub const ARGUMENT: Reg = SCRATCH[1];

/// ゲストのレジスタ `guest` を置く、同じ番号のホストのレジスタがあるか。
///
/// 機械語が動く間は、ホストのレジスタにある方だけが正しい。状態の欄には、共通コードが戻るときに書く。
pub const fn home(guest: Reg) -> bool {
    matches!(guest, Reg::X(0..=15 | 19..=23 | 30))
}
