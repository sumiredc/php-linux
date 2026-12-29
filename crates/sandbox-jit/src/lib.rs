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

use std::cell::Cell;

/// VM 1 つの JIT。
#[derive(Debug, Default)]
pub struct Jit {
    settings: Settings,
    stats: Cell<Stats>,
}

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

/// 変換のしかた。どの値でも、ゲストの結果は変わらない。利用者には選ばせない。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// 何回目の実行からブロックを変換するか。それまでは kwemu で動かす。1 なら初回から、0 なら変換しない
    pub translate_from: u32,
}

impl Settings {
    /// 初回の実行から変換する。1 度しか動かないコードも変換器に通す、テスト用の設定
    pub const FIRST_RUN: Self = Self { translate_from: 1 };
    /// 全て kwemu で動かす。変換したことを確かめる仕組みの、テスト用の設定
    pub const NEVER: Self = Self { translate_from: 0 };
}

impl Default for Settings {
    /// 1、2 度しか動かないコードが多いため、変換の手間に見合う物だけを変換する。値は go-linux の x86_64 と同じ
    fn default() -> Self {
        Self { translate_from: 4 }
    }
}

/// VM を作ってからの合計
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// 変換した機械語で実行したゲストの命令の数
    pub translated: u64,
    /// kwemu で実行したゲストの命令の数
    pub kwemu: u64,
    /// 検証器が通さなかったブロックの数。0 でなければ変換器の不具合
    pub refused: u64,
}

impl Jit {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            stats: Cell::default(),
        }
    }

    pub fn stats(&self) -> Stats {
        self.stats.get()
    }

    /// ゲストを動かす。`kwemu` は、同じ引数で元の `kw_run` を呼び、その戻り値と、実行した命令の数を返す。
    ///
    /// `kwemu` は戻らないことがあり、そのときは、このフレームもデストラクターを動かさずに捨てられる。
    /// 呼ぶ間は、ロックや借用を持たないこと。
    pub fn run(&self, kwemu: impl FnOnce() -> (u32, u64)) -> u32 {
        let (event, retired) = kwemu();
        let mut stats = self.stats.get();
        stats.kwemu += retired;
        self.stats.set(stats);
        event
    }

    /// kwemu のフラッシュが済んだ後に呼ぶ。
    pub fn flush(&self, _flush: Flush) {
        // 変換した物を、まだ持たない
    }
}
