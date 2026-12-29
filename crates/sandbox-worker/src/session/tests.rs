//! kwtty の代わりに、Unix ソケットの反対側から任意のバイト列を送る。

use std::net::Shutdown;
use std::os::unix::net::UnixStream;

use super::*;

const NO_ENV: [(&str, &str); 0] = [];

fn command() -> Command {
    Command::new(&["true"], NO_ENV, "/", "root").unwrap()
}

fn start() -> (Session<UnixStream>, UnixStream) {
    let (host, guest) = UnixStream::pair().unwrap();
    host.set_nonblocking(true).unwrap();
    guest.set_nonblocking(true).unwrap();
    (Session::new(host, command()), guest)
}

fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![kind, 0];
    frame.extend((payload.len() as u16).to_le_bytes());
    frame.extend(payload);
    frame
}

fn opened_with(version: u16, features: u32) -> Vec<u8> {
    let mut payload = version.to_le_bytes().to_vec();
    payload.extend(features.to_le_bytes());
    payload.extend(42_u32.to_le_bytes());
    payload.extend(u32::MAX.to_le_bytes());
    frame(OPENED, &payload)
}

fn opened() -> Vec<u8> {
    opened_with(1, 0xf)
}

/// `bytes` を送って切断したときの、最後の結果。繰り返し呼んでも変わらないことも確かめる。
fn outcome(bytes: &[u8]) -> Result<Event<'static>, ErrorKind> {
    let (mut session, mut guest) = start();
    guest.write_all(bytes).unwrap();
    // 他のテストが起動した子は、exec するまで fd の写しを持つ。閉じるだけでは、その間は切断が伝わらない
    guest.shutdown(Shutdown::Both).unwrap();
    drop(guest);
    loop {
        let outcome = match session.poll() {
            Ok(Some(Event::Stdout(_) | Event::Stderr(_))) => continue,
            Ok(Some(Event::Exited(status))) => Ok(Event::Exited(status)),
            Ok(Some(Event::StartFailed(message))) => Ok(Event::StartFailed(message)),
            Ok(None) => panic!("切断した後に待っている"),
            Err(error) => Err(error.kind()),
        };
        let again = match session.poll() {
            Ok(Some(event)) => format!("{:?}", Ok::<_, ErrorKind>(event)),
            Ok(None) => "None".to_owned(),
            Err(error) => format!("{:?}", Err::<Event, _>(error.kind())),
        };
        assert_eq!(format!("{outcome:?}"), again);
        return outcome;
    }
}

fn after_open(frames: &[Vec<u8>]) -> Result<Event<'static>, ErrorKind> {
    outcome(&[opened(), frames.concat()].concat())
}

#[test]
fn open_has_the_layout_that_kwtty_reads() {
    let command = Command::new(&["a b", ""], [("K", "v=\n")], "/w", "root").unwrap();
    let mut expected = vec![1, 1, 48, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    expected.extend(b"\x85\0\0");
    expected.extend(b"\x87\x04\0root");
    expected.extend(b"\x84\x02\0/w");
    expected.extend(b"\x82\x05\0K=v=\n");
    expected.extend(b"\x83\x03\0a b");
    expected.extend(b"\x83\0\0");
    expected[2] = (expected.len() - HEADER) as u8;
    assert_eq!(command.open, expected);
}

#[test]
fn invalid_commands_are_told_apart() {
    let new = |args: &[&str], env: &[(&str, &str)], cwd: &str, user: &str| {
        Command::new(args, env.iter().copied(), cwd, user).map(|_| ())
    };
    use InvalidCommand::{EnvName, NoCwd, NoProgram, Nul, User};
    assert_eq!(new(&["a"], &[("K", "")], "/", "0"), Ok(()));
    assert_eq!(new(&[], &[], "/", "root"), Err(NoProgram));
    assert_eq!(new(&["", "a"], &[], "/", "root"), Err(NoProgram));
    assert_eq!(new(&["a"], &[], "", "root"), Err(NoCwd));
    assert_eq!(new(&["a"], &[], "/", ""), Err(User));
    assert_eq!(new(&["a"], &[], "/", &"u".repeat(64)), Ok(()));
    assert_eq!(new(&["a"], &[], "/", &"u".repeat(65)), Err(User));
    assert_eq!(new(&["a"], &[("", "v")], "/", "root"), Err(EnvName));
    assert_eq!(new(&["a"], &[("K=L", "v")], "/", "root"), Err(EnvName));
    assert_eq!(new(&["a\0b"], &[], "/", "root"), Err(Nul));
    assert_eq!(new(&["a", "\0"], &[], "/", "root"), Err(Nul));
    assert_eq!(new(&["a"], &[("K\0", "v")], "/", "root"), Err(Nul));
    assert_eq!(new(&["a"], &[("K", "v\0L=w")], "/", "root"), Err(Nul));
    assert_eq!(new(&["a"], &[], "/\0", "root"), Err(Nul));
    assert_eq!(new(&["a"], &[], "/", "root\0"), Err(Nul));
}

#[test]
fn open_is_limited_to_a_frame() {
    let new = |len: usize| Command::new(&["a", &"x".repeat(len)], NO_ENV, "/", "root");
    let overhead = command().open.len() - HEADER - "true".len() + "a".len() + OPTION_HEADER;
    let longest = MAX_OPEN - overhead;
    assert_eq!(new(longest).unwrap().open[2..4], [0xff, 0xff]);
    for len in [longest + 1, 1 << 16, 1 << 20] {
        let error = InvalidCommand::TooLong {
            len: overhead + len,
            max: MAX_OPEN,
        };
        assert_eq!(new(len).unwrap_err(), error);
    }
    // 1 つずつは短くても、合計で数える
    let many = vec!["x"; 20_000];
    assert!(matches!(
        Command::new(&many, NO_ENV, "/", "root"),
        Err(InvalidCommand::TooLong { .. })
    ));
}

#[test]
fn frames_may_arrive_in_pieces() {
    let (mut session, mut guest) = start();
    assert_eq!(session.poll().unwrap(), None);
    let bytes = [
        opened(),
        frame(STDOUT, b"out"),
        frame(STDERR, b"err"),
        frame(EXIT, &[0, 7, 0]),
    ]
    .concat();
    let mut events = Vec::new();
    for byte in bytes {
        guest.write_all(&[byte]).unwrap();
        if let Some(event) = session.poll().unwrap() {
            events.push(format!("{event:?}"));
        }
    }
    let expected = [
        Event::Stdout(b"out"),
        Event::Stderr(b"err"),
        Event::Exited(ExitStatus::Code(7)),
    ];
    assert_eq!(events, expected.map(|event| format!("{event:?}")));
}

#[test]
fn endings_are_told_apart() {
    let exited = |status| Ok(Event::Exited(status));
    assert_eq!(
        after_open(&[frame(EXIT, &[0, 255, 0])]),
        exited(ExitStatus::Code(255))
    );
    assert_eq!(
        after_open(&[frame(EXIT, &[1, 9, 1])]),
        exited(ExitStatus::Signal(9))
    );
    // 開始の前の ERROR だけが、開始の失敗になる
    assert_eq!(
        outcome(&frame(ERROR, b"no user \xff")),
        Ok(Event::StartFailed("no user \u{fffd}".to_owned()))
    );
    assert_eq!(
        outcome(&frame(ERROR, b"")),
        Ok(Event::StartFailed(String::new()))
    );
    assert_eq!(
        after_open(&[frame(ERROR, b"broken")]),
        Err(ErrorKind::InvalidData)
    );
}

#[test]
fn connection_that_ends_early_is_an_error() {
    let exit = frame(EXIT, &[0, 0, 0]);
    let whole = [opened(), frame(STDOUT, b"out"), exit].concat();
    for len in 0..whole.len() {
        assert_eq!(
            outcome(&whole[..len]),
            Err(ErrorKind::UnexpectedEof),
            "{len}"
        );
    }
    assert!(outcome(&whole).is_ok());
}

#[test]
fn malformed_frames_are_errors() {
    let violation = Err(ErrorKind::InvalidData);
    let exit = [0, 0, 0];

    // 開始の前
    for bytes in [
        frame(STDOUT, b"out"),
        frame(STDERR, b"err"),
        frame(EXIT, &exit),
        frame(OPENED, &[1; 13]),
        frame(OPENED, &[1; 18]),
        opened_with(0, 0xf),
        opened_with(2, 0xf),
        opened_with(1, 1),
        opened_with(1, 4),
        frame(ERROR, &[b'x'; 256]),
    ] {
        assert_eq!(outcome(&bytes), violation, "{bytes:?}");
    }

    // 開始の後
    for bytes in [
        opened(),
        frame(STDOUT, b""),
        frame(STDERR, b""),
        frame(STDOUT, &[0; MAX_OUTPUT + 1]),
        frame(STDERR, &[0; u16::MAX as usize]),
        frame(EXIT, &[0, 0]),
        frame(EXIT, &[0, 0, 0, 0]),
        frame(EXIT, &[2, 0, 0]),
        frame(EXIT, &[1, 0, 0]),
        frame(EXIT, &[1, 65, 0]),
        frame(ERROR, &[b'x'; 256]),
    ] {
        assert_eq!(
            after_open(std::slice::from_ref(&bytes)),
            violation,
            "{:?}",
            &bytes[..4]
        );
    }

    // 本体を待たずに断る
    for kind in (0..=255).filter(|kind| ![STDOUT, EXIT, ERROR, STDERR].contains(kind)) {
        let (mut session, mut guest) = start();
        guest.write_all(&opened()).unwrap();
        guest.write_all(&[kind, 0, 1, 0]).unwrap();
        let error = session.poll().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData, "{kind}");
    }
}

#[test]
fn random_bytes_do_not_panic() {
    let mut state = 1_u32;
    let mut random = || {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
        state >> 16
    };
    for round in 0..2000 {
        let mut bytes = if round % 2 == 0 { opened() } else { Vec::new() };
        for _ in 0..random() % 8 {
            // ありそうな種類と長さに寄せる
            let len = random() % 20;
            bytes.extend([(random() % 10) as u8, random() as u8, len as u8, 0]);
            bytes.extend((0..len).map(|_| (random() % 4) as u8));
        }
        let _ = outcome(&bytes);
    }
}

#[test]
fn stdin_is_framed_and_ends_with_eof() {
    let (mut session, mut guest) = start();
    let data: Vec<u8> = (0..100_000_u32).map(|i| (i % 251) as u8).collect();
    let mut rest = &data[..];
    let mut received = Vec::new();
    let mut buffer = vec![0; 1 << 16];
    let mut receive = |received: &mut Vec<u8>| {
        while let Ok(count) = guest.read(&mut buffer) {
            received.extend(&buffer[..count]);
        }
    };
    while !rest.is_empty() {
        rest = &rest[session.write_stdin(rest)..];
        receive(&mut received);
    }
    assert_eq!(session.write_stdin(b""), 0);
    session.end_stdin();
    session.end_stdin();
    while !session.outbox.is_empty() {
        receive(&mut received);
        assert_eq!(session.poll().unwrap(), None);
    }
    receive(&mut received);

    let mut frames = &received[..];
    let mut next = || {
        let (header, rest) = frames.split_at(HEADER);
        let len = usize::from(u16::from_le_bytes([header[2], header[3]]));
        let (payload, rest) = rest.split_at(len);
        frames = rest;
        (header[0], payload, frames.is_empty())
    };
    assert_eq!(next().0, OPEN);
    let mut stdin: Vec<u8> = Vec::new();
    loop {
        match next() {
            (STDIN, payload, false) => stdin.extend(payload),
            last => {
                assert_eq!(last, (STDIN_EOF, &[][..], true));
                break;
            }
        }
    }
    assert!(stdin == data);
}

#[test]
fn stdin_waits_for_a_guest_that_does_not_read() {
    let (mut session, mut guest) = start();
    guest.write_all(&opened()).unwrap();
    let data = [0; MAX_STDIN];
    let mut accepted = 0;
    loop {
        match session.write_stdin(&data) {
            0 => break,
            count => accepted += count,
        }
        assert!(accepted < 16 << 20, "際限なく受け付ける");
    }
    // 詰まっていても、出力と終了は届く
    guest.write_all(&frame(STDERR, b"busy")).unwrap();
    assert_eq!(session.poll().unwrap(), Some(Event::Stderr(b"busy")));
    assert_eq!(session.poll().unwrap(), None);
    assert_eq!(session.write_stdin(&data), 0);
    assert!(session.outbox.len() <= HEADER + MAX_STDIN);
    guest.write_all(&frame(EXIT, &[0, 0, 0])).unwrap();
    let exited = Some(Event::Exited(ExitStatus::Code(0)));
    assert_eq!(session.poll().unwrap(), exited);
    // 終わった後の stdin は捨てる
    assert_eq!(session.write_stdin(&data), data.len());
    session.end_stdin();
    assert_eq!(session.poll().unwrap(), exited);
}

#[test]
fn failed_writes_do_not_hide_the_exit_status() {
    let (mut session, mut guest) = start();
    let mut sent = [0; 256];
    assert_eq!(session.poll().unwrap(), None);
    // 未読のデータを残して閉じると、相手には切断ではなくリセットになるため、読み切る
    assert!(guest.read(&mut sent).unwrap() > 0);
    guest
        .write_all(&[opened(), frame(EXIT, &[0, 3, 0])].concat())
        .unwrap();
    guest.shutdown(Shutdown::Both).unwrap(); // outcome と同じ理由
    drop(guest);
    assert_eq!(session.write_stdin(&[0; 100_000]), MAX_STDIN);
    assert_eq!(session.write_stdin(&[0; 100_000]), 100_000);
    session.end_stdin();
    let exited = Some(Event::Exited(ExitStatus::Code(3)));
    assert_eq!(session.poll().unwrap(), exited);
}
