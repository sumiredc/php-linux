use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{Error, MAX_DATA, MAX_JSON, MAX_REPLY_JSON};

// 値の範囲や、パスの形などの意味は、ここでは検査しない。使う側が検査する

/// VM の設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Open {
    pub memory_limit_mb: u32,
    /// ワーカーが起動してからの期限。何をしていても終了する。
    pub session_timeout_ms: u64,
    /// 要求を待ち始めてからの期限。要求の処理中は数えない。
    pub idle_timeout_ms: u64,
    /// ゲストの計算に JIT を使う。結果は変わらない。
    pub jit: bool,
}

/// コマンドの実行。既定値は `.so` が埋め、全てのフィールドを必ず送る。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exec {
    pub command: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: String,
    pub user: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteFile {
    pub path: String,
    /// 続く `Stdin` の合計。ゲスト側の手順が、置き換える前に書けた量を確かめるために使う。
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadFile {
    pub path: String,
    pub max_bytes: u64,
}

/// コマンドの終わり方。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Exit {
    Code(u8),
    Signal(u8),
}

/// 失敗の種類。PRD §5.1 の `status` のうち、ワーカーが判断するもの。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Failure {
    /// コマンドを開始できない。VM は使い続けられる。
    Start { message: String },
    /// ファイル操作の失敗。VM は使い続けられる。
    File {
        code: FileErrorCode,
        message: String,
    },
    /// カーネルパニックなど。VM は使えない。
    Engine { message: String },
    /// セッションの期限を過ぎた。VM は使えない。
    Expired { timeout: Timeout },
}

/// ワーカーが自分で監視する期限。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Timeout {
    /// `session_timeout_ms`
    Session,
    /// `idle_timeout_ms`
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileErrorCode {
    NotFound,
    PermissionDenied,
    NotRegularFile,
    NoSpace,
    TooLarge,
}

/// `.so` からワーカーへ送るもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Open(Open),
    Exec(Exec),
    WriteFile(WriteFile),
    ReadFile(ReadFile),
    /// `Exec` の stdin か、`WriteFile` の内容。
    Stdin(Vec<u8>),
    StdinEnd,
}

/// ワーカーから `.so` へ送るもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// `Open`、`WriteFile`、`ReadFile` の成功。
    Done,
    Exited(Exit),
    Failed(Failure),
    /// `Exec` の stdout か、`ReadFile` の内容。
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
}

const OPEN: u8 = 0x01;
const EXEC: u8 = 0x02;
const WRITE_FILE: u8 = 0x03;
const READ_FILE: u8 = 0x04;
const STDIN: u8 = 0x05;
const STDIN_END: u8 = 0x06;

const DONE: u8 = 0x81;
const EXITED: u8 = 0x82;
const FAILED: u8 = 0x83;
const STDOUT: u8 = 0x84;
const STDERR: u8 = 0x85;

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Request {}
    impl Sealed for super::Reply {}
}

/// [`Request`] と [`Reply`] に共通の変換。
pub trait Message: Sized + sealed::Sealed {
    /// フレームを `out` の末尾に足す。上限を超えたらエラーにし、`out` は変えない。
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error>;

    /// 本体の上限。未知の種類なら `None`。
    #[doc(hidden)]
    fn max_len(kind: u8) -> Option<usize>;

    #[doc(hidden)]
    fn from_payload(kind: u8, payload: &[u8]) -> Result<Self, Error>;
}

impl Message for Request {
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        match self {
            Self::Open(v) => put_json::<Self>(out, OPEN, v),
            Self::Exec(v) => put_json::<Self>(out, EXEC, v),
            Self::WriteFile(v) => put_json::<Self>(out, WRITE_FILE, v),
            Self::ReadFile(v) => put_json::<Self>(out, READ_FILE, v),
            Self::Stdin(data) => put::<Self>(out, STDIN, data),
            Self::StdinEnd => put::<Self>(out, STDIN_END, &[]),
        }
    }

    fn max_len(kind: u8) -> Option<usize> {
        match kind {
            OPEN | EXEC | WRITE_FILE | READ_FILE => Some(MAX_JSON),
            STDIN => Some(MAX_DATA),
            STDIN_END => Some(0),
            _ => None,
        }
    }

    fn from_payload(kind: u8, payload: &[u8]) -> Result<Self, Error> {
        Ok(match kind {
            OPEN => Self::Open(json(kind, payload)?),
            EXEC => Self::Exec(json(kind, payload)?),
            WRITE_FILE => Self::WriteFile(json(kind, payload)?),
            READ_FILE => Self::ReadFile(json(kind, payload)?),
            STDIN => Self::Stdin(payload.to_vec()),
            STDIN_END => Self::StdinEnd,
            _ => return Err(Error::UnknownKind(kind)),
        })
    }
}

impl Message for Reply {
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        match self {
            Self::Done => put::<Self>(out, DONE, &[]),
            Self::Exited(v) => put_json::<Self>(out, EXITED, v),
            Self::Failed(v) => put_json::<Self>(out, FAILED, v),
            Self::Stdout(data) => put::<Self>(out, STDOUT, data),
            Self::Stderr(data) => put::<Self>(out, STDERR, data),
        }
    }

    fn max_len(kind: u8) -> Option<usize> {
        match kind {
            DONE => Some(0),
            EXITED | FAILED => Some(MAX_REPLY_JSON),
            STDOUT | STDERR => Some(MAX_DATA),
            _ => None,
        }
    }

    fn from_payload(kind: u8, payload: &[u8]) -> Result<Self, Error> {
        Ok(match kind {
            DONE => Self::Done,
            EXITED => Self::Exited(json(kind, payload)?),
            FAILED => Self::Failed(json(kind, payload)?),
            STDOUT => Self::Stdout(payload.to_vec()),
            STDERR => Self::Stderr(payload.to_vec()),
            _ => return Err(Error::UnknownKind(kind)),
        })
    }
}

fn put<M: Message>(out: &mut Vec<u8>, kind: u8, payload: &[u8]) -> Result<(), Error> {
    let max = M::max_len(kind).ok_or(Error::UnknownKind(kind))?;
    let len = payload.len();
    if len > max {
        return Err(Error::TooLong { kind, len, max });
    }
    out.push(kind);
    out.extend_from_slice(&(len as u32).to_le_bytes()); // 上限は u32 に収まる
    out.extend_from_slice(payload);
    Ok(())
}

fn put_json<M: Message>(out: &mut Vec<u8>, kind: u8, value: &impl Serialize) -> Result<(), Error> {
    let payload = serde_json::to_vec(value).map_err(|e| json_error(kind, &e))?;
    put::<M>(out, kind, &payload)
}

fn json<T: DeserializeOwned>(kind: u8, payload: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(payload).map_err(|e| json_error(kind, &e))
}

fn json_error(kind: u8, error: &serde_json::Error) -> Error {
    // serde_json の文面は相手の値を含みうる。長さを抑え、環境変数などをログに残さないため、使わない
    Error::Json {
        kind,
        message: format!(
            "{:?} error at line {} column {}",
            error.classify(),
            error.line(),
            error.column()
        ),
    }
}
