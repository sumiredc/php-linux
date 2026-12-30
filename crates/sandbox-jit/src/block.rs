//! 変換した 1 ブロックの形。変換器が作り、検証器が確かめ、実行ループが置いて動かす。
//!
//! go-linux の `internal/translate/translate.go` を手本にした (`LICENSE-go-linux`)。
//!
//! ブロックは、1 つのページの中の続いた命令で、長くても [`MAX_INSNS`] 個。次のどれかで終わる。
//!
//! - 必ず分岐する命令か SVC、FPCR か FPSR に書く命令の後 ([`crate::insn::Insn::ends_block`])
//! - kwemu に任せる命令の前
//!
//! 条件分岐では終わらず、分岐しない側を続ける。機械語は次の順になる。
//!
//! 1. 命令数の残りから、ブロックの命令の数を引く。負になれば [`Stub::Budget`] で戻る
//! 2. 各命令。条件分岐の飛び先が同じブロックの後ろの命令なら、連結を通らずに直接飛び、飛ばした命令の分を
//!    残りに戻す。他は外へ出て、その後ろの命令の分を全て戻す
//! 3. 次の pc へ。自分の先頭へ戻る分岐と、前の番地や別のページへの分岐は、先に割り込みを確かめる
//!
//! 無条件の分岐の直後には、投機実行を止める物を置く (x86_64 では [`crate::x86::Inst::Breakpoint`]、aarch64 では
//! [`crate::arm64::SPECULATION_BARRIER`])。
//!
//! 途中で戻ったとき ([`Stub::Miss`] など) に、終えていない命令の分を戻すのは、実行ループの役目。
//!
//! 残りがブロックの途中で尽きるときは、1 命令ごとに 1 を引く版 ([`Translation::metered`]) を動かし、
//! kwemu と同じ命令で止める。この版は、実行した命令の分しか引かないため、分岐では何も戻さない。

/// ブロックの命令の数の上限。
///
/// kwemu は 64 命令以内ごとに割り込みを確かめるが、JIT の間隔はそれより延びる。同じページの前方への連結では
/// 確かめないためで、意図した差。確かめずに進む間は pc が増え続けるので、1 ページ分の 1024 命令を超えない。
/// 割り込みは別のスレッドから届き、kwemu でも時機は決まっていない。命令数の上限では、ずれずに止まる
pub const MAX_INSNS: usize = 64;

/// 機械語の長さの上限。一番長くなる、要素を指定する SQRDMULH だけのブロックで、この約 54%
pub const MAX_CODE: usize = 1 << 17;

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
    /// 理由と pc を受け取り、実行ループに戻る。理由は [`ExitReason::Syscall`]、[`ExitReason::Control`]、
    /// [`ExitReason::Status`] のどれか
    Exit,
    /// ゲストの pc を受け取り、その機械語へ飛ぶ。
    ///
    /// 1. 割り込みのワードが 0 でなければ、[`ExitReason::Interrupt`] で戻る
    /// 2. pc が 2^48 未満なら、ジャンプキャッシュを引く ([`crate::state::jump_tag`])。なければ
    ///    [`ExitReason::Lookup`] で戻る
    /// 3. 2^48 以上なら、引かずに上位 8 ビットを外す (ビット 55 が 0 のときに 0 にする)。値が変われば 2 から
    ///    やり直し、変わらなければ [`ExitReason::Lookup`] で戻る
    ///
    /// 上位 8 ビットを外すのは、変換器ではなくここの役目。BR などは、レジスタの値をそのまま渡す。
    /// どの理由で戻るときも、外した後の pc を渡す
    Dispatch,
    /// 残りが足りないブロックか、1 命令ごとに引く場所の番地を受け取り、[`ExitReason::Budget`] で戻る
    Budget,
    /// ブロックの番地を受け取り、[`ExitReason::LoopInterrupt`] で戻る
    LoopInterrupt,
    /// [`Site`] の番地を受け取り、[`ExitReason::Miss`] で戻る
    Miss,
    /// [`Site`] の番地を受け取り、[`ExitReason::Step`] で戻る
    Step,
    /// [`crate::state::link_index`] を受け取り、その pc へ [`Stub::Dispatch`] と同じ手順で飛ぶ。
    /// ジャンプキャッシュにあれば、次からは直接飛ぶようにつなぎ、[`crate::state::LINKED`] に控える
    Unlinked,
}

/// 機械語から戻った理由。[`crate::state::EXIT_REASON`] に入り、`EXIT_PC` の意味を決める
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum ExitReason {
    /// 命令数の残りが足りない。ブロックか、1 命令ごとに引く場所の、ホストの番地
    Budget = 1,
    /// 割り込みのワードが 0 でない。次のゲストの pc (上位 8 ビットは外してある)
    Interrupt = 2,
    /// 機械語が見つからない。次のゲストの pc (上位 8 ビットは外してある)
    Lookup = 3,
    /// SVC を終えた。その次のゲストの pc
    Syscall = 4,
    /// TLB で外れた。[`Site`] の、ホストの番地
    Miss = 5,
    /// 自分の先頭へ戻る所で、割り込みのワードが 0 でない。ブロックの、ホストの番地
    LoopInterrupt = 6,
    /// 実行ループが 1 命令を実行する (揃っていない排他アクセス、浮動小数点の NaN など)。[`Site`] の、ホストの番地
    Step = 7,
    /// FPCR に書いた。次に入るときに、新しい丸めが MXCSR に入る。その次のゲストの pc
    Control = 8,
    /// FPSR に書いた。それまでに MXCSR に残ったフラグは捨てる。その次のゲストの pc
    Status = 9,
}

impl ExitReason {
    pub fn from_value(value: u64) -> Option<Self> {
        [
            Self::Budget,
            Self::Interrupt,
            Self::Lookup,
            Self::Syscall,
            Self::Miss,
            Self::LoopInterrupt,
            Self::Step,
            Self::Control,
            Self::Status,
        ]
        .into_iter()
        .find(|reason| *reason as u64 == value)
    }
}
