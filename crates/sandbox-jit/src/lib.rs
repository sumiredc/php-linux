//! ゲストの A64 の命令をホストの機械語に変換する JIT (PRD §5.4)。
//!
//! カーネルとはワーカー (`sandbox-worker`) がつなぐ。変換できる命令は機械語で、他は元の `kw_run` (kwemu) で動かす
//! (`engine.rs`)。
//!
//! 機械語を動かせるのは、x86_64 の Linux だけ。aarch64 では何も確保せず、全て kwemu に任せる。対応を足すときは、
//! `code.rs` が使う共通コードと出入口 (`x86/stubs.rs`)、検証器 (`x86/verify.rs`)、`engine.rs` が使う変換器
//! (`x86/translate.rs`) に当たる物を CPU ごとに選ぶ。

#![expect(
    dead_code,
    reason = "解読器、符号化、検証器には、変換器がまだ使わない物がある"
)]

mod block;
#[cfg(target_arch = "x86_64")]
mod blocks;
#[cfg(target_arch = "x86_64")]
mod code;
pub mod contract;
mod decode;
#[cfg(target_arch = "x86_64")]
mod engine;
mod features;
mod guest;
mod insn;
#[cfg(target_arch = "x86_64")]
mod lend;
mod probe;
mod state;
#[cfg(target_arch = "x86_64")]
mod tlb;
#[cfg(target_arch = "x86_64")]
mod versions;
mod x86;

use std::cell::Cell;
#[cfg(target_arch = "x86_64")]
use std::cell::RefCell;
use std::io;

pub use guest::Guest;

/// VM 1 つの JIT。
pub struct Jit {
    settings: Settings,
    stats: Cell<Stats>,
    /// kwemu を呼ぶ間は借りない ([`Jit::run`])
    #[cfg(target_arch = "x86_64")]
    engine: RefCell<engine::Engine>,
}

/// JIT を使う VM の RSS とアドレス空間が、使わない VM より増える量の上限 (バイト)
#[cfg(target_arch = "x86_64")]
pub const MEMORY_BYTES: usize = code::MEMORY_BYTES;
#[cfg(not(target_arch = "x86_64"))]
pub const MEMORY_BYTES: usize = 0;

/// [`MEMORY_BYTES`] のうち、非共有で書き込める量 (`RLIMIT_DATA` に数えられる)
#[cfg(target_arch = "x86_64")]
pub const DATA_BYTES: usize = code::DATA_BYTES;
#[cfg(not(target_arch = "x86_64"))]
pub const DATA_BYTES: usize = 0;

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
    /// 機械語に入った回数
    pub entered: u64,
    /// ブロックをつないだ回数。外してつなぎ直した分も入る
    pub linked: u64,
}

impl Jit {
    /// 実行できるメモリもここで確保する。rlimit と seccomp をかける前に呼ぶ。
    ///
    /// 確保できなければエラーにする。JIT なしで続けると、遅くなった理由が分からなくなるため。
    pub fn new(settings: Settings) -> io::Result<Self> {
        Ok(Self {
            settings,
            stats: Cell::default(),
            #[cfg(target_arch = "x86_64")]
            engine: RefCell::new(engine::Engine::new(settings, blocks::Limits::DEFAULT)?),
        })
    }

    /// 書いたばかりの機械語が動き、戻れるかを確かめる。ワーカーの、rlimit と seccomp のテストで使う。
    ///
    /// # Safety
    ///
    /// `interrupt_word` は読めること。読めなければ、機械語の中でアクセス違反になる。
    #[doc(hidden)]
    #[cfg(target_arch = "x86_64")]
    pub unsafe fn probe(&self, interrupt_word: *const u32, pc: u64) -> bool {
        // SAFETY: 呼び出し側の条件による
        unsafe { self.engine.borrow_mut().area.probe(interrupt_word, pc) }
    }

    pub fn stats(&self) -> Stats {
        self.stats.get()
    }

    /// `kw_run` の代わりにゲストを動かし、その戻り値になる出来事を返す。`kw_cpu` と `kw_regs` は、元の `kw_run` だけで
    /// 動かしたときと同じになる。
    ///
    /// `kwemu` は、`guest` と同じ引数で元の `kw_run` を呼び、その戻り値を返す。何度も呼ぶ。
    ///
    /// `kwemu` は戻らないことがあり、そのときは、このフレームもデストラクターを動かさずに捨てられる。
    /// 呼ぶ間は、ロックや借用を持たない。
    ///
    /// # Safety
    ///
    /// `guest` のメモリは、`kwemu` が使う物と同じで、[`Guest::new`] の条件を満たすこと。
    pub unsafe fn run(&self, guest: &Guest, kwemu: impl Fn() -> u32) -> u32 {
        #[cfg(target_arch = "x86_64")]
        if self.settings != Settings::NEVER
            && let Some(mut run) = engine::Run::begin(guest, &self.stats)
        {
            loop {
                // SAFETY: 呼び出し側の条件による。借用は、この文の終わりで手放す
                let next = unsafe { self.engine.borrow_mut().advance(guest, &mut run) };
                let kind = match next {
                    engine::Next::Event(kind) => return kind,
                    engine::Next::Kwemu => kwemu(),
                };
                let event = self.engine.borrow_mut().returned(guest, &mut run, kind);
                if let Some(kind) = event {
                    return kind;
                }
            }
        }
        self.pass(guest, kwemu)
    }

    /// ゲストで有効な拡張を調べる。[`Jit::run`] は、true が返るまで呼ばない。false なら、次の `kw_run` でやり直す。
    ///
    /// `kwemu` の条件は [`Jit::run`] と同じ。`flush` は、同じカーネルの、元の `kw_flush_tlb_all` を呼ぶ。
    ///
    /// # Safety
    ///
    /// [`Jit::run`] と同じ。
    pub unsafe fn prepare(
        &self,
        guest: &Guest,
        kwemu: impl Fn() -> u32,
        flush: impl Fn(),
    ) -> Result<bool, &'static str> {
        #[cfg(target_arch = "x86_64")]
        if self.settings != Settings::NEVER {
            let Some(features) = probe::probe(guest, kwemu, flush)? else {
                return Ok(false);
            };
            let mut engine = self.engine.borrow_mut();
            engine.features = features;
            engine.flush(Flush::All);
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = (guest, kwemu, flush);
        Ok(true)
    }

    /// 全て `kwemu` に任せ、命令の数だけを数える。条件は [`Jit::run`] と同じ。
    pub fn pass(&self, guest: &Guest, kwemu: impl Fn() -> u32) -> u32 {
        #[cfg(target_arch = "x86_64")]
        self.engine.borrow_mut().lose_track();
        let before = guest.icount();
        let kind = kwemu();
        let mut stats = self.stats.get();
        let retired = guest.icount().wrapping_sub(before);
        stats.kwemu = stats.kwemu.wrapping_add(retired);
        self.stats.set(stats);
        kind
    }

    /// kwemu のフラッシュが済んだ後に呼ぶ。
    ///
    /// 機械語は残るが、次に使う前に、今のページテーブルとコードに照らし直す (`engine.rs`)。
    pub fn flush(&self, flush: Flush) {
        #[cfg(target_arch = "x86_64")]
        self.engine.borrow_mut().flush(flush);
        #[cfg(not(target_arch = "x86_64"))]
        let _ = flush;
    }
}
