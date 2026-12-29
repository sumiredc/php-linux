//! `.so` とワーカーの間のプロトコル定義。通信路は Unix ストリームソケットの対。
//!
//! 入出力は行わず、バイト列とメッセージの変換だけを担う。相手は信頼せず、不正な入力は全て
//! [`Error`] にする。エラーの後は同期を取り直せないため、通信をやめる
//! (`.so` はワーカーを SIGKILL し、ワーカーは終了する)。
//!
//! # 起動と終了
//!
//! `.so` は、socketpair の片方を fd [`WORKER_FD`]、起動するイメージを fd [`IMAGE_FD`] にして、ワーカーを
//! 起動する。引数と環境変数は渡さない (環境変数があれば、ワーカーは起動しない)。他の fd は、ワーカーが
//! 閉じる。ワーカーは、`/dev/null` の他にファイルを開かない。終了コードは [`exit_status`] にある。
//!
//! # 形式
//!
//! 双方とも、最初に [`preamble`] の 8 バイト (`"phpl"` + 版 u32) を送り、以後はフレームを送る。
//! この 8 バイトの形は版が変わっても変えない。整数は全てリトルエンディアン。
//!
//! ```text
//! 種類 u8 | 長さ u32 | 本体
//! ```
//!
//! | 種類 | `.so` → ワーカー ([`Request`]) | 本体 |
//! | --- | --- | --- |
//! | `0x01` | `Open` | JSON |
//! | `0x02` | `Exec` | JSON |
//! | `0x03` | `WriteFile` | JSON |
//! | `0x04` | `ReadFile` | JSON |
//! | `0x05` | `Stdin` | バイト列 |
//! | `0x06` | `StdinEnd` | なし |
//!
//! | 種類 | ワーカー → `.so` ([`Reply`]) | 本体 |
//! | --- | --- | --- |
//! | `0x81` | `Done` | なし |
//! | `0x82` | `Exited` | JSON |
//! | `0x83` | `Failed` | JSON |
//! | `0x84` | `Stdout` | バイト列 |
//! | `0x85` | `Stderr` | バイト列 |
//!
//! JSON は、要求が [`MAX_JSON`]、応答が [`MAX_REPLY_JSON`]、バイト列は [`MAX_DATA`] まで。
//! 長いバイト列は複数のフレームに分ける。
//!
//! # 順序
//!
//! 要求は 1 つずつ処理する。`.so` は前の要求の終端を受け取り、`StdinEnd` も送り終えてから次を送る。
//!
//! | 要求 | 続けて送るもの | 応答 (最後が終端) |
//! | --- | --- | --- |
//! | `Open` (最初に 1 回) | | `Done` / `Failed` |
//! | `Exec` | `Stdin`\* `StdinEnd` | (`Stdout` \| `Stderr`)\* の後に `Exited` / `Failed` |
//! | `WriteFile` | 内容を `Stdin`\* `StdinEnd` | `Done` / `Failed` |
//! | `ReadFile` | | 内容を `Stdout`\* の後に `Done` / `Failed` |
//!
//! - `StdinEnd` は入力が空でも必ず送る。入力の途中で終端を受け取ったら、`.so` は残りを省いて
//!   `StdinEnd` を送る (送りかけのフレームは送り切る)。ワーカーは終端を送った後も、`StdinEnd` までの
//!   `Stdin` を読み捨てる。前の入力が次の要求に混ざらないようにするため。
//! - `ReadFile` が `Failed` で終わったら、それまでの `Stdout` は捨てる。
//! - [`Failure::Engine`] は要求の処理中でなくても届き、ワーカーはその後に終了する。`StdinEnd` は待たない。
//! - ワーカーは、[`Open`] で受け取ったセッションの期限を自分で監視し、過ぎたら終了する。要求を待っている間なら
//!   [`Failure::Expired`] を送ってみるが、待たない。`.so` は、終了コードでも見分ける。要求の処理中に
//!   `idle_timeout_ms` で終わったと分かったら、その要求は始まっていない。
//! - この順序に反するフレームも違反として扱う。順序は状態を持つ利用側が検査する。
//! - 破棄のフレームはない。`.so` が `shutdown(SHUT_RDWR)` し、ワーカーは切断を検知して終了する。
//!   実行中でも、fork した子プロセスが fd を持ち続けていても伝わる。
//!
//! # デッドロックの防止
//!
//! 双方が書き込みだけで待つと、大きな stdin と大きな出力が重なったときに止まる。次の決まりで防ぐ。
//!
//! - **`.so` は書き込みだけを待たない。** ノンブロッキングにし、書けない間も `poll` で読み取りを待って、
//!   届いたものを読む。このため、ワーカーは書き込みで待ってよい。
//! - **ワーカーは、stdin をゲストが受け取るのを待つ間も、ゲストの出力を送り続ける。** その間は通信路から
//!   次の `Stdin` を読まなくてよいが、切断は `POLLHUP` で監視する。
//!
//! 期限は、フレームが届き続けている間も検査する。空の `Stdout` は出力の累計を増やさずに送り続けられるため。
//!
//! 流量はソケットのバッファだけで制御し、独自の仕組みは持たない。要求が 1 つずつで、読まなければ相手が
//! 待つため、双方の使うメモリは増え続けない。中止は切断か SIGKILL で行うため、溜まった stdin に
//! 妨げられない。
//!
//! 相手の終了後に書くと SIGPIPE が起きるため、`.so` は `MSG_NOSIGNAL` で送る。書き込みに失敗しても、
//! 終了の理由が届いていることがあるため、切断か `ECONNRESET` まで読んでから判断する。

mod decoder;
mod message;

use std::fmt;

pub use decoder::Decoder;
pub use message::{
    Exec, Exit, Failure, FileErrorCode, Message, Open, ReadFile, Reply, Request, Timeout, WriteFile,
};

/// プロトコルの版。互換性のない変更をしたら上げる。起動時に渡す fd の決まりも含む。
///
/// - 2: [`IMAGE_FD`] を足した。版が 1 のワーカーは、これを無視して root の基本シェルで動く
/// - 3: [`Open`] にセッションの期限を、[`Failure`] に [`Expired`](Failure::Expired) を足した
/// - 4: [`Open`] に jit を足した
pub const PROTOCOL_VERSION: u32 = 4;

/// バイト列のフレームの本体の上限。
pub const MAX_DATA: usize = 64 * 1024;

/// 要求の JSON のフレームの本体の上限。`exec` の引数など (64 KiB 未満) が、全て `\u0001` の形で
/// 6 倍になっても収まる。
pub const MAX_JSON: usize = 512 * 1024;

/// 応答の JSON のフレームの本体の上限。文言は PHP の例外やログに入るため、要求より小さくする。
///
/// ワーカーが送る最も長い物は、理由とコンソールの末尾を合わせて約 8 KiB で、文字の置き換えと JSON の
/// エスケープで 3 倍になっても収まる。
pub const MAX_REPLY_JSON: usize = 64 * 1024;

/// ワーカーが通信路として使う fd。接続済みの Unix ストリームソケットであること。
pub const WORKER_FD: i32 = 3;

/// ワーカーがゲストのルートにするイメージの fd。読み取り専用で開いた通常のファイルであること。中身は
/// ワーカーが検査し、使えなければ [`Failure::Engine`] を返す。
pub const IMAGE_FD: i32 = 4;

/// ワーカーの終了コード。これ以外の終わり方 (SIGSEGV、SIGABRT など) は、ワーカーの不具合か、
/// 外からの強制終了を表す。
pub mod exit_status {
    /// 相手が通信路を閉じた。
    pub const CLOSED: i32 = 0;
    /// VM が続けられなくなった。[`Failure::Engine`](crate::Failure::Engine) を送ってある
    /// が、相手が 5 秒以内に全てを読まなければ届かない。
    pub const ENGINE: i32 = 1;
    /// 相手がプロトコルに反した。版の違いと、範囲外の設定を含む。
    pub const PROTOCOL: i32 = 2;
    /// 通信路かイメージが渡されていないなど、起動の仕方が正しくない。
    pub const SETUP: i32 = 3;
    /// `session_timeout_ms` を過ぎた。起動したのに `Open` が届かないときも含む。
    pub const SESSION_TIMEOUT: i32 = 4;
    /// `idle_timeout_ms` の間、要求がなかった。
    pub const IDLE_TIMEOUT: i32 = 5;
    /// Rust のコードが panic した。
    pub const PANIC: i32 = 101;
}

const MAGIC: [u8; 4] = *b"phpl";
const PREAMBLE_LEN: usize = 8;
const HEADER_LEN: usize = 5;

/// 双方が最初に送るバイト列。相手の版を確かめる前に送る。版が違うことを相手にも伝えるため。
pub fn preamble() -> [u8; PREAMBLE_LEN] {
    preamble_for(PROTOCOL_VERSION)
}

fn preamble_for(version: u32) -> [u8; PREAMBLE_LEN] {
    let mut bytes = [0; PREAMBLE_LEN];
    bytes[..4].copy_from_slice(&MAGIC);
    bytes[4..].copy_from_slice(&version.to_le_bytes());
    bytes
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// 最初の 8 バイトがこのプロトコルのものではない。
    BadMagic,
    /// 相手の版が [`PROTOCOL_VERSION`] と違う。
    VersionMismatch { peer: u32 },
    /// 未知の種類。逆向きのフレームも含む。
    UnknownKind(u8),
    /// 本体が種類ごとの上限より長い。
    TooLong { kind: u8, len: usize, max: usize },
    /// JSON の構文、型、フィールドの誤り。
    Json { kind: u8, message: String },
    /// 途中で切れた。
    Truncated,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic => write!(f, "not a php-linux peer"),
            Self::VersionMismatch { peer } => write!(
                f,
                "protocol version mismatch: ours is {PROTOCOL_VERSION}, peer's is {peer}"
            ),
            Self::UnknownKind(kind) => write!(f, "unknown frame kind {kind:#04x}"),
            Self::TooLong { kind, len, max } => {
                write!(f, "frame {kind:#04x} is too long: {len} bytes, max {max}")
            }
            Self::Json { kind, message } => {
                write!(f, "invalid JSON in frame {kind:#04x}: {message}")
            }
            Self::Truncated => write!(f, "connection ended in the middle of a frame"),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preamble_layout_is_fixed() {
        assert_eq!(preamble_for(0x0403_0201), *b"phpl\x01\x02\x03\x04");
        assert_eq!(preamble(), preamble_for(PROTOCOL_VERSION));
    }
}
