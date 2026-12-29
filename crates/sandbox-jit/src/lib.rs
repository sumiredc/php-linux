//! ゲストの A64 の命令をホストの機械語に変換する JIT (PRD §5.4)。
//!
//! カーネルとはワーカー (`sandbox-worker`) がつなぐ。まだ変換はせず、全ての命令を kwemu に任せる。

#![expect(
    dead_code,
    reason = "解読器と共通の型を使う側 (変換器、検証器、実行ループ) がまだない"
)]

mod block;
mod decode;
mod features;
mod insn;
mod state;
mod x86;

/// VM 1 つの JIT。
#[derive(Debug, Default)]
pub struct Jit;

/// 変換した結果のうち、使えなくなった物
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flush {
    /// アドレス空間が変わった。値は、最上位のページテーブルの物理アドレス
    AddressSpace(u64),
    All,
    /// ゲストの仮想アドレスの範囲。`end` は含まない
    Range {
        start: u64,
        end: u64,
    },
}

impl Jit {
    /// ゲストを動かす。`kwemu` は、同じ引数で元の `kw_run` を呼ぶ。
    ///
    /// `kwemu` は戻らないことがあり、そのときは、このフレームもデストラクターを動かさずに捨てられる。
    /// 呼ぶ間は、ロックや借用を持たないこと。
    pub fn run(&self, kwemu: impl FnOnce() -> u32) -> u32 {
        kwemu()
    }

    /// kwemu のフラッシュが済んだ後に呼ぶ。
    pub fn flush(&self, _flush: Flush) {
        // 変換した物を、まだ持たない
    }
}
