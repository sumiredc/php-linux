//! ゲストのセッションサービスで、コマンドを 1 つ実行する。
//!
//! go-linux の `internal/session` を手本にした (`LICENSE-go-linux`)。相手は unkernel の kwtty
//! (`guest/src/kwtty.c`) で、vsock の [`PORT`] で待つ。1 つの接続が 1 つのコマンドになる。
//! 端末は使わず、stdin、stdout、stderr を別々のパイプにする。
//!
//! # 決まり
//!
//! フレームは `種類 u8 | フラグ u8 | 長さ u16 | 本体` で、整数はリトルエンディアン。
//!
//! - stdin に受信の確認や枠はない。ゲストのパイプが詰まると kwtty が読むのをやめ、vsock の
//!   流量制御でこちらの書き込みが止まる
//! - stdin の終わりは EOF フレームで伝える。`shutdown_write` は使わない。kwtty はそれを切断と
//!   みなし、コマンドに SIGHUP を送る
//! - 終了状態は、コマンドが終了し、stdout と stderr が閉じると届く。背景のプロセスが開いたまま
//!   でも、出力が 50 ms 途切れるか、終了後の出力が 1 MiB を超えると届く。背景のプロセスは VM に
//!   残るが、その後の出力は捨てられる (書くと SIGPIPE になる)
//! - 背景のプロセスが 50 ms より短い間隔で少しずつ書き続けると、終了状態が届かないことがある。こちらからは
//!   コマンドの実行中と区別できないため、呼ぶ側が必ず期限を設ける
//!
//! ゲストは信頼しない。kwtty が送らない種類、長さ、順番のフレームは全てエラーにする。カーネルと
//! 一緒に版を固定しているため、未知のフレームを読み飛ばす必要はない。

#[cfg(test)]
mod tests;

use std::fmt;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};

use crate::vsock::VsockStream;

/// ゲストのセッションサービスが待つ vsock のポート
pub const PORT: u32 = 1022;

const HEADER: usize = 4;
const CRITICAL: u8 = 1;
const VERSION: u16 = 1;

// ゲストへ送るフレーム
const OPEN: u8 = 1;
const STDIN: u8 = 2;
const STDIN_EOF: u8 = 7;

// ゲストから届くフレーム
const OPENED: u8 = 1;
const STDOUT: u8 = 2;
const EXIT: u8 = 4;
const ERROR: u8 = 5;
const STDERR: u8 = 8;

/// OPEN の項目。知らない kwtty には、無視させずに断らせる
const OPTION_CRITICAL: u8 = 0x80;
const OPTION_ENV: u8 = OPTION_CRITICAL | 2;
const OPTION_ARG: u8 = OPTION_CRITICAL | 3;
const OPTION_CWD: u8 = OPTION_CRITICAL | 4;
const OPTION_PIPES: u8 = OPTION_CRITICAL | 5;
const OPTION_USER: u8 = OPTION_CRITICAL | 7;

/// OPENED の機能のうち、パイプ (bit 0) とユーザーの指定 (bit 2)
const FEATURES: u32 = 1 | 4;

/// 版 u16 と、パイプでは使わない端末の大きさ
const OPEN_FIXED: usize = 10;
const OPTION_HEADER: usize = 3;
/// OPEN の本体の上限。64 KiB 未満
const MAX_OPEN: usize = u16::MAX as usize;
const MAX_USER: usize = 64;
/// stdin のフレーム 1 つの上限。`sandbox_proto::MAX_DATA` は u16 に収まらないため、その半分にする
const MAX_STDIN: usize = 32 * 1024;
/// kwtty の `OUT_MAX`
const MAX_OUTPUT: usize = 16 * 1024;
/// kwtty は 256 バイトのバッファで作る
const MAX_ERROR: usize = 255;

/// 実行するコマンド。検査を済ませ、送る形にしてある。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    open: Vec<u8>,
}

/// ゲストに送れないコマンド。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvalidCommand {
    /// 引数がないか、最初の引数 (プログラム) が空
    NoProgram,
    /// NUL を含む。ゲストでは文字列がそこで終わる
    Nul,
    /// 環境変数の名前が空か、`=` を含む
    EnvName,
    /// 作業ディレクトリが空。ゲストが既定値に置き換えないように、省略させない
    NoCwd,
    /// ユーザーが空か、64 バイトを超える。空だとゲストの既定のユーザーになる
    User,
    /// 全体が長すぎる。`len` は、項目ごとの 3 バイトなども含む
    TooLong { len: usize, max: usize },
}

impl fmt::Display for InvalidCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoProgram => write!(f, "実行するプログラムがない"),
            Self::Nul => write!(f, "NUL を含む"),
            Self::EnvName => write!(f, "環境変数の名前が空か、= を含む"),
            Self::NoCwd => write!(f, "作業ディレクトリが空"),
            Self::User => write!(f, "ユーザーが空か、{MAX_USER} バイトを超える"),
            Self::TooLong { len, max } => write!(
                f,
                "引数、環境変数、作業ディレクトリの合計が長すぎる: {len} バイト (上限 {max})"
            ),
        }
    }
}

impl std::error::Error for InvalidCommand {}

impl Command {
    /// `args` の最初がプログラムで、ゲストの `PATH` から探す。シェルは介さない。`env` は
    /// ゲストの既定値 (`HOME`、`PATH` など) に重ねる。`user` は名前か、10 進数の uid。
    pub fn new<K: AsRef<str>, V: AsRef<str>>(
        args: &[impl AsRef<str>],
        env: impl IntoIterator<Item = (K, V)>,
        cwd: &str,
        user: &str,
    ) -> Result<Self, InvalidCommand> {
        if args
            .first()
            .is_none_or(|program| program.as_ref().is_empty())
        {
            return Err(InvalidCommand::NoProgram);
        }
        if cwd.is_empty() {
            return Err(InvalidCommand::NoCwd);
        }
        if user.is_empty() || user.len() > MAX_USER {
            return Err(InvalidCommand::User);
        }
        let mut options = vec![
            (OPTION_PIPES, String::new()),
            (OPTION_USER, user.to_owned()),
            (OPTION_CWD, cwd.to_owned()),
        ];
        for (name, value) in env {
            let (name, value) = (name.as_ref(), value.as_ref());
            if name.is_empty() || name.contains('=') {
                return Err(InvalidCommand::EnvName);
            }
            options.push((OPTION_ENV, format!("{name}={value}")));
        }
        options.extend(args.iter().map(|arg| (OPTION_ARG, arg.as_ref().to_owned())));
        if options.iter().any(|(_, value)| value.contains('\0')) {
            return Err(InvalidCommand::Nul);
        }

        let options_len: usize = options.iter().map(|(_, v)| OPTION_HEADER + v.len()).sum();
        let len = OPEN_FIXED + options_len;
        if len > MAX_OPEN {
            return Err(InvalidCommand::TooLong { len, max: MAX_OPEN });
        }
        // 全体が u16 に収まるため、各項目の長さも収まる
        let mut open = Vec::with_capacity(HEADER + len);
        push_header(&mut open, OPEN, len);
        open.extend(VERSION.to_le_bytes());
        open.extend([0; OPEN_FIXED - 2]);
        for (tag, value) in &options {
            open.push(*tag);
            open.extend((value.len() as u16).to_le_bytes());
            open.extend(value.as_bytes());
        }
        Ok(Self { open })
    }
}

fn push_header(out: &mut Vec<u8>, kind: u8, len: usize) {
    out.extend([kind, CRITICAL]);
    out.extend((len as u16).to_le_bytes());
}

/// コマンドの終わり方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitStatus {
    Code(u8),
    Signal(u8),
}

/// ゲストから届いた物。どれもゲストが自由に作れる、信頼できない値。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// 空にはならない
    Stdout(&'a [u8]),
    /// 空にはならない
    Stderr(&'a [u8]),
    /// コマンドが終了した。これが最後
    Exited(ExitStatus),
    /// コマンドがない、ユーザーがいない、作業ディレクトリに移れないなどで、開始できなかった。
    /// これが最後。VM は使い続けられる
    StartFailed(String),
}

/// 実行中のコマンド。ブロックしない。
///
/// [`poll`](Self::poll) と [`write_stdin`](Self::write_stdin) を交互に呼ぶ。`poll` が `None` を
/// 返し、かつ、送る stdin がないか `write_stdin` が 0 を返したら、fd ([`AsFd`]) が読み取り可能に
/// なるまで待てる。どちらかを進めずに待つと、起こされないことがある。
///
/// - 出力は、`poll` を呼んだときに 1 フレーム (16 KiB) ずつ読む。呼ばなければ、ゲストの書き込みが
///   止まる。出力が続く間 `poll` は `None` を返さないため、`None` を待たずに stdin や期限も確かめる
/// - stdin は 1 フレーム (32 KiB) だけ持つ
///
/// 破棄すると接続をリセットする。実行中なら、ゲストはコマンドに SIGHUP を送る。確実には止まらない。
pub struct Session<S = VsockStream> {
    stream: S,
    outbox: Vec<u8>,
    sent: usize,
    /// もう届かないため、stdin を捨てる
    stdin_dead: bool,
    stdin_ended: bool,
    opened: bool,
    /// 届いたフレーム。先頭の `have` バイトまで埋まっている
    frame: Box<[u8; HEADER + MAX_OUTPUT]>,
    have: usize,
    /// `frame` を呼び出し側に渡し終えた。最後のフレームと不正なフレームでは立てず、
    /// 次の `poll` でも同じ結果を返す
    consumed: bool,
}

impl<S> Session<S>
where
    for<'a> &'a S: Read + Write,
{
    /// `stream` は [`PORT`] への接続で、まだ接続の途中でもよい。
    ///
    /// 作ったらすぐ [`poll`](Self::poll) を呼ぶ。OPEN はそこで送り、kwtty は接続から 10 秒以内に
    /// 届かないと断るため。
    pub fn new(stream: S, command: Command) -> Self {
        Self {
            stream,
            outbox: command.open,
            sent: 0,
            stdin_dead: false,
            stdin_ended: false,
            opened: false,
            frame: Box::new([0; HEADER + MAX_OUTPUT]),
            have: 0,
            consumed: false,
        }
    }

    /// 溜まっている送信を進め、次に届いた物を返す。まだなければ `None`。
    ///
    /// エラーは、終了状態が分からないまま続けられなくなったことを表す。接続のエラーは
    /// [`VsockStream`] と同じ。`UnexpectedEof` はゲストが途中で接続を閉じたこと、`InvalidData` は
    /// ゲストが決まりを破ったことを表す。
    pub fn poll(&mut self) -> io::Result<Option<Event<'_>>> {
        self.flush();
        if self.consumed {
            self.consumed = false;
            self.have = 0;
        }
        if !self.opened {
            if !self.read_frame()? {
                return Ok(None);
            }
            if self.frame[0] == ERROR {
                self.discard_stdin();
                return Ok(Some(Event::StartFailed(self.message())));
            }
            self.check_opened()?;
            self.opened = true;
            self.have = 0;
        }
        if !self.read_frame()? {
            return Ok(None);
        }
        match self.frame[0] {
            ERROR => Err(invalid(format!("ゲストが中断した: {}", self.message()))),
            EXIT => {
                let status = match self.payload() {
                    [0, code, _] => ExitStatus::Code(*code),
                    [1, signal @ 1..=64, _] => ExitStatus::Signal(*signal),
                    other => return Err(invalid(format!("不正な終了状態: {other:?}"))),
                };
                self.discard_stdin();
                Ok(Some(Event::Exited(status)))
            }
            kind => {
                self.consumed = true;
                let data = self.payload();
                Ok(Some(if kind == STDERR {
                    Event::Stderr(data)
                } else {
                    Event::Stdout(data)
                }))
            }
        }
    }

    /// `data` の先頭から受け付けた量を返す。残りは、また渡す。前の分を送り終えるまでは 0。
    ///
    /// コマンドが終了したか、接続が切れた後は、全て受け付けて捨てる。理由は
    /// [`poll`](Self::poll) が返す。
    ///
    /// # Panics
    ///
    /// [`end_stdin`](Self::end_stdin) の後に呼んだとき。
    pub fn write_stdin(&mut self, data: &[u8]) -> usize {
        assert!(!self.stdin_ended, "stdin は終わっている");
        self.flush();
        if self.stdin_dead {
            return data.len();
        }
        if data.is_empty() || !self.outbox.is_empty() {
            return 0;
        }
        let count = data.len().min(MAX_STDIN);
        push_header(&mut self.outbox, STDIN, count);
        self.outbox.extend(&data[..count]);
        self.flush();
        count
    }

    /// 受け付けた stdin の後に、終わりを伝える。何度呼んでもよい。
    pub fn end_stdin(&mut self) {
        if !self.stdin_ended && !self.stdin_dead {
            push_header(&mut self.outbox, STDIN_EOF, 0);
            self.flush();
        }
        self.stdin_ended = true;
    }

    fn flush(&mut self) {
        while self.sent < self.outbox.len() {
            match (&self.stream).write(&self.outbox[self.sent..]) {
                Ok(count) => self.sent += count,
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                // 終了状態が届いていることがあるため、理由は読み取りで調べる
                Err(_) => self.discard_stdin(),
            }
        }
        self.outbox.clear();
        self.sent = 0;
    }

    fn discard_stdin(&mut self) {
        self.stdin_dead = true;
        self.outbox = Vec::new();
        self.sent = 0;
    }

    /// 1 フレームがそろうまで読む。続きのデータまでは読まない。
    fn read_frame(&mut self) -> io::Result<bool> {
        loop {
            let end = if self.have < HEADER {
                HEADER
            } else {
                HEADER + self.payload_len()?
            };
            if self.have == end {
                return Ok(true);
            }
            match (&self.stream).read(&mut self.frame[self.have..end]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "終了状態が届く前に、ゲストが接続を閉じた",
                    ));
                }
                Ok(count) => self.have += count,
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(false),
                Err(error) => return Err(error),
            }
        }
    }

    /// 種類と順番も検査する。
    fn payload_len(&self) -> io::Result<usize> {
        let kind = self.frame[0];
        let len = usize::from(u16::from_le_bytes([self.frame[2], self.frame[3]]));
        let allowed = match (kind, self.opened) {
            (OPENED, false) => 14..=14,
            (STDOUT | STDERR, true) => 1..=MAX_OUTPUT,
            (EXIT, true) => 3..=3,
            (ERROR, _) => 0..=MAX_ERROR,
            _ => return Err(invalid(format!("想定外の種類のフレーム: {kind}"))),
        };
        if !allowed.contains(&len) {
            return Err(invalid(format!(
                "種類 {kind} のフレームの長さが不正: {len}"
            )));
        }
        Ok(len)
    }

    fn payload(&self) -> &[u8] {
        &self.frame[HEADER..self.have]
    }

    fn message(&self) -> String {
        String::from_utf8_lossy(self.payload()).into_owned()
    }

    fn check_opened(&self) -> io::Result<()> {
        let payload = self.payload();
        let version = u16::from_le_bytes([payload[0], payload[1]]);
        let features = u32::from_le_bytes([payload[2], payload[3], payload[4], payload[5]]);
        if version != VERSION || features & FEATURES != FEATURES {
            return Err(invalid(format!(
                "対応しないセッションサービス: 版 {version}, 機能 {features:#x}"
            )));
        }
        Ok(())
    }
}

impl<S: AsFd> AsFd for Session<S> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

fn invalid(text: String) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, text)
}
