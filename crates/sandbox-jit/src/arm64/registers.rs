//! ホストのレジスタの割り当て。変換器、共通コード、検証器がここだけを見る。
//!
//! 割り当ては go-linux の `internal/translate/state.go` を元にする (`LICENSE-go-linux`)。手本が Go のために空ける X28 と
//! X29 は、よく使うゲストの SP と X29 に使う。
//!
//! ゲストのレジスタの多くは、同じ番号のホストのレジスタに置く ([`home`])。他は [`crate::state::State`] に置き、
//! 使う命令ごとに作業用のレジスタを通す。ゲストの NZCV は、ホストの NZCV に置く。
//!
//! X18 と SP は、機械語では読み書きしない。X18 は OS のために空けてある環境があり、SP は Rust のフレームを指す。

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

/// ゲストの SP を置くホストのレジスタ。他の [`home`] は、同じ番号になる
const STACK: Reg = Reg::X(28);

/// ゲストのレジスタ `guest` を置くホストのレジスタ。なければ None で、状態の欄に置く。
///
/// 機械語が動く間は、ホストのレジスタにある方だけが正しい。状態の欄には、共通コードが戻るときに書く。
pub const fn home(guest: Reg) -> Option<Reg> {
    match guest {
        Reg::X(0..=15 | 19..=23 | 29..=30) => Some(guest),
        Reg::Sp => Some(STACK),
        _ => None,
    }
}

/// ホストのレジスタ `host` が、いつもゲストの値を持つか ([`home`] の逆)
pub const fn holds_guest(host: Reg) -> bool {
    matches!(host, Reg::X(0..=15 | 19..=23 | 28..=30))
}
