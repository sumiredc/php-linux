//! ホストのレジスタの割り当て。変換器、共通コード、検証器がここだけを見る。
//!
//! go-linux の `internal/translate` の `x86pins.go` と `x86stubs.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 他のレジスタは、ブロックが自由に使う。ただし RSP と RBP は、ブロックでは読み書きしない。

use super::Gpr;
use crate::insn::Reg;

/// 状態 ([`crate::state::State`]) の基準を指す。書き換えない
pub const STATE: Gpr = Gpr::R15;
/// 命令数の残り。課金と払い戻しだけで変える
pub const BUDGET: Gpr = Gpr::R14;

/// 共通コードに渡す pc、番地、連結の番号 ([`crate::block::Stub`])
pub const ARGUMENT: Gpr = Gpr::Rcx;
/// [`crate::block::Stub::Exit`] に渡す理由
pub const REASON: Gpr = Gpr::Rax;

/// 機械語が動く間、ホストのレジスタに置くゲストのレジスタ。
///
/// ブロックの先頭と、次のブロックへ進む所 (連結、[`crate::block::Stub::Dispatch`]、自分の先頭) で、状態の欄と
/// 同じ値を持つ。書くときは両方に書く。実行ループに戻る所では、状態の欄だけを使う。
pub const PINS: [(Reg, Gpr); 5] = [
    (Reg::X(0), Gpr::Rbx),
    (Reg::Sp, Gpr::R12),
    (Reg::X(1), Gpr::R13),
    (Reg::X(2), Gpr::R10),
    (Reg::X(3), Gpr::R11),
];
