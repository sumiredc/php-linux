//! PHP とワーカーの間のフレーム。`sandbox-proto` の文書にある形式を、ここで別に読み、結果を突き合わせる。

use std::fmt::Debug;

use sandbox_proto::{
    Decoder, Error, MAX_DATA, MAX_JSON, MAX_REPLY_JSON, Message, PROTOCOL_VERSION, Reply, Request,
    preamble,
};

use crate::alloc::peak_during;

const PREAMBLE_LEN: usize = 8;
const HEADER_LEN: usize = 5;

/// 向きごとの、`sandbox-proto` の文書にある表。
pub trait Side: Message + PartialEq + Debug {
    fn limit(kind: u8) -> Option<usize>;
    fn is_json(kind: u8) -> bool;
    /// 種類と、本体。JSON なら本体は `None`。
    fn parts(&self) -> (u8, Option<&[u8]>);
}

impl Side for Request {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            0x01..=0x04 => Some(MAX_JSON),
            0x05 => Some(MAX_DATA),
            0x06 => Some(0),
            _ => None,
        }
    }

    fn is_json(kind: u8) -> bool {
        matches!(kind, 0x01..=0x04)
    }

    fn parts(&self) -> (u8, Option<&[u8]>) {
        match self {
            Self::Open(_) => (0x01, None),
            Self::Exec(_) => (0x02, None),
            Self::WriteFile(_) => (0x03, None),
            Self::ReadFile(_) => (0x04, None),
            Self::Stdin(data) => (0x05, Some(data)),
            Self::StdinEnd => (0x06, Some(&[])),
        }
    }
}

impl Side for Reply {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            0x81 => Some(0),
            0x82 | 0x83 => Some(MAX_REPLY_JSON),
            0x84 | 0x85 => Some(MAX_DATA),
            _ => None,
        }
    }

    fn is_json(kind: u8) -> bool {
        matches!(kind, 0x82 | 0x83)
    }

    fn parts(&self) -> (u8, Option<&[u8]>) {
        match self {
            Self::Done => (0x81, Some(&[])),
            Self::Exited(_) => (0x82, None),
            Self::Failed(_) => (0x83, None),
            Self::Stdout(data) => (0x84, Some(data)),
            Self::Stderr(data) => (0x85, Some(data)),
        }
    }
}

/// 対象の本体。`data` は、最初の 8 バイトを除いたフレームの列として読む。版が上がっても種が無駄にならず、
/// 変異が 8 バイトを壊すだけの入力にもならない。8 バイトの扱いは、`data` をそのまま渡して確かめる。
pub fn check<M: Side>(data: &[u8]) {
    check_stream::<M>(data);
    check_stream::<M>(&[&preamble()[..], data].concat());
}

fn check_stream<M: Side>(stream: &[u8]) {
    let whole = decode::<M>(stream, |_| usize::MAX);
    check_against_format(stream, &whole);

    // どこで切れて届いても、同じ結果になる
    assert_eq!(whole, decode(stream, |_| 1), "1 バイトずつ渡した結果");
    let mut state = stream.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    });
    let random = |rest: usize| {
        state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
        1 + (state >> 33) as usize % rest
    };
    assert_eq!(whole, decode(stream, random), "ばらばらに渡した結果");

    // 符号化して戻すと、同じになる
    let mut encoded = preamble().to_vec();
    for message in &whole.messages {
        message.encode(&mut encoded).expect("符号化できる");
    }
    let again = decode::<M>(&encoded, |_| usize::MAX);
    assert_eq!(whole.messages, again.messages, "符号化して戻した結果");
    assert_eq!(again.end, Ok(()), "符号化した物の終わり");
}

#[derive(Debug, PartialEq)]
struct Decoded<M> {
    messages: Vec<M>,
    /// 解読のエラーか、切断したときの `finish` の結果。
    end: Result<(), Error>,
}

/// `chunk` は、残りの長さから、次に渡す長さを決める。
fn decode<M: Side>(stream: &[u8], mut chunk: impl FnMut(usize) -> usize) -> Decoded<M> {
    // 数える量に入らないよう、先に確保する
    let mut messages = Vec::with_capacity(stream.len() / HEADER_LEN + 1);
    let (end, peak) = peak_during(|| {
        let mut decoder = Decoder::<M>::new();
        let mut rest = stream;
        while !rest.is_empty() {
            let (now, later) = rest.split_at(chunk(rest.len()).min(rest.len()));
            rest = later;
            decoder.push(now);
            loop {
                match decoder.next() {
                    Ok(Some(message)) => messages.push(message),
                    Ok(None) => break,
                    Err(error) => {
                        assert_eq!(decoder.next().as_ref(), Err(&error), "エラーの後の結果");
                        return Err(error);
                    }
                }
            }
        }
        decoder.finish()
    });
    // 使う量は、相手が名乗った長さではなく、届いた量で決まる。32 倍は、`["","",...]` (1 つ 3 バイト) を
    // 24 バイトの String にし、Vec を広げる間は 3 倍を持つため
    let max = 32 * stream.len() + 4096;
    assert!(
        peak <= max,
        "{} バイトの入力で {peak} バイトを確保した (上限 {max})",
        stream.len()
    );
    Decoded { messages, end }
}

/// `stream` を形式の表のとおりに読み、`actual` と合うことを確かめる。JSON の値が型に合うかは調べない。
fn check_against_format<M: Side>(stream: &[u8], actual: &Decoded<M>) {
    let Some((head, mut rest)) = stream.split_first_chunk::<PREAMBLE_LEN>() else {
        assert_eq!(actual.end, Err(Error::Truncated));
        assert!(actual.messages.is_empty());
        return;
    };
    let peer = u32::from_le_bytes(head[4..].try_into().unwrap());
    if head[..4] != *b"phpl" || peer != PROTOCOL_VERSION {
        let error = if head[..4] != *b"phpl" {
            Error::BadMagic
        } else {
            Error::VersionMismatch { peer }
        };
        assert_eq!(actual.end, Err(error));
        assert!(actual.messages.is_empty());
        return;
    }

    let mut messages = actual.messages.iter();
    let end = loop {
        if rest.is_empty() {
            break Ok(());
        }
        let Some((header, after)) = rest.split_first_chunk::<HEADER_LEN>() else {
            break Err(Error::Truncated);
        };
        let kind = header[0];
        let len = u32::from_le_bytes(header[1..].try_into().unwrap()) as usize;
        let Some(max) = M::limit(kind) else {
            break Err(Error::UnknownKind(kind));
        };
        if len > max {
            break Err(Error::TooLong { kind, len, max });
        }
        let Some((payload, after)) = after.split_at_checked(len) else {
            break Err(Error::Truncated);
        };
        let Some(message) = messages.next() else {
            // 揃ったフレームを解読しないのは、JSON の誤りだけ
            assert!(
                M::is_json(kind)
                    && matches!(&actual.end, Err(Error::Json { kind: k, .. }) if *k == kind),
                "種類 {kind:#04x} の揃ったフレームの結果: {:?}",
                actual.end
            );
            return;
        };
        let expected = (!M::is_json(kind)).then_some(payload);
        assert_eq!(message.parts(), (kind, expected));
        if M::is_json(kind) {
            let json = serde_json::from_slice::<serde_json::Value>(payload);
            assert!(json.is_ok(), "JSON でない本体を受け入れた: {json:?}");
        }
        rest = after;
    };
    assert_eq!(messages.next(), None, "余分なメッセージ");
    assert_eq!(actual.end, end);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use sandbox_proto::*;

    use super::*;

    #[global_allocator]
    static ALLOC: crate::alloc::Counting = crate::alloc::Counting;

    fn requests() -> Vec<(&'static str, Vec<Request>)> {
        let input = [Request::Stdin(vec![0, 0xff]), Request::StdinEnd];
        vec![
            (
                "open-exec",
                [
                    Request::Open(Open {
                        memory_limit_mb: 128,
                        session_timeout_ms: 600_000,
                        idle_timeout_ms: 120_000,
                        jit: true,
                    }),
                    Request::Exec(Exec {
                        command: vec!["sh".into(), "\u{1}\"\\日".into()],
                        env: BTreeMap::from([("A".into(), "1".into()), ("B".into(), "".into())]),
                        cwd: "/work".into(),
                        user: "user".into(),
                    }),
                ]
                .into_iter()
                .chain(input.clone())
                .collect(),
            ),
            (
                "files",
                [Request::WriteFile(WriteFile {
                    path: "/work/a".into(),
                    size: 2,
                })]
                .into_iter()
                .chain(input)
                .chain([Request::ReadFile(ReadFile {
                    path: "/work/a".into(),
                    max_bytes: u64::MAX,
                })])
                .collect(),
            ),
        ]
    }

    fn replies() -> Vec<(&'static str, Vec<Reply>)> {
        let failed = |failure| Reply::Failed(failure);
        let message = String::from("a\n\"日");
        vec![
            (
                "exec",
                vec![
                    Reply::Done,
                    Reply::Stdout(vec![0, 0xff]),
                    Reply::Stderr(vec![]),
                    Reply::Exited(Exit::Code(255)),
                    Reply::Exited(Exit::Signal(9)),
                ],
            ),
            (
                "failed",
                vec![
                    failed(Failure::Start {
                        message: message.clone(),
                    }),
                    failed(Failure::File {
                        code: FileErrorCode::NotFound,
                        message: message.clone(),
                    }),
                    failed(Failure::File {
                        code: FileErrorCode::TooLarge,
                        message: message.clone(),
                    }),
                    failed(Failure::Engine { message }),
                    failed(Failure::Expired {
                        timeout: Timeout::Session,
                    }),
                    failed(Failure::Expired {
                        timeout: Timeout::Idle,
                    }),
                ],
            ),
        ]
    }

    fn check_seeds<M: Side>(target: &str, seeds: Vec<(&str, Vec<M>)>) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("seeds")
            .join(target);
        for (name, messages) in seeds {
            let mut data = Vec::new();
            for message in &messages {
                message.encode(&mut data).unwrap();
            }
            check::<M>(&data);
            let stream = [&preamble()[..], &data].concat();
            let decoded = decode::<M>(&stream, |_| usize::MAX);
            assert_eq!((decoded.messages, decoded.end), (messages, Ok(())));
            let path = dir.join(name);
            if std::env::var_os("UPDATE_SEEDS").is_some() {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(&path, &data).unwrap();
            }
            assert!(
                std::fs::read(&path).is_ok_and(|seed| seed == data),
                "{} が古い。UPDATE_SEEDS=1 を付けて作り直す",
                path.display()
            );
        }
    }

    /// 並列に動くと、確保した量が混ざるため、1 つのテストにまとめる。
    #[test]
    fn seeds_are_current_and_memory_bound_is_loose_enough() {
        check_seeds("request_frames", requests());
        check_seeds("reply_frames", replies());

        // 最も膨らむ形。要素の数は、Vec が広がった直後になる物を含める
        for count in [1025, 2049, 4097, 100_000] {
            let list = vec!["\"\""; count].join(",");
            let json = format!(r#"{{"command":[{list}],"env":{{}},"cwd":"","user":""}}"#);
            let mut data = vec![0x02];
            data.extend_from_slice(&(json.len() as u32).to_le_bytes());
            data.extend_from_slice(json.as_bytes());
            check::<Request>(&data);
        }
    }
}
