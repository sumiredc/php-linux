//! 機械語が使うメモリの配置。
//!
//! go-linux の `internal/translate/state.go` を手本にした (`LICENSE-go-linux`)。欄を足すときは、
//! [`State::reserved`] の場所を使う。ただし、手本の aarch64 用のページの
//! キャッシュは基準の手前に並ぶため、使うなら [`State`] の先頭に足し、[`BASE`] もその分だけ変える。
//!
//! 機械語は、[`State`] の先頭から [`BASE`] バイト先を指す基準のレジスタを 1 つ、実行中ずっと持つ。
//! 位置は全て、そこからの距離で表す。よく使う欄が近くに集まり、短い命令で届く。
//!
//! | 位置 | 中身 | 変換したブロックの権限 |
//! | --- | --- | --- |
//! | [`register`] | X0〜X30 と SP | 読み書き。ゲストの値だけを書く |
//! | [`THREAD_POINTER`]、[`FLAGS`]、[`MONITOR_ADDRESS`]、[`MONITOR_SIZE`]、[`FP_CONTROL`]、[`FP_STATUS`] | ゲストの状態 | 同上 |
//! | [`MXCSR`] | 入るときに読み込む値と、出たときの値 | 読むのと、今の値を STMXCSR で書くだけ |
//! | [`FP_HOST`] | 入るときに読み込む値と、出たときの値 | 触らない ([`crate::arm64::stubs::enter`] が使う) |
//! | [`SECOND_HITS`] | TLB の組の 2 つ目に当たる回数の残り | 読み書き |
//! | [`INTERRUPT_WORD`]、[`COUNTER`]、[`VECTOR_REGISTERS`] | 実行ループが入る前に置く値 | 読むだけ |
//! | [`EXIT_REASON`]、[`EXIT_PC`]、[`LINK_SLOT`]、[`LINKED_COUNT`] | 共通コードと実行ループの受け渡し | 触らない |
//! | [`TLB`] | 番地の変換 | 読むだけ |
//! | [`JUMP_CACHE`]、[`LINKED`]、[`EPOCHS`] | 次のブロックの探索 | 触らない (共通コードが使う) |
//! | [`LINKS`] | 連結の表 | ここを通って飛ぶだけ |
//!
//! ホストの番地が入る欄 ([`INTERRUPT_WORD`]、[`VECTOR_REGISTERS`]、[`TLB`]、[`JUMP_CACHE`]、[`LINKS`] など)
//! の値を、ゲストのレジスタとメモリに書いてはならない。

use std::mem::offset_of;
use std::ptr::NonNull;

use crate::insn::Reg;

/// 基準のレジスタが指す、[`State`] の中の位置
pub const BASE: usize = 256;

pub const TLB_SETS: usize = 1 << 10;
pub const TLB_WAYS: usize = 2;
pub const JUMP_ENTRIES: usize = 1 << 16;
pub const LINKED_ENTRIES: usize = 1 << 12;
pub const EPOCH_ENTRIES: usize = 1 << 16;

/// 版は 1〜この値にする。0 は不明を表し、0xffff は [`INVALID_TAG`] と一致しうる (0xfffe も手本に合わせて空ける)
pub const MAX_VERSION: u16 = 0xfffd;

/// TLB とジャンプキャッシュの空きを表す。TLB のタグはページ番号なので、一致しない。ジャンプキャッシュでは、
/// [`jump_tag`] の条件を守る限り一致しない
pub const INVALID_TAG: u64 = u64::MAX;

/// 閉じた排他モニタの番地
pub const CLOSED_MONITOR: u64 = u64::MAX;

/// 先頭は 64 バイト (キャッシュの 1 行) に揃える。すぐ後ろに [`LinkSlot`] の配列が続き、その数はコード領域の
/// 大きさから決まる。
///
/// 全て 0 の状態では、表の空きが番地 0 と一致してしまう。必ず [`State::init`] で作る。
#[repr(C, align(64))]
pub struct State {
    /// [`register`] の順に並ぶ
    pub registers: [u64; 32],

    /// TPIDR_EL0
    pub thread_pointer: u64,
    /// 割り込みのワード (`irq_pending`) の、ホストの番地
    pub interrupt_word: u64,
    /// 機械語から戻った理由 ([`crate::block::ExitReason`])
    pub exit_reason: u64,
    /// 意味は `exit_reason` による
    pub exit_pc: u64,
    /// ゲストの NZCV。形式はホストの CPU ごとに変換器が決める (x86_64 では LAHF と SETO の結果、aarch64 では NZCV そのまま)
    pub flags: u64,
    /// `kw_regs` の V0 の、ホストの番地。ベクトルレジスタは移さず、`kw_regs` の物を直接使う
    pub vector_registers: u64,
    /// 共通コードが、今つなごうとしている [`LinkSlot`] の番地を控える
    pub link_slot: u64,
    /// `linked` に控えた数。`LINKED_ENTRIES` で止まり、そのときは実行ループが全ての [`LinkSlot`] を調べる。
    ///
    /// 0 に戻してよいのは、控えた連結を実行ループが引き取るか [`crate::block::Stub::Unlinked`] に戻した後か、
    /// 機械語を全て捨てるときだけ。先に捨てると、別のページへの連結を外せず、古いコードへ飛び続ける
    pub linked_count: u64,
    /// 排他モニタの番地。閉じていれば [`CLOSED_MONITOR`]
    pub monitor_address: u64,
    /// 排他モニタの大きさ (バイト)。閉じるときも残す。STXR は、番地と大きさだけを比べる。閉じた後に
    /// 番地 2^64 - 1 へ STXRB すると、kwemu は最後の大きさが 1 なら書こうとしてフォールトし、違えば失敗にする
    pub monitor_size: u64,
    /// `kw_cpu` の `icount` と、入るときに渡した命令数の残りの和。CNTVCT_EL0 は、ここから今の残りと、
    /// ブロックの先頭でまとめて課金したがまだ終えていない命令の数を引いた値になる
    pub counter: u64,
    /// ゲストの FPCR
    pub fp_control: u64,
    /// ゲストの FPSR。機械語で起きた分は MXCSR (aarch64 では FPSR) にあり、出た後に実行ループが足す
    pub fp_status: u64,
    /// 機械語が動く間の MXCSR ([`crate::x86::stubs::enter`])。下位 4 バイトだけを使う
    pub mxcsr: u64,
    /// aarch64 だけが使う。入るときは、ホストの FPCR に入れる値。出たときは、機械語で起きた分の FPSR
    /// ([`crate::arm64::stubs::enter`])
    pub fp_host: u64,
    /// aarch64 だけが使う。TLB の組の 2 つ目に、あと何回当たったら戻るか。負なら次で戻る。戻ると、実行ループが 2 つの
    /// 順を入れ替える ([`crate::tlb::Tlb::fill`])。頻度を決めるだけで、何が入っていてもよい
    pub second_hits: u64,
    pub reserved: [u64; 16],

    /// [`tlb_set`] で引く
    pub tlb: [[TlbEntry; TLB_WAYS]; TLB_SETS],
    /// [`jump_entry`] と、それに [`JUMP_SECOND_WAY`] を XOR した場所のどちらかにある
    pub jump_cache: [JumpEntry; JUMP_ENTRIES],
    /// 実行ループが最後に調べてから、共通コードがつないだ [`LinkSlot`] の番地
    pub linked: [u64; LINKED_ENTRIES],
    /// [`EPOCHS`] を 2^15 の倍数に揃え、aarch64 の共通コードが 1 命令で足せるようにする。
    /// 前の 3 つの表は 2^15 の倍数の大きさなので、余るのは [`TLB`] の位置の分だけ
    padding: [u8; (1 << 15) - 256],
    /// 仮想ページ ([`epoch_entry`]) が今持つコードの版 ([`epoch`])。不明なら 0 で、どのブロックとも一致しない
    pub epochs: [u64; EPOCH_ENTRIES],
}

/// ページの番地の変換。
///
/// 組は、アクセスの最初のバイトのページ番号で選ぶ。タグは、最後のバイトのページ番号と比べる。
/// そのため、2 つのページにまたがるアクセスは必ず外れる。
///
/// 空きのページは 0 にする。CPU がタグの比較の結果を待たずに先へ進んでも、ホストの低い番地にしか届かない。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TlbEntry {
    pub read_tag: u64,
    /// 読めるページの、ホストの番地
    pub read_page: u64,
    pub write_tag: u64,
    /// 書けるページの、ホストの番地
    pub write_page: u64,
}

impl TlbEntry {
    pub const EMPTY: Self = Self {
        read_tag: INVALID_TAG,
        read_page: 0,
        write_tag: INVALID_TAG,
        write_page: 0,
    };
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JumpEntry {
    /// [`jump_tag`] の値
    pub tag: u64,
    /// 機械語のホストの番地
    pub code: u64,
}

impl JumpEntry {
    /// 消した機械語へ、投機実行でも飛ばないよう、番地も消す
    pub const EMPTY: Self = Self {
        tag: INVALID_TAG,
        code: 0,
    };
}

/// ブロックから別のブロックへの連結
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkSlot {
    /// 飛び先の機械語。つなぐまでは、共通コードの [`crate::block::Stub::Unlinked`]
    pub code: u64,
    /// 飛び先のゲストの pc
    pub pc: u64,
}

const fn at(offset: usize) -> i32 {
    offset as i32 - BASE as i32
}

pub const THREAD_POINTER: i32 = at(offset_of!(State, thread_pointer));
pub const INTERRUPT_WORD: i32 = at(offset_of!(State, interrupt_word));
pub const EXIT_REASON: i32 = at(offset_of!(State, exit_reason));
pub const EXIT_PC: i32 = at(offset_of!(State, exit_pc));
pub const FLAGS: i32 = at(offset_of!(State, flags));
pub const VECTOR_REGISTERS: i32 = at(offset_of!(State, vector_registers));
pub const LINK_SLOT: i32 = at(offset_of!(State, link_slot));
pub const LINKED_COUNT: i32 = at(offset_of!(State, linked_count));
pub const MONITOR_ADDRESS: i32 = at(offset_of!(State, monitor_address));
pub const MONITOR_SIZE: i32 = at(offset_of!(State, monitor_size));
pub const COUNTER: i32 = at(offset_of!(State, counter));
pub const FP_CONTROL: i32 = at(offset_of!(State, fp_control));
pub const FP_STATUS: i32 = at(offset_of!(State, fp_status));
pub const MXCSR: i32 = at(offset_of!(State, mxcsr));
pub const FP_HOST: i32 = at(offset_of!(State, fp_host));
pub const SECOND_HITS: i32 = at(offset_of!(State, second_hits));
pub const TLB: i32 = at(offset_of!(State, tlb));
pub const JUMP_CACHE: i32 = at(offset_of!(State, jump_cache));
pub const LINKED: i32 = at(offset_of!(State, linked));
pub const EPOCHS: i32 = at(offset_of!(State, epochs));
/// [`State`] の直後に続く [`LinkSlot`] の配列
pub const LINKS: i32 = at(size_of::<State>());

const _: () = assert!(EPOCHS % (1 << 15) == 0);

/// 全ての例外を止め、一番近い値に丸め、フラグは空。Rust と C が前提にする値でもある
pub const MXCSR_DEFAULT: u32 = 0x1f80;

/// ゲストのレジスタの位置。XZR にはない
pub const fn register(reg: Reg) -> Option<i32> {
    match reg {
        Reg::X(n) => {
            assert!(n <= 30);
            Some(at(n as usize * 8))
        }
        Reg::Sp => Some(at(31 * 8)),
        Reg::Zr => None,
    }
}

/// TLB の組の番号。`page` は仮想ページ番号
pub const fn tlb_set(page: u64) -> usize {
    page as usize % TLB_SETS
}

/// [`State::jump_cache`] の番号と XOR すると、同じ組のもう一方になる
pub const JUMP_SECOND_WAY: usize = JUMP_ENTRIES / 2;

/// ジャンプキャッシュの 1 つ目の番号。256 KiB ずつ離れたコードが同じ場所に集まらないよう、上位のビットを混ぜる
pub const fn jump_entry(pc: u64) -> usize {
    ((pc ^ pc >> JUMP_ENTRIES.ilog2()) >> 2) as usize % JUMP_ENTRIES
}

/// [`State::epochs`] の番号。`page` は仮想ページ番号
pub const fn epoch_entry(page: u64) -> usize {
    page as usize % EPOCH_ENTRIES
}

/// [`State::epochs`] に置く値
pub const fn epoch(version: u16) -> u64 {
    assert!(1 <= version && version <= MAX_VERSION);
    (version as u64) << 48
}

/// ジャンプキャッシュのタグ。`epoch` は [`State::epochs`] の値。
///
/// 2^48 以上の pc は、版のビットと混ざり、[`INVALID_TAG`] とも一致しうるため、引いてはならない。
pub const fn jump_tag(pc: u64, epoch: u64) -> Option<u64> {
    if pc >> 48 == 0 {
        Some(pc ^ epoch)
    } else {
        None
    }
}

/// [`LinkSlot`] を機械語が指すときの番号。番地は、基準のレジスタ + 8 × この値になる
pub const fn link_index(slot: u32) -> u32 {
    LINKS as u32 / 8 + 2 * slot
}

impl State {
    /// 0 で埋めた領域を、使える状態にする。[`State`] を作る唯一の入口で、後ろの [`LinkSlot`] の表には触らない。
    ///
    /// 機械語も同じ領域を書き換えるため、返した参照は、機械語を動かす前に手放す。その後は、機械語が
    /// 止まっている間だけ、`zeroed` から作り直す。[`LinkSlot`] の表も、この参照からではなく、領域全体の
    /// ポインターからたどる。
    ///
    /// # Safety
    ///
    /// `zeroed` は [`State`] の大きさと境界を満たし、全て 0 で、読み書きできること。`'a` の間、その領域が
    /// 有効で、他から触られないこと。
    pub unsafe fn init<'a>(mut zeroed: NonNull<Self>) -> &'a mut Self {
        // SAFETY: 整数だけなので、全て 0 でも正しい。他は呼び出し側の条件による
        let state = unsafe { zeroed.as_mut() };
        // 他の欄は 0 のままでよい。epochs には触らず、使うまでメモリを消費させない
        state.clear_tlb();
        state.clear_jump_cache();
        state.close_monitor();
        // 0 のままでは、浮動小数点の例外が止まらない
        state.mxcsr = MXCSR_DEFAULT.into();
        state
    }

    /// 排他モニタを閉じる。大きさを残す理由は `monitor_size` にある
    pub fn close_monitor(&mut self) {
        self.monitor_address = CLOSED_MONITOR;
    }

    pub fn clear_tlb(&mut self) {
        self.tlb.fill([TlbEntry::EMPTY; TLB_WAYS]);
    }

    pub fn clear_jump_cache(&mut self) {
        self.jump_cache.fill(JumpEntry::EMPTY);
    }

    /// `pc` のページが今持つ版の、`pc` から始まる機械語を、共通コードが見つけられるようにする。
    ///
    /// # Panics
    ///
    /// 版が不明なとき。入れると、版の不明な別の内容からも見つかる。
    pub fn cache_jump(&mut self, pc: u64, code: u64) {
        let epoch = self.epochs[epoch_entry(pc >> 12)];
        assert_ne!(epoch, 0);
        let Some(tag) = jump_tag(pc, epoch) else {
            return;
        };
        let entry = JumpEntry { tag, code };
        let first = jump_entry(pc);
        let second = first ^ JUMP_SECOND_WAY;
        if self.jump_cache[second].tag == tag {
            self.jump_cache[second] = entry;
            return;
        }
        // 前の物は、もう一方に移す。どちらの場所も、同じ組から引ける
        if ![tag, INVALID_TAG].contains(&self.jump_cache[first].tag) {
            self.jump_cache[second] = self.jump_cache[first];
        }
        self.jump_cache[first] = entry;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 機械語に埋め込まれるため、変えるときは変換器、共通コード、検証器も見直す。
    #[test]
    fn the_layout_is_fixed() {
        assert_eq!(register(Reg::X(0)), Some(-256));
        assert_eq!(register(Reg::X(30)), Some(-16));
        assert_eq!(register(Reg::Sp), Some(-8));
        assert_eq!(register(Reg::Zr), None);
        let fields = [
            THREAD_POINTER,
            INTERRUPT_WORD,
            EXIT_REASON,
            EXIT_PC,
            FLAGS,
            VECTOR_REGISTERS,
            LINK_SLOT,
            LINKED_COUNT,
            MONITOR_ADDRESS,
            MONITOR_SIZE,
            COUNTER,
            FP_CONTROL,
            FP_STATUS,
            MXCSR,
            FP_HOST,
            SECOND_HITS,
        ];
        for (index, offset) in fields.into_iter().enumerate() {
            assert_eq!(offset, 8 * index as i32);
        }
        assert_eq!(TLB, 0x100);
        assert_eq!(JUMP_CACHE, 0x1_0100);
        assert_eq!(LINKED, 0x11_0100);
        assert_eq!(EPOCHS, 0x12_0000);
        assert_eq!(LINKS, 0x1a_0000);

        assert_eq!(offset_of!(TlbEntry, read_tag), 0);
        assert_eq!(offset_of!(TlbEntry, read_page), 8);
        assert_eq!(offset_of!(TlbEntry, write_tag), 16);
        assert_eq!(offset_of!(TlbEntry, write_page), 24);
        assert_eq!(offset_of!(JumpEntry, tag), 0);
        assert_eq!(offset_of!(JumpEntry, code), 8);
        assert_eq!(offset_of!(LinkSlot, code), 0);
        assert_eq!(offset_of!(LinkSlot, pc), 8);
        assert_eq!(size_of::<TlbEntry>(), 32);
        assert_eq!(size_of::<JumpEntry>(), 16);
        assert_eq!(size_of::<LinkSlot>(), 16);
        // TLB の 1 組が、キャッシュの 1 行に収まる
        assert_eq!(offset_of!(State, tlb) % align_of::<State>(), 0);
    }

    #[test]
    fn indexes_stay_in_their_tables() {
        for address in [0, 4, 0x40_0000, (1 << 48) - 4, u64::MAX] {
            assert!(tlb_set(address >> 12) < TLB_SETS);
            assert!(epoch_entry(address >> 12) < EPOCH_ENTRIES);
            assert!(jump_entry(address) < JUMP_ENTRIES);
        }
        assert_eq!(jump_entry(0x40_1008), 0x402 ^ 0x40 >> 2);
        assert_ne!(jump_entry(0x40_0000), jump_entry(0x44_0000));
        for slot in [0, 1, 1 << 20] {
            assert_eq!(8 * link_index(slot), LINKS as u32 + 16 * slot);
        }
    }

    /// 引いてよい pc と版の組み合わせは、空きのタグにも、版が不明なページにも一致しない。
    #[test]
    fn no_block_has_the_tag_of_an_empty_entry() {
        let last = (1 << 48) - 1; // 揃っていない pc も、BR で届く
        for pc in [0, 4, last - 3, last] {
            let unknown = jump_tag(pc, 0).unwrap();
            assert_ne!(unknown, INVALID_TAG);
            for version in [1, 2, MAX_VERSION] {
                let tag = jump_tag(pc, epoch(version)).unwrap();
                assert_ne!(tag, INVALID_TAG);
                assert_ne!(tag, unknown);
                assert_eq!((tag >> 48, tag & last), (u64::from(version), pc));
            }
        }
        // 条件を外すと一致する
        assert_eq!(jump_tag(last, 0xffff << 48), Some(INVALID_TAG));
        for pc in [1 << 48, 1 << 56, u64::MAX] {
            assert_eq!(jump_tag(pc, 0), None);
        }
    }

    #[test]
    fn versions_outside_the_range_are_refused() {
        for version in [0, MAX_VERSION + 1, u16::MAX] {
            assert!(std::panic::catch_unwind(|| epoch(version)).is_err());
        }
    }

    #[test]
    fn an_initialized_state_matches_nothing() {
        /// 実際の領域と同じく、後ろに連結の表が続く
        #[repr(C)]
        struct Region {
            state: State,
            links: [LinkSlot; 2],
        }
        assert_eq!(at(offset_of!(Region, links)), LINKS);

        // SAFETY: 整数だけで、全て 0 でも正しい
        let mut region = unsafe { Box::<Region>::new_zeroed().assume_init() };
        // SAFETY: 0 で埋めた領域で、この参照を使う間は他から触らない
        let state = unsafe { State::init(NonNull::from(&mut region.state)) };
        for entry in state.tlb.as_flattened() {
            assert_eq!(*entry, TlbEntry::EMPTY);
            assert!(entry.read_tag > u64::MAX >> 12 && entry.write_tag > u64::MAX >> 12);
        }
        assert!(
            state
                .jump_cache
                .iter()
                .all(|entry| *entry == JumpEntry::EMPTY)
        );
        assert_eq!(state.monitor_address, CLOSED_MONITOR);
        assert!(state.epochs.iter().all(|epoch| *epoch == 0));
        assert_eq!(state.linked_count, 0);
        assert_eq!(state.mxcsr, 0x1f80);
        assert_eq!(region.links, [LinkSlot { code: 0, pc: 0 }; 2]);
    }

    /// 組の 2 つに入る。同じ番地と版の物は、どちらの場所にあっても置き換え、2 つにしない。
    #[test]
    fn jump_entries_share_a_set() {
        // SAFETY: 整数だけで、全て 0 でも正しい
        let mut state = unsafe { Box::<State>::new_zeroed().assume_init() };
        state.clear_jump_cache();
        // 同じ組の 3 つ。2 つ目は、1 つ目の場所が違う
        let first = 0x40_0000;
        let second = first ^ (JUMP_SECOND_WAY as u64) << 2;
        let third = first ^ 1 << 18 ^ 1 << 34 ^ 1 << 2;
        let set = |pc| jump_entry(pc) & (JUMP_SECOND_WAY - 1);
        assert_eq!([set(second), set(third)], [set(first); 2]);
        assert_ne!(jump_entry(first), jump_entry(second));
        for pc in [first, second, third] {
            state.epochs[epoch_entry(pc >> 12)] = epoch(7);
        }
        let found = |state: &State, pc| {
            let tag = jump_tag(pc, epoch(7)).unwrap();
            let codes: Vec<_> = state
                .jump_cache
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.tag == tag)
                .map(|(index, entry)| {
                    assert!([0, JUMP_SECOND_WAY].contains(&(index ^ jump_entry(pc))));
                    entry.code
                })
                .collect();
            assert!(codes.len() <= 1);
            codes.first().copied()
        };
        for (pc, code, expected) in [
            (first, 1, [Some(1), None, None]),
            (second, 2, [Some(1), Some(2), None]),
            (first, 3, [Some(3), Some(2), None]),
            (first, 4, [Some(4), Some(2), None]),
            (second, 5, [Some(4), Some(5), None]),
            (third, 6, [None, Some(5), Some(6)]),
        ] {
            state.cache_jump(pc, code);
            let all = [first, second, third].map(|pc| found(&state, pc));
            // 3 つ目は、組のどちらかを追い出す
            if pc == third {
                assert_eq!(all[2], Some(6));
                assert_eq!(all.iter().flatten().count(), 2);
            } else {
                assert_eq!(all, expected, "{pc:#x}");
            }
        }
        // 2^48 以上は入れない
        state.epochs[0] = epoch(1);
        let before = state.jump_cache;
        state.cache_jump(1 << 48, 9);
        assert!(state.jump_cache == before);
    }

    /// 版の不明なページのブロックは、入れられない。
    #[test]
    #[should_panic]
    fn unknown_pages_are_not_cached() {
        // SAFETY: 整数だけで、全て 0 でも正しい
        let mut state = unsafe { Box::<State>::new_zeroed().assume_init() };
        state.cache_jump(0x40_0000, 1);
    }

    /// フラッシュで使う処理は、連結の控えに触らない。
    #[test]
    fn flushing_keeps_the_notes_of_links() {
        // SAFETY: 整数だけで、全て 0 でも正しい
        let mut state = unsafe { Box::<State>::new_zeroed().assume_init() };
        state.linked_count = 3;
        state.monitor_size = 8;
        state.clear_tlb();
        state.clear_jump_cache();
        state.close_monitor();
        assert_eq!((state.linked_count, state.monitor_size), (3, 8));
    }
}
