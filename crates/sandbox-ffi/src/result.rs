use std::time::Duration;

use sandbox_proto::{FileErrorCode, Timeout};
use serde::Serialize;

/// PRD §5.1 の `status`。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Ok,
    Exited,
    Signaled,
    StartFailed,
    FileError,
    Timeout,
    OutputLimit,
    SessionClosed,
    InvalidRequest,
    EngineError,
}

/// `error.code`。`status` より細かい分類がなければ、`status` と同じ値にする。
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Code {
    Status(Status),
    Detail(&'static str),
    File(FileErrorCode),
}

#[derive(Debug, Serialize)]
struct Error {
    code: Code,
    message: String,
}

/// 1 回の呼び出しの結果。
#[derive(Debug, Serialize)]
pub(crate) struct Outcome {
    status: Status,
    exit_code: Option<u8>,
    signal: Option<u8>,
    duration_ms: u64,
    session_alive: bool,
    error: Option<Error>,
    #[serde(skip)]
    pub(crate) stdout: Vec<u8>,
    #[serde(skip)]
    pub(crate) stderr: Vec<u8>,
}

impl Outcome {
    fn new(status: Status) -> Self {
        Self {
            status,
            exit_code: None,
            signal: None,
            duration_ms: 0,
            session_alive: false,
            error: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    pub(crate) fn ok() -> Self {
        Self::new(Status::Ok).alive(true)
    }

    pub(crate) fn exited(code: u8) -> Self {
        Self {
            exit_code: Some(code),
            ..Self::new(Status::Exited)
        }
    }

    pub(crate) fn signaled(signal: u8) -> Self {
        Self {
            signal: Some(signal),
            ..Self::new(Status::Signaled)
        }
    }

    pub(crate) fn failure(status: Status, message: impl Into<String>) -> Self {
        let code = match status {
            Status::SessionClosed => Code::Detail("worker_died"),
            status => Code::Status(status),
        };
        Self::with_error(status, code, message.into())
    }

    /// セッションの期限が理由の失敗。`error.code` を、その期限の名前にする。
    pub(crate) fn expired(status: Status, timeout: Timeout, message: impl Into<String>) -> Self {
        let code = match timeout {
            Timeout::Session => "session_timeout",
            Timeout::Idle => "idle_timeout",
        };
        Self::with_error(status, Code::Detail(code), message.into())
    }

    pub(crate) fn file_error(code: FileErrorCode, message: String) -> Self {
        Self::with_error(Status::FileError, Code::File(code), message)
    }

    fn with_error(status: Status, code: Code, message: String) -> Self {
        Self {
            error: Some(Error { code, message }),
            ..Self::new(status)
        }
    }

    pub(crate) fn alive(mut self, alive: bool) -> Self {
        self.session_alive = alive;
        self
    }

    pub(crate) fn took(mut self, duration: Duration) -> Self {
        self.duration_ms = duration.as_millis() as u64;
        self
    }

    pub(crate) fn meta(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("文字列のキーだけなので失敗しない")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(outcome: Outcome) -> String {
        String::from_utf8(outcome.meta()).unwrap()
    }

    #[test]
    fn metadata_has_every_field() {
        assert_eq!(
            meta(
                Outcome::exited(3)
                    .alive(true)
                    .took(Duration::from_millis(180))
            ),
            r#"{"status":"exited","exit_code":3,"signal":null,"duration_ms":180,"session_alive":true,"error":null}"#
        );
        assert_eq!(
            meta(Outcome::failure(Status::SessionClosed, "a\n\"b")),
            r#"{"status":"session_closed","exit_code":null,"signal":null,"duration_ms":0,"session_alive":false,"error":{"code":"worker_died","message":"a\n\"b"}}"#
        );
        assert!(meta(Outcome::signaled(9)).contains(r#""exit_code":null,"signal":9"#));
        assert!(
            meta(Outcome::failure(Status::OutputLimit, "")).contains(r#""code":"output_limit""#)
        );
        for (timeout, code) in [
            (Timeout::Session, "session_timeout"),
            (Timeout::Idle, "idle_timeout"),
        ] {
            let meta = meta(Outcome::expired(Status::SessionClosed, timeout, "a"));
            assert!(meta.contains(r#""status":"session_closed""#), "{meta}");
            assert!(meta.contains(&format!(r#""code":"{code}""#)), "{meta}");
        }
        for (code, expected) in [
            (FileErrorCode::NotFound, "not_found"),
            (FileErrorCode::PermissionDenied, "permission_denied"),
            (FileErrorCode::NotRegularFile, "not_regular_file"),
            (FileErrorCode::NoSpace, "no_space"),
            (FileErrorCode::TooLarge, "too_large"),
        ] {
            let meta = meta(Outcome::file_error(code, "a".into()));
            let error = format!(r#""error":{{"code":"{expected}","message":"a"}}"#);
            assert!(meta.contains(r#""status":"file_error""#), "{meta}");
            assert!(meta.contains(&error), "{meta}");
        }
    }
}
