use std::collections::BTreeMap;
use std::fmt::Debug;

use sandbox_proto::*;

fn requests() -> Vec<Request> {
    vec![
        Request::Open(Open {
            memory_limit_mb: 128,
            session_timeout_ms: 600_000,
            idle_timeout_ms: 120_000,
            jit: true,
        }),
        Request::Exec(Exec {
            command: vec!["sh".into(), "-c".into(), "echo \"日本語\"\n\u{1}".into()],
            env: BTreeMap::from([("A".into(), "1".into()), ("空".into(), String::new())]),
            cwd: "/work".into(),
            user: "user".into(),
        }),
        Request::WriteFile(WriteFile {
            path: "/work/a b'\n".into(),
            size: u64::MAX,
        }),
        Request::ReadFile(ReadFile {
            path: "/work/a".into(),
            max_bytes: 0,
        }),
        Request::Stdin(vec![0, 0xff, b'\n', 0x80]),
        Request::Stdin(vec![]),
        Request::StdinEnd,
    ]
}

fn replies() -> Vec<Reply> {
    let mut replies = vec![
        Reply::Done,
        Reply::Exited(Exit::Code(255)),
        Reply::Exited(Exit::Signal(9)),
        Reply::Failed(Failure::Start {
            message: "no such command".into(),
        }),
        Reply::Failed(Failure::Engine {
            message: "panic\n".into(),
        }),
        Reply::Failed(Failure::Expired {
            timeout: Timeout::Session,
        }),
        Reply::Failed(Failure::Expired {
            timeout: Timeout::Idle,
        }),
        Reply::Stdout(vec![0, 0xff]),
        Reply::Stdout(vec![]),
        Reply::Stderr(vec![0xfe]),
    ];
    for code in [
        FileErrorCode::NotFound,
        FileErrorCode::PermissionDenied,
        FileErrorCode::NotRegularFile,
        FileErrorCode::NoSpace,
        FileErrorCode::TooLarge,
    ] {
        replies.push(Reply::Failed(Failure::File {
            code,
            message: "x".into(),
        }));
    }
    replies
}

fn stream<M: Message>(messages: &[M]) -> Vec<u8> {
    let mut out = preamble().to_vec();
    for message in messages {
        message.encode(&mut out).unwrap();
    }
    out
}

fn drain<M: Message>(decoder: &mut Decoder<M>) -> Result<Vec<M>, Error> {
    let mut messages = Vec::new();
    while let Some(message) = decoder.next()? {
        messages.push(message);
    }
    Ok(messages)
}

/// プリアンブルに続けて `frames` を受け取ったときの結果。
fn decode<M: Message>(frames: &[u8]) -> Result<Vec<M>, Error> {
    let mut decoder = Decoder::<M>::new();
    decoder.push(&preamble());
    decoder.push(frames);
    drain(&mut decoder)
}

fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![kind];
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn check_splits<M: Message + PartialEq + Debug>(messages: Vec<M>) {
    let bytes = stream(&messages);

    for split in 0..=bytes.len() {
        let (head, tail) = bytes.split_at(split);
        let mut decoder = Decoder::<M>::new();
        decoder.push(head);
        let mut got = drain(&mut decoder).unwrap();
        decoder.push(tail);
        got.extend(drain(&mut decoder).unwrap());
        assert_eq!(got, messages, "split at {split}");
        assert_eq!(decoder.finish(), Ok(()));
    }

    let mut decoder = Decoder::<M>::new();
    let mut got = Vec::new();
    for byte in &bytes {
        decoder.push(&[*byte]);
        got.extend(drain(&mut decoder).unwrap());
    }
    assert_eq!(got, messages);
}

#[test]
fn round_trips_at_every_split() {
    check_splits(requests());
    check_splits(replies());
}

fn check_truncation<M: Message + PartialEq + Debug>(messages: Vec<M>) {
    let bytes = stream(&messages);
    let boundaries: Vec<usize> = (0..=messages.len())
        .map(|n| stream(&messages[..n]).len())
        .collect();

    for end in 0..=bytes.len() {
        let mut decoder = Decoder::<M>::new();
        decoder.push(&bytes[..end]);
        let got = drain(&mut decoder).unwrap();
        assert_eq!(got, messages[..got.len()]);
        let expected = match boundaries.binary_search(&end) {
            Ok(n) => {
                assert_eq!(got.len(), n);
                Ok(())
            }
            Err(_) => Err(Error::Truncated),
        };
        assert_eq!(decoder.finish(), expected, "cut at {end}");
    }
}

#[test]
fn truncated_input_is_detected() {
    check_truncation(requests());
    check_truncation(replies());
}

/// 双方の定義を同時に誤って変えても気付けるように、バイト列そのものを固定する。
#[test]
fn wire_format_is_fixed() {
    let exec = Request::Exec(Exec {
        command: vec!["id".into()],
        env: BTreeMap::new(),
        cwd: "/".into(),
        user: "root".into(),
    });
    let json = br#"{"command":["id"],"env":{},"cwd":"/","user":"root"}"#;
    assert_eq!(stream(&[exec])[8..], frame(0x02, json));

    let kinds = |bytes: Vec<u8>| bytes[8];
    let request_kinds: Vec<u8> = requests()
        .into_iter()
        .map(|m| kinds(stream(&[m])))
        .collect();
    assert_eq!(request_kinds, [1, 2, 3, 4, 5, 5, 6]);

    let failed = Reply::Failed(Failure::File {
        code: FileErrorCode::NotRegularFile,
        message: "m".into(),
    });
    let json = br#"{"file":{"code":"not_regular_file","message":"m"}}"#;
    assert_eq!(stream(&[failed])[8..], frame(0x83, json));
    assert_eq!(
        stream(&[Reply::Exited(Exit::Signal(9))])[8..],
        frame(0x82, br#"{"signal":9}"#)
    );
    assert_eq!(stream(&[Reply::Done])[8..], [0x81, 0, 0, 0, 0]);
    assert_eq!(
        stream(&[Reply::Stdout(b"o".to_vec()), Reply::Stderr(b"e".to_vec())])[8..],
        *b"\x84\x01\0\0\0o\x85\x01\0\0\0e"
    );
}

#[test]
fn version_mismatch_is_reported_before_any_frame() {
    for peer in [0, PROTOCOL_VERSION + 1, u32::MAX] {
        let mut decoder = Decoder::<Request>::new();
        decoder.push(b"phpl");
        decoder.push(&peer.to_le_bytes());
        decoder.push(&[0xff; 32]);
        assert_eq!(decoder.next(), Err(Error::VersionMismatch { peer }));
        assert_eq!(decoder.next(), Err(Error::VersionMismatch { peer }));
    }
}

#[test]
fn foreign_peer_is_rejected() {
    let mut decoder = Decoder::<Reply>::new();
    decoder.push(b"HTTP/1.1");
    assert_eq!(decoder.next(), Err(Error::BadMagic));
}

#[test]
fn unknown_and_reversed_kinds_are_rejected() {
    for kind in 0..=u8::MAX {
        let header = frame(kind, b"");
        if !(0x01..=0x06).contains(&kind) {
            assert_eq!(decode::<Request>(&header), Err(Error::UnknownKind(kind)));
        }
        if !(0x81..=0x85).contains(&kind) {
            assert_eq!(decode::<Reply>(&header), Err(Error::UnknownKind(kind)));
        }
    }
}

#[test]
fn oversized_length_is_rejected_from_the_header_alone() {
    fn check<M: Message + PartialEq + Debug>(kind: u8, max: usize) {
        for len in [max + 1, u32::MAX as usize] {
            let mut header = vec![kind];
            header.extend_from_slice(&(len as u32).to_le_bytes());
            assert_eq!(
                decode::<M>(&header),
                Err(Error::TooLong { kind, len, max }),
                "kind {kind:#04x}"
            );
        }
        // 上限ちょうどなら本体を待つ
        let mut header = vec![kind];
        header.extend_from_slice(&(max as u32).to_le_bytes());
        if max > 0 {
            assert_eq!(decode::<M>(&header), Ok(vec![]));
        }
    }
    for kind in 0x01..=0x04 {
        check::<Request>(kind, MAX_JSON);
    }
    check::<Request>(0x05, MAX_DATA);
    check::<Request>(0x06, 0);
    check::<Reply>(0x81, 0);
    check::<Reply>(0x82, MAX_REPLY_JSON);
    check::<Reply>(0x83, MAX_REPLY_JSON);
    check::<Reply>(0x84, MAX_DATA);
    check::<Reply>(0x85, MAX_DATA);
}

#[test]
fn data_up_to_the_limit_passes_and_longer_is_not_encoded() {
    let full = vec![Reply::Stdout(vec![7; MAX_DATA])];
    assert_eq!(decode::<Reply>(&stream(&full)[8..]), Ok(full));

    let mut out = b"kept".to_vec();
    assert_eq!(
        Request::Stdin(vec![0; MAX_DATA + 1]).encode(&mut out),
        Err(Error::TooLong {
            kind: 0x05,
            len: MAX_DATA + 1,
            max: MAX_DATA
        })
    );
    assert_eq!(out, b"kept");
}

#[test]
fn json_size_is_bounded() {
    let exec = |argument: String| {
        Request::Exec(Exec {
            command: vec![argument],
            env: BTreeMap::new(),
            cwd: "/work".into(),
            user: "user".into(),
        })
    };
    // 最も膨らむ文字でも、セッションプロトコルの上限までは送れる
    let largest = vec![exec("\u{1}".repeat(64 * 1024))];
    assert_eq!(decode::<Request>(&stream(&largest)[8..]), Ok(largest));

    let mut out = Vec::new();
    let error = exec("a".repeat(MAX_JSON)).encode(&mut out).unwrap_err();
    assert!(matches!(error, Error::TooLong { kind: 0x02, .. }));
    assert!(out.is_empty());
}

#[test]
fn invalid_json_is_rejected() {
    let cases: &[(u8, &[u8])] = &[
        (0x01, b""),
        (0x01, b"{"),
        (0x01, b"null"),
        (0x01, b"\xff"),
        (0x01, b"{}"),
        (0x01, br#"{"memory_limit_mb":128}"#),
        (0x01, br#"{"memory_limit_mb":128,"session_timeout_ms":1,"idle_timeout_ms":1,"jit":false} x"#),
        (0x01, br#"{"memory_limit_mb":128,"kvm":true,"session_timeout_ms":1,"idle_timeout_ms":1,"jit":false}"#),
        (0x01, br#"{"memory_limit_mb":128,"memory_limit_mb":64,"session_timeout_ms":1,"idle_timeout_ms":1,"jit":false}"#),
        (0x01, br#"{"memory_limit_mb":"128","session_timeout_ms":1,"idle_timeout_ms":1,"jit":false}"#),
        (0x01, br#"{"memory_limit_mb":128.0,"session_timeout_ms":1,"idle_timeout_ms":1,"jit":false}"#),
        (0x01, br#"{"memory_limit_mb":-1,"session_timeout_ms":1,"idle_timeout_ms":1,"jit":false}"#),
        (0x01, br#"{"memory_limit_mb":4294967296,"session_timeout_ms":1,"idle_timeout_ms":1,"jit":false}"#),
        (0x01, br#"{"memory_limit_mb":128,"session_timeout_ms":1,"idle_timeout_ms":1}"#),
        (0x01, br#"{"memory_limit_mb":128,"session_timeout_ms":1,"idle_timeout_ms":1,"jit":1}"#),
        (0x02, br#"{"command":["id"],"env":{},"cwd":"/"}"#),
        (0x02, br#"{"command":"id","env":{},"cwd":"/","user":"u"}"#),
        (0x02, br#"{"command":[1],"env":{},"cwd":"/","user":"u"}"#),
        (
            0x02,
            br#"{"command":[],"env":{"A":1},"cwd":"/","user":"u"}"#,
        ),
        (0x02, br#"{"command":[],"env":{},"cwd":null,"user":"u"}"#),
        (
            0x02,
            b"{\"command\":[\"\xff\"],\"env\":{},\"cwd\":\"/\",\"user\":\"u\"}",
        ),
        (0x03, br#"{"path":"/a"}"#),
        (0x03, br#"{"path":"/a","size":1,"mode":1}"#),
        (0x04, br#"{"path":["/a"],"max_bytes":1}"#),
    ];
    for (kind, json) in cases {
        let result = decode::<Request>(&frame(*kind, json));
        assert!(
            matches!(&result, Err(Error::Json { kind: k, .. }) if k == kind),
            "{} -> {result:?}",
            json.escape_ascii()
        );
    }

    let cases: &[(u8, &[u8])] = &[
        (0x82, b"{}"),
        (0x82, br#"{"code":256}"#),
        (0x82, br#"{"code":-1}"#),
        (0x82, br#"{"code":0,"signal":9}"#),
        (0x82, br#"{"other":0}"#),
        (0x83, br#"{"file":{"code":"other","message":""}}"#),
        (0x83, br#"{"file":{"message":""}}"#),
        (0x83, br#"{"engine":{"message":"","extra":1}}"#),
        (0x83, br#"{"engine":{"message":1}}"#),
        (0x83, br#""engine""#),
    ];
    for (kind, json) in cases {
        let result = decode::<Reply>(&frame(*kind, json));
        assert!(
            matches!(&result, Err(Error::Json { kind: k, .. }) if k == kind),
            "{} -> {result:?}",
            json.escape_ascii()
        );
    }

    let nested = "[".repeat(MAX_JSON);
    let result = decode::<Request>(&frame(0x01, nested.as_bytes()));
    assert!(matches!(result, Err(Error::Json { .. })));
}

#[test]
fn error_keeps_messages_before_it_and_repeats() {
    let mut decoder = Decoder::<Reply>::new();
    decoder.push(&stream(&[Reply::Done]));
    decoder.push(&[0xff; 5]);
    assert_eq!(decoder.next(), Ok(Some(Reply::Done)));
    assert_eq!(decoder.next(), Err(Error::UnknownKind(0xff)));
    decoder.push(&frame(0x81, b""));
    assert_eq!(decoder.next(), Err(Error::UnknownKind(0xff)));
}

/// 正しいストリームを壊し、不規則に区切って渡しても panic しない。
#[test]
fn random_input_does_not_panic() {
    struct Rng(u64); // xorshift64
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    /// 最後まで復号できたかを返す。
    fn run<M: Message>(rng: &mut Rng, valid: &[u8]) -> bool {
        let mut bytes = valid.to_vec();
        for _ in 0..rng.below(4) {
            let at = rng.below(bytes.len());
            match rng.below(3) {
                0 => bytes[at] = rng.below(256) as u8,
                1 => drop(bytes.remove(at)),
                _ => bytes.insert(at, rng.below(256) as u8),
            }
        }
        let mut decoder = Decoder::<M>::new();
        let mut rest = &bytes[..];
        while !rest.is_empty() {
            let (chunk, tail) = rest.split_at(1 + rng.below(rest.len()));
            rest = tail;
            decoder.push(chunk);
            if drain(&mut decoder).is_err() {
                return false;
            }
        }
        decoder.finish().is_ok()
    }

    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let (requests, replies) = (stream(&requests()), stream(&replies()));
    let mut accepted = 0;
    const ROUNDS: usize = 20_000;
    for _ in 0..ROUNDS {
        accepted += usize::from(run::<Request>(&mut rng, &requests));
        accepted += usize::from(run::<Reply>(&mut rng, &replies));
    }
    // 成功と失敗の両方の経路を通っていること
    assert!((1..ROUNDS * 2).contains(&accepted));
}

#[test]
fn json_error_does_not_echo_peer_values() {
    let key = "secret".repeat(1000);
    let json = format!("{{\"{key}\":1}}");
    let mut bytes = preamble().to_vec();
    bytes.push(0x01);
    bytes.extend_from_slice(&(json.len() as u32).to_le_bytes());
    bytes.extend_from_slice(json.as_bytes());

    let mut decoder = Decoder::<Request>::new();
    decoder.push(&bytes);
    let message = decoder.next().unwrap_err().to_string();
    assert!(
        !message.contains("secret") && message.len() < 200,
        "{message}"
    );
}
