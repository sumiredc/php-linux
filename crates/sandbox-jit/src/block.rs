//! 変換した 1 ブロックの形。変換器が作り、検証器が確かめ、実行ループが置いて動かす。
//!
//! go-linux の `internal/translate/translate.go` を手本にした (`LICENSE-go-linux`)。
//!
//! ブロックは、1 つのページの中の続いた命令で、長くても [`MAX_INSNS`] 個。次のどれかで終わる。
//!
//! - 必ず分岐する命令か SVC の後 ([`crate::insn::Insn::ends_block`])
//! - kwemu に任せる命令の前
//!
//! 条件分岐では終わらず、分岐しない側を続ける。機械語は次の順になる。
//!
//! 1. 命令数の残りから、ブロックの命令の数を引く。負になれば [`Stub::Budget`] で戻る
//! 2. 各命令。途中で外へ出る分岐は、実行しなかった命令の分を残りに戻す
//! 3. 次の pc へ。自分の先頭へ戻る分岐と、前の番地や別のページへの分岐は、先に割り込みを確かめる
//!
//! 途中で戻ったとき ([`Stub::Miss`] など) に、終えていない命令の分を戻すのは、実行ループの役目。
//!
//! 残りがブロックの途中で尽きるときは、1 命令ごとに 1 を引く版 ([`Translation::metered`]) を動かし、
//! kwemu と同じ命令で止める。

/// ブロックの命令の数の上限。kwemu が割り込みを確かめる間隔と同じ
pub const MAX_INSNS: usize = 64;

/// 変換した結果。位置は全て、`code` の中のバイト数で表す。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Translation {
    pub code: Vec<u8>,
    /// ゲストの命令の数。0 なら、最初の命令から kwemu に任せる
    pub insns: usize,
    /// 1 命令ごとに命令数を引く
    pub metered: bool,
    pub stubs: Vec<StubRef>,
    pub sites: Vec<Site>,
    pub links: Vec<LinkRef>,
}

/// 共通コードへの分岐。飛び先は、置く場所が決まってから書き込む
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StubRef {
    pub at: usize,
    pub stub: Stub,
}

/// 途中で実行ループに戻りうる場所と、そのゲストの命令
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Site {
    pub at: usize,
    /// ブロックの中の何番目の命令か
    pub insn: usize,
}

/// [`crate::state::LinkSlot`] を通る分岐。その番号 ([`crate::state::link_index`]) は、置くときに `at` に書き込む
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkRef {
    pub at: usize,
    /// 飛び先のゲストの pc
    pub pc: u64,
}

/// 全てのブロックで使う共通コード
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Stub {
    /// 理由と pc を受け取り、実行ループに戻る
    Exit,
    /// ゲストの pc を受け取り、その機械語へ飛ぶ。なければ戻る
    Dispatch,
    /// 残りが足りないブロックか、1 命令ごとに引く場所の番地を受け取り、[`ExitReason::Budget`] で戻る
    Budget,
    /// ブロックの番地を受け取り、[`ExitReason::LoopInterrupt`] で戻る
    LoopInterrupt,
    /// [`Site`] の番地を受け取り、[`ExitReason::Miss`] で戻る
    Miss,
    /// [`Site`] の番地を受け取り、[`ExitReason::Step`] で戻る
    Step,
    /// [`crate::state::link_index`] を受け取り、[`Stub::Dispatch`] と同じく飛び、次からは直接飛ぶようにつなぐ
    Unlinked,
}

/// 機械語から戻った理由。[`crate::state::EXIT_REASON`] に入り、`EXIT_PC` の意味を決める
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum ExitReason {
    /// 命令数の残りが足りない。ブロックか、1 命令ごとに引く場所の、ホストの番地
    Budget = 1,
    /// 割り込みのワードが 0 でない。次のゲストの pc
    Interrupt = 2,
    /// 機械語が見つからない。次のゲストの pc
    Lookup = 3,
    /// SVC を終えた。その次のゲストの pc
    Syscall = 4,
    /// TLB で外れた。[`Site`] の、ホストの番地
    Miss = 5,
    /// 自分の先頭へ戻る所で、割り込みのワードが 0 でない。ブロックの、ホストの番地
    LoopInterrupt = 6,
    /// 実行ループが 1 命令を実行する (揃っていない排他アクセスなど)。[`Site`] の、ホストの番地
    Step = 7,
}
