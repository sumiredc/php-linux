//! カーネルの代わりに、ホスト関数を直接呼ぶ模擬のゲストを使う。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use super::*;
use crate::memory::Memory;
use crate::wasi::Wasi;

const GUEST_CID: u32 = 3;
const PORT: u32 = 1022;
const GUEST_MAX_PAYLOAD: usize = 1000;
const TIMEOUT: Duration = Duration::from_secs(10);

const HEADER_AT: u64 = 0;
const PAYLOAD_AT: u64 = 0x1_0000;
const PACKET_AT: u64 = 0x4_0000;
const MEMORY_PAGES: u64 = 8;

struct Guest {
    host: Host,
    /// ゲストの受信バッファの大きさと、そこから取り出した量
    buf_alloc: u32,
    fwd_cnt: u32,
}

struct Packet {
    header: Header,
    payload: Vec<u8>,
}

impl Guest {
    fn new() -> Self {
        let guest = Self::without_driver();
        let max_packet = (HEADER_SIZE + GUEST_MAX_PAYLOAD) as u32;
        assert_eq!(guest.start(GUEST_CID, max_packet), 0);
        guest
    }

    fn without_driver() -> Self {
        Self {
            host: Host::new(
                Memory::new(MEMORY_PAGES, MEMORY_PAGES).unwrap(),
                Handle::new().unwrap(),
                Wasi::new(Vec::new(), Vec::new()),
            ),
            buf_alloc: 1 << 20,
            fwd_cnt: 0,
        }
    }

    fn start(&self, cid: u32, max_packet: u32) -> i32 {
        // SAFETY: host は生きている
        unsafe { w2c_unkernel_wasm_driver_vsock_init(&self.host, cid, max_packet) as i32 }
    }

    /// 送った側から見た、`request` で始まった接続のヘッダー
    fn header(&self, request: &Packet, op: u16) -> Header {
        Header {
            src_cid: GUEST_CID.into(),
            dst_cid: HOST_CID,
            src_port: request.header.dst_port,
            dst_port: request.header.src_port,
            kind: TYPE_STREAM,
            op,
            buf_alloc: self.buf_alloc,
            fwd_cnt: self.fwd_cnt,
            ..Header::default()
        }
    }

    fn send_raw(&self, header: &Header, payload: &[u8]) -> i32 {
        let memory = &self.host.memory;
        memory.write(HEADER_AT, &header.encode()).unwrap();
        memory.write(PAYLOAD_AT, payload).unwrap();
        let len = payload.len() as u32;
        // SAFETY: host は生きている
        unsafe {
            w2c_unkernel_wasm_driver_vsock_send(&self.host, HEADER_AT, PAYLOAD_AT, len) as i32
        }
    }

    fn send(&self, request: &Packet, op: u16, flags: u32, payload: &[u8]) {
        let header = Header {
            flags,
            len: payload.len() as u32,
            ..self.header(request, op)
        };
        assert_eq!(self.send_raw(&header, payload), 0);
    }

    fn receive(&self) -> Option<Packet> {
        // SAFETY: host は生きている
        let len = unsafe { w2c_unkernel_wasm_driver_vsock_rx_len(&self.host) };
        if len == 0 {
            return None;
        }
        // SAFETY: 同上
        let received = unsafe { w2c_unkernel_wasm_driver_vsock_recv(&self.host, PACKET_AT, len) };
        assert_eq!(received, len);
        let header = Header::decode(&self.host.memory.read_array(PACKET_AT, 0).unwrap());
        assert_eq!(header.len as usize, len as usize - HEADER_SIZE);
        let mut payload = vec![0; header.len as usize];
        let start = PACKET_AT + HEADER_SIZE as u64;
        self.host.memory.read(start, &mut payload).unwrap();
        Some(Packet { header, payload })
    }

    fn expect(&self, op: u16) -> Packet {
        let packet = self.receive().expect("パケットがない");
        assert_eq!(packet.header.op, op, "{:?}", packet.header);
        packet
    }

    fn expect_nothing(&self) {
        if let Some(packet) = self.receive() {
            panic!("余分なパケット: {:?}", packet.header);
        }
    }

    fn connect(&self) -> (VsockStream, Packet) {
        let stream = self.host.handle.connect(PORT).unwrap();
        let request = self.expect(packet::REQUEST);
        self.send(&request, packet::RESPONSE, 0, &[]);
        stream.finish_connect().unwrap();
        (stream, request)
    }

    /// カーネルの待機と同じように、割り込みが届くまで待つ。
    fn wait_for_irq(&self) {
        let start = Instant::now();
        while self.host.handle.take_irqs() & 1 << Irq::Vsock as u32 == 0 {
            assert!(start.elapsed() < TIMEOUT, "割り込みが届かない");
            self.host.handle.wait(Some(TIMEOUT));
        }
    }
}

fn is_ready(stream: &VsockStream) -> bool {
    stream.event.wait(Some(Duration::ZERO))
}

fn read(mut stream: &VsockStream, len: usize) -> io::Result<Vec<u8>> {
    let mut buffer = vec![0; len];
    let count = stream.read(&mut buffer)?;
    buffer.truncate(count);
    Ok(buffer)
}

fn kind<T>(result: io::Result<T>) -> ErrorKind {
    result.err().expect("エラーになる").kind()
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len as u32)
        .map(|i| (i.wrapping_mul(0x9e37_79b1) >> 24) as u8)
        .collect()
}

#[test]
fn header_layout_matches_virtio() {
    let header = Header {
        src_cid: 0x0102_0304_0506_0708,
        dst_cid: 2,
        src_port: 3,
        dst_port: 4,
        len: 5,
        kind: 6,
        op: 7,
        flags: 8,
        buf_alloc: 9,
        fwd_cnt: 10,
    };
    let raw = header.encode();
    assert_eq!(raw[..8], [8, 7, 6, 5, 4, 3, 2, 1]);
    let rest = [
        2, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0, 5, 0, 0, 0, 6, 0, 7, 0, 8, 0, 0, 0, 9, 0,
        0, 0, 10, 0, 0, 0,
    ];
    assert_eq!(raw[8..], rest);
    assert_eq!(Header::decode(&raw), header);
}

#[test]
fn connects_after_the_driver_starts() {
    let guest = Guest::without_driver();
    let stream = guest.host.handle.connect(PORT).unwrap();
    guest.expect_nothing();
    assert_eq!(guest.host.handle.take_irqs(), 0);
    let max_packet = (HEADER_SIZE + GUEST_MAX_PAYLOAD) as u32;
    assert_eq!(guest.start(GUEST_CID, HEADER_SIZE as u32), EINVAL);
    assert_eq!(guest.start(GUEST_CID, max_packet), 0);
    assert_eq!(guest.start(GUEST_CID, max_packet), EINVAL);

    let request = guest.expect(packet::REQUEST);
    let header = &request.header;
    assert_eq!((header.src_cid, header.dst_cid), (HOST_CID, 3));
    assert_eq!(header.dst_port, PORT);
    assert_eq!(header.buf_alloc as usize, RECEIVE_BUFFER);
    guest.expect_nothing();

    // 答えが届くまでは、どの操作も待たせる
    assert_eq!(kind(stream.finish_connect()), ErrorKind::WouldBlock);
    assert_eq!(kind((&stream).write(b"x")), ErrorKind::WouldBlock);
    assert_eq!(kind(read(&stream, 1)), ErrorKind::WouldBlock);
    assert!(!is_ready(&stream));
    guest.send(&request, packet::RESPONSE, 0, &[]);
    assert!(is_ready(&stream));
    stream.finish_connect().unwrap();
    assert!(!is_ready(&stream));
}

#[test]
fn refusal_is_reported() {
    let guest = Guest::new();
    let stream = guest.host.handle.connect(PORT).unwrap();
    assert_eq!(kind(read(&stream, 1)), ErrorKind::WouldBlock);
    let request = guest.expect(packet::REQUEST);
    guest.send(&request, packet::RESET, 0, &[]);
    assert!(is_ready(&stream));
    assert_eq!(kind(stream.finish_connect()), ErrorKind::ConnectionRefused);
    assert_eq!(kind(read(&stream, 1)), ErrorKind::ConnectionRefused);
    assert_eq!(kind((&stream).write(b"x")), ErrorKind::ConnectionRefused);
    drop(stream);
    guest.expect_nothing();
}

#[test]
fn connections_from_the_guest_are_refused() {
    let guest = Guest::new();
    for (dst_cid, dst_port) in [(HOST_CID, 564), (HOST_CID, FIRST_HOST_PORT), (99, 1)] {
        let request = Header {
            src_cid: GUEST_CID.into(),
            dst_cid,
            src_port: 1234,
            dst_port,
            kind: TYPE_STREAM,
            op: packet::REQUEST,
            ..Header::default()
        };
        assert_eq!(guest.send_raw(&request, &[]), 0);
        let reset = guest.expect(packet::RESET).header;
        assert_eq!((reset.src_cid, reset.dst_cid), (dst_cid, 3));
        assert_eq!((reset.src_port, reset.dst_port), (dst_port, 1234));

        // RESET には返事をしない
        let reset = Header {
            op: packet::RESET,
            ..request
        };
        assert_eq!(guest.send_raw(&reset, &[]), 0);
        guest.expect_nothing();
    }
}

/// どちらの受信バッファよりも大きいデータを、同時に両方向へ流す。
#[test]
fn large_data_flows_both_ways_within_the_credit() {
    const GUEST_BUFFER: usize = 10_000;
    let to_guest = pattern(3 * SEND_BUFFER + 7);
    let to_host = pattern(3 * RECEIVE_BUFFER + 11);

    let (connection, connected) = mpsc::channel();
    let (sent, received) = (to_guest.clone(), to_host.clone());
    let (ready, handle) = mpsc::channel::<Handle>();
    // Host はスレッドを移せないため、ゲストのスレッドの中で作る
    let guest = thread::spawn(move || {
        let mut guest = Guest::new();
        guest.buf_alloc = GUEST_BUFFER as u32;
        ready.send(guest.host.handle.clone()).unwrap();
        guest.wait_for_irq();
        let request = guest.expect(packet::REQUEST);
        guest.send(&request, packet::RESPONSE, 0, &[]);
        connection.send(()).unwrap();

        let mut buffer = Vec::new();
        let mut taken = Vec::new();
        let (mut sent_cnt, mut credit) = (0, RECEIVE_BUFFER);
        let mut finished = false;
        while !finished || sent_cnt < to_host.len() {
            let mut progressed = false;
            while let Some(packet) = guest.receive() {
                progressed = true;
                let header = &packet.header;
                credit = header.fwd_cnt as usize + header.buf_alloc as usize;
                match header.op {
                    packet::DATA => buffer.extend(packet.payload),
                    packet::CREDIT_REQUEST => guest.send(&request, packet::CREDIT_UPDATE, 0, &[]),
                    packet::SHUTDOWN => finished = true,
                    _ => assert_eq!(header.op, packet::CREDIT_UPDATE),
                }
                assert!(buffer.len() <= GUEST_BUFFER, "ゲストの受信枠を超えた");
            }
            // 受信バッファが埋まってから読む
            if !buffer.is_empty() {
                guest.fwd_cnt += buffer.len() as u32;
                taken.append(&mut buffer);
                guest.send(&request, packet::CREDIT_UPDATE, 0, &[]);
                progressed = true;
            }
            let count = (credit - sent_cnt)
                .min(to_host.len() - sent_cnt)
                .min(30_000);
            if count > 0 {
                let payload = &to_host[sent_cnt..][..count];
                guest.send(&request, packet::DATA, 0, payload);
                sent_cnt += count;
                progressed = true;
            }
            if !progressed {
                guest.wait_for_irq();
            }
        }
        guest.send(&request, packet::SHUTDOWN, packet::SHUTDOWN_SEND, &[]);
        assert!(taken == sent, "ゲストが受け取ったデータが違う");
    });

    let stream = handle.recv().unwrap().connect(PORT).unwrap();
    connected.recv_timeout(TIMEOUT).unwrap();
    let start = Instant::now();
    let (mut rest, mut all) = (to_guest.as_slice(), Vec::new());
    loop {
        assert!(start.elapsed() < TIMEOUT, "時間切れ");
        let mut blocked = true;
        match (&stream).write(rest) {
            Ok(count) if count > 0 => {
                rest = &rest[count..];
                blocked = false;
                if rest.is_empty() {
                    stream.shutdown_write();
                }
            }
            Ok(_) => {}
            Err(error) => assert_eq!(error.kind(), ErrorKind::WouldBlock, "{error}"),
        }
        match read(&stream, 50_000) {
            Ok(bytes) if bytes.is_empty() => break,
            Ok(bytes) => {
                all.extend(bytes);
                blocked = false;
            }
            Err(error) => assert_eq!(error.kind(), ErrorKind::WouldBlock, "{error}"),
        }
        if blocked {
            stream.wait(Some(TIMEOUT));
        }
    }
    assert!(rest.is_empty());
    assert!(all == received, "ホストが受け取ったデータが違う");
    guest.join().unwrap();
}

#[test]
fn sending_stops_without_credit() {
    let mut guest = Guest::new();
    guest.buf_alloc = 10;
    let (stream, request) = guest.connect();
    assert_eq!((&stream).write(b"0123456789abcdef").unwrap(), 16);
    assert_eq!(guest.expect(packet::DATA).payload, b"0123456789");
    // 枠が増えるまで、尋ねるのは 1 回だけ
    guest.expect(packet::CREDIT_REQUEST);
    guest.expect_nothing();
    guest.send(&request, packet::CREDIT_UPDATE, 0, &[]);
    guest.expect_nothing();

    // 送信バッファが埋まると待たせ、空くと知らせる
    let mut filled = 16;
    let error = loop {
        match (&stream).write(&[b'x'; 100_000]) {
            Ok(count) => filled += count,
            Err(error) => break error,
        }
    };
    assert_eq!(error.kind(), ErrorKind::WouldBlock);
    assert_eq!(filled - 10, SEND_BUFFER);
    assert!(!is_ready(&stream));
    guest.fwd_cnt = 10;
    guest.send(&request, packet::CREDIT_UPDATE, 0, &[]);
    assert!(!is_ready(&stream));
    assert_eq!(guest.expect(packet::DATA).payload, b"abcdefxxxx");
    assert!(is_ready(&stream));
    assert_eq!((&stream).write(&[0; 100]).unwrap(), 10);

    // 送った量より多く読んだと言うゲストには、何も送らない
    guest.expect(packet::CREDIT_REQUEST);
    guest.fwd_cnt = 1000;
    guest.send(&request, packet::CREDIT_UPDATE, 0, &[]);
    guest.expect_nothing();
}

#[test]
fn packets_stay_within_the_size_the_driver_takes() {
    let guest = Guest::new();
    let (stream, _) = guest.connect();
    let data = pattern(3 * GUEST_MAX_PAYLOAD - 1);
    assert_eq!((&stream).write(&data).unwrap(), data.len());
    let mut received = Vec::new();
    while let Some(packet) = guest.receive() {
        assert!(packet.payload.len() <= GUEST_MAX_PAYLOAD);
        received.extend(packet.payload);
    }
    assert_eq!(received, data);
}

/// 大きさを偽るドライバーにも、決まった大きさまでしか渡さない。
#[test]
fn the_size_the_driver_tells_is_bounded() {
    let guest = Guest::without_driver();
    for too_small in [0, HEADER_SIZE as u32 - 1, HEADER_SIZE as u32] {
        assert_eq!(guest.start(GUEST_CID, too_small), EINVAL);
    }
    assert_eq!(guest.start(GUEST_CID, u32::MAX), 0);
    let (stream, _) = guest.connect();
    (&stream).write_all(&[1; SEND_BUFFER]).unwrap();
    for _ in 0..SEND_BUFFER / MAX_PAYLOAD as usize {
        let packet = guest.expect(packet::DATA);
        assert_eq!(packet.payload.len(), MAX_PAYLOAD as usize);
    }
    guest.expect_nothing();
}

/// 復元する接続はないため、何を尋ねられても「ない」と答える。
#[test]
fn no_connection_is_kept() {
    let guest = Guest::new();
    let (_stream, request) = guest.connect();
    let host_port = request.header.src_port;
    for (guest_port, host_port) in [(PORT, host_port), (0, 0), (u32::MAX, u32::MAX)] {
        // SAFETY: host は生きている
        let kept =
            unsafe { w2c_unkernel_wasm_driver_vsock_keep(&guest.host, guest_port, host_port) };
        assert_eq!(kept, 0);
    }
}

#[test]
fn a_packet_does_not_change_after_its_length_is_told() {
    let guest = Guest::new();
    let (stream, _) = guest.connect();
    (&stream).write_all(b"first").unwrap();
    // SAFETY: host は生きている
    let len = unsafe { w2c_unkernel_wasm_driver_vsock_rx_len(&guest.host) };
    assert_eq!(len as usize, HEADER_SIZE + 5);
    (&stream).write_all(b"second").unwrap();
    assert_eq!(guest.expect(packet::DATA).payload, b"first");
    assert_eq!(guest.expect(packet::DATA).payload, b"second");
}

#[test]
fn reading_returns_the_credit() {
    let mut guest = Guest::new();
    let (stream, request) = guest.connect();
    guest.send(&request, packet::DATA, 0, &vec![1; RECEIVE_BUFFER / 4]);
    assert_eq!(read(&stream, 100).unwrap().len(), 100);
    guest.expect_nothing();
    while read(&stream, 100_000).is_ok() {}
    let update = guest.expect(packet::CREDIT_UPDATE).header;
    assert_eq!(update.fwd_cnt as usize, RECEIVE_BUFFER / 4);
    guest.expect_nothing();

    guest.send(&request, packet::CREDIT_REQUEST, 0, &[]);
    guest.send(&request, packet::CREDIT_REQUEST, 0, &[]);
    guest.expect(packet::CREDIT_UPDATE);
    guest.expect_nothing();

    // 受信バッファが小さいゲストは、送る量もそれに合わせるため、早く知らせる
    guest.buf_alloc = 400;
    guest.send(&request, packet::DATA, 0, &[1; 100]);
    assert_eq!(read(&stream, 1000).unwrap().len(), 100);
    guest.expect(packet::CREDIT_UPDATE);
}

#[test]
fn each_direction_closes_on_its_own() {
    let guest = Guest::new();
    let (stream, request) = guest.connect();
    (&stream).write_all(b"last").unwrap();
    stream.shutdown_write();
    assert_eq!(kind((&stream).write(b"x")), ErrorKind::BrokenPipe);
    // 書いた物を送ってから閉じる
    assert_eq!(guest.expect(packet::DATA).payload, b"last");
    let shutdown = guest.expect(packet::SHUTDOWN).header;
    assert_eq!(shutdown.flags, packet::SHUTDOWN_SEND);

    guest.send(&request, packet::DATA, 0, b"answer");
    assert_eq!(read(&stream, 100).unwrap(), b"answer");
    assert_eq!(kind(read(&stream, 1)), ErrorKind::WouldBlock);
    guest.send(&request, packet::SHUTDOWN, packet::SHUTDOWN_SEND, &[]);
    assert!(is_ready(&stream));
    assert_eq!(read(&stream, 1).unwrap(), b"");
    guest.expect_nothing();
}

#[test]
fn data_before_the_guest_closes_is_readable() {
    let guest = Guest::new();
    let (stream, request) = guest.connect();
    guest.send(&request, packet::DATA, 0, b"last words");
    let both = packet::SHUTDOWN_SEND | packet::SHUTDOWN_RECEIVE;
    guest.send(&request, packet::SHUTDOWN, both, &[]);
    // ゲストの close は、RESET で完了する
    guest.expect(packet::RESET);
    assert_eq!(kind((&stream).write(b"x")), ErrorKind::BrokenPipe);
    assert_eq!(read(&stream, 4).unwrap(), b"last");
    assert_eq!(read(&stream, 100).unwrap(), b" words");
    assert_eq!(read(&stream, 100).unwrap(), b"");
    drop(stream);
    guest.expect_nothing();
}

#[test]
fn reset_by_the_guest_ends_both_directions() {
    let guest = Guest::new();
    let (stream, request) = guest.connect();
    guest.send(&request, packet::DATA, 0, b"data");
    guest.send(&request, packet::RESET, 0, &[]);
    assert_eq!(read(&stream, 100).unwrap(), b"data");
    assert_eq!(kind(read(&stream, 1)), ErrorKind::ConnectionReset);
    assert_eq!(kind((&stream).write(b"x")), ErrorKind::ConnectionReset);
}

#[test]
fn dropping_a_stream_resets_the_connection() {
    let guest = Guest::new();
    let (stream, request) = guest.connect();
    (&stream).write_all(b"unsent").unwrap();
    drop(stream);
    let reset = guest.expect(packet::RESET).header;
    assert_eq!(reset.src_port, request.header.src_port);
    guest.expect_nothing();
    assert!(guest.host.handle.vsock().connections.is_empty());

    // 行き違いに届いたデータには、RESET を返す
    guest.send(&request, packet::DATA, 0, b"late");
    guest.expect(packet::RESET);

    // まだ知らせていない接続は、何も送らずに消える
    drop(guest.host.handle.connect(PORT).unwrap());
    guest.expect_nothing();
}

#[test]
fn violations_reset_only_that_connection() {
    let guest = Guest::new();
    let (good, _) = guest.connect();
    let full = vec![0; RECEIVE_BUFFER / 4];
    let cases: [&dyn Fn(&Packet); 6] = [
        &|request| {
            for _ in 0..4 {
                guest.send(request, packet::DATA, 0, &full);
            }
            guest.send(request, packet::DATA, 0, &[1]);
        },
        &|request| {
            guest.send(request, packet::SHUTDOWN, packet::SHUTDOWN_SEND, &[]);
            guest.send(request, packet::DATA, 0, &[1]);
        },
        &|request| guest.send(request, packet::REQUEST, 0, &[]),
        &|request| guest.send(request, packet::RESPONSE, 0, &[]),
        &|request| guest.send(request, 0, 0, &[]),
        &|request| guest.send(request, 8, 0, &[]),
    ];
    for violate in cases {
        let (stream, request) = guest.connect();
        violate(&request);
        guest.expect(packet::RESET);
        assert_eq!(kind((&stream).write(b"x")), ErrorKind::InvalidData);
        assert!(
            guest.host.handle.vsock().connections[&stream.host_port]
                .received
                .len()
                <= RECEIVE_BUFFER
        );
        drop(stream);
        guest.expect_nothing();
    }

    // 接続の前のデータ
    let stream = guest.host.handle.connect(PORT).unwrap();
    let request = guest.expect(packet::REQUEST);
    guest.send(&request, packet::DATA, 0, &[1]);
    guest.expect(packet::RESET);
    assert_eq!(kind(stream.finish_connect()), ErrorKind::InvalidData);

    // 要求を受け取る前の、ポートを当てた答え
    let stream = guest.host.handle.connect(PORT).unwrap();
    let unseen = Packet {
        header: Header {
            src_port: stream.host_port,
            ..request.header
        },
        payload: Vec::new(),
    };
    guest.send(&unseen, packet::RESPONSE, 0, &[]);
    assert_eq!(kind(stream.finish_connect()), ErrorKind::InvalidData);
    guest.expect(packet::RESET);

    good.finish_connect().unwrap();
    (&good).write_all(b"still open").unwrap();
    assert_eq!(guest.expect(packet::DATA).payload, b"still open");
}

#[test]
fn a_packet_must_match_the_whole_address() {
    type Change = fn(&mut Header);
    let changes: [(&str, Change); 4] = [
        ("src_cid", |header| header.src_cid += 1),
        ("dst_cid", |header| header.dst_cid += 1),
        ("src_port", |header| header.src_port += 1),
        ("kind", |header| header.kind += 1),
    ];
    let guest = Guest::new();
    let (stream, request) = guest.connect();
    for (name, change) in changes {
        // 一致とみなすと、どちらも接続に影響する
        for op in [packet::DATA, packet::RESET] {
            let mut header = Header {
                len: 1,
                ..guest.header(&request, op)
            };
            change(&mut header);
            assert_eq!(guest.send_raw(&header, b"x"), 0, "{name}");
            if op == packet::DATA {
                guest.expect(packet::RESET);
            }
            guest.expect_nothing();
            assert_eq!(kind(read(&stream, 1)), ErrorKind::WouldBlock, "{name}");
        }
    }
    guest.send(&request, packet::DATA, 0, b"ok");
    assert_eq!(read(&stream, 2).unwrap(), b"ok");
}

/// 返事を引き取らないゲストが何を送っても、ホストは溜めない。
#[test]
fn floods_are_pushed_back() {
    let guest = Guest::new();
    let (stream, request) = guest.connect();
    let stray = Header {
        dst_port: 1,
        ..guest.header(&request, packet::REQUEST)
    };
    for _ in 0..MAX_REPLIES {
        assert_eq!(guest.send_raw(&stray, &[]), 0);
    }
    for _ in 0..1000 {
        assert_eq!(guest.send_raw(&stray, &[]), EAGAIN);
        guest.send(&request, packet::CREDIT_REQUEST, 0, &[]);
        guest.send(&request, packet::DATA, 0, &[]);
    }
    assert_eq!(guest.host.handle.vsock().replies.len(), MAX_REPLIES);

    // 空きができたら、断った物を送り直させる
    guest.host.handle.take_irqs();
    guest.expect(packet::RESET);
    assert_eq!(guest.host.handle.take_irqs(), 1 << 6);
    assert_eq!(guest.send_raw(&stray, &[]), 0);
    for _ in 0..MAX_REPLIES {
        guest.expect(packet::RESET);
    }
    guest.expect(packet::CREDIT_UPDATE);
    guest.expect_nothing();
    stream.finish_connect().unwrap();
}

#[test]
fn the_number_of_connections_is_limited() {
    let guest = Guest::new();
    let handle = &guest.host.handle;
    let mut streams: Vec<_> = (0..MAX_CONNECTIONS).map(|_| guest.connect().0).collect();
    assert!(handle.connect(PORT).is_err());
    // ゲストに RESET を渡すまでは、数に入る
    streams.pop();
    assert!(handle.connect(PORT).is_err());
    guest.expect(packet::RESET);
    streams.push(handle.connect(PORT).unwrap());

    // 順番に送り、1 つの接続に偏らない
    for stream in &streams[..2] {
        (&*stream).write_all(&[0; 2 * GUEST_MAX_PAYLOAD]).unwrap();
    }
    let mut ports = Vec::new();
    while let Some(packet) = guest.receive() {
        if packet.header.op == packet::DATA {
            ports.push(packet.header.src_port);
        }
    }
    assert_eq!(ports.len(), 4);
    assert_ne!(ports[0], ports[1]);
}

#[test]
fn invalid_packets_are_errors() {
    let guest = Guest::new();
    let (stream, request) = guest.connect();
    let memory = &guest.host.memory;
    let size = memory.size();
    let header = Header {
        len: 8,
        ..guest.header(&request, packet::DATA)
    };
    memory.write(HEADER_AT, &header.encode()).unwrap();
    for bad in [size - 7, size, u64::from(u32::MAX), u64::MAX] {
        assert_eq!(guest.host.vsock_send(bad, PAYLOAD_AT, 8), EFAULT);
        assert_eq!(guest.host.vsock_send(HEADER_AT, bad, 8), EFAULT);
    }
    // 上位を捨てると、正しい位置になる
    let high = 1 << 32;
    assert_eq!(
        guest.host.vsock_send(high + HEADER_AT, PAYLOAD_AT, 8),
        EFAULT
    );
    assert_eq!(
        guest.host.vsock_send(HEADER_AT, high + PAYLOAD_AT, 8),
        EFAULT
    );
    for len in [0, 7, 9, MAX_PAYLOAD + 1, u32::MAX] {
        assert_eq!(guest.host.vsock_send(HEADER_AT, PAYLOAD_AT, len), EINVAL);
    }
    // ヘッダーの長さと合っていても、大きすぎれば、バッファを確保する前に断る
    let send = |len| {
        let header = Header {
            len,
            ..header.clone()
        };
        memory.write(HEADER_AT, &header.encode()).unwrap();
        guest.host.vsock_send(HEADER_AT, PAYLOAD_AT, len)
    };
    for len in [MAX_PAYLOAD + 1, u32::MAX] {
        assert_eq!(send(len), EINVAL);
    }
    assert_eq!(kind(read(&stream, 1)), ErrorKind::WouldBlock);
    assert_eq!(send(MAX_PAYLOAD), 0);
    let received = read(&stream, RECEIVE_BUFFER).unwrap();
    assert_eq!(received.len(), MAX_PAYLOAD as usize);
    while guest.receive().is_some() {}

    // 受け取り側。何もなければ 0、範囲外なら捨てる
    assert_eq!(guest.host.vsock_recv(PACKET_AT, 100), 0);
    for bad in [size - 7, high + PACKET_AT, u64::MAX] {
        (&stream).write_all(b"x").unwrap();
        assert_eq!(guest.host.vsock_recv(bad, 100), EFAULT);
    }
    (&stream).write_all(b"x").unwrap();
    assert_eq!(guest.host.vsock_recv(0, 0), HEADER_SIZE as i32 + 1);
    // 小さいバッファには、入る分だけを書く
    (&stream).write_all(b"x").unwrap();
    memory.write(PACKET_AT, &[0xff; 8]).unwrap();
    assert_eq!(guest.host.vsock_recv(PACKET_AT, 4), HEADER_SIZE as i32 + 1);
    assert_eq!(memory.read_u32(PACKET_AT + 4), Ok(u32::MAX));
    guest.expect_nothing();

    // ドライバーが始まる前
    let guest = Guest::without_driver();
    assert_eq!(guest.send_raw(&Header::default(), &[]), EINVAL);
}

#[test]
fn the_end_of_the_vm_wakes_every_waiter() {
    let guest = Guest::new();
    let handle = guest.host.handle.clone();
    let (open, request) = guest.connect();
    guest.send(&request, packet::DATA, 0, b"tail");
    let waiting = thread::scope(|scope| {
        let connecting = handle.connect(PORT).unwrap();
        let (blocked, is_blocked) = mpsc::channel();
        let waiter = scope.spawn(move || {
            assert_eq!(kind(connecting.finish_connect()), ErrorKind::WouldBlock);
            blocked.send(()).unwrap();
            let start = Instant::now();
            while kind(connecting.finish_connect()) == ErrorKind::WouldBlock {
                assert!(start.elapsed() < TIMEOUT);
                connecting.wait(Some(TIMEOUT));
            }
            // 期限切れではなく、停止の知らせで起きたこと
            assert!(start.elapsed() < TIMEOUT);
            kind(connecting.finish_connect())
        });
        is_blocked.recv().unwrap();
        drop(guest);
        waiter.join().unwrap()
    });
    assert_eq!(waiting, ErrorKind::ConnectionAborted);
    // 届いていたデータは読める
    assert_eq!(read(&open, 100).unwrap(), b"tail");
    assert_eq!(kind(read(&open, 1)), ErrorKind::ConnectionAborted);
    assert_eq!(kind((&open).write(b"x")), ErrorKind::ConnectionAborted);
    assert_eq!(kind(handle.connect(PORT)), ErrorKind::ConnectionAborted);
    drop(open);
    assert!(handle.vsock().connections.is_empty());
}

/// 乗っ取られたカーネルが好きな順にホスト関数を呼ぶ間に、別のスレッドが [`Handle`] と接続を触る。止まらず、panic せず、
/// VM が終われば全ての待ちが解ける。ファジング (`vsock/hostile.rs`) は 1 つのスレッドで動かすため、競合はここで見る。
#[test]
fn other_threads_race_with_a_hostile_kernel() {
    /// 開く接続の数。全てのスレッドの合計
    const CONNECTIONS: u32 = 2000;
    /// まとまった読み書きが進んだ回数
    const EXCHANGES: u32 = 200;
    const OUTSIDERS: u32 = 4;
    let next = |state: &mut u32| {
        *state ^= *state << 13;
        *state ^= *state >> 17;
        *state ^= *state << 5;
        *state >> 8
    };
    /// 失敗したときも、他のスレッドを終わらせる
    struct Stop<'a>(&'a Handle);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.vsock().close();
        }
    }
    let guest = Guest::new();
    let opened = AtomicU32::new(0);
    let exchanged = AtomicU32::new(0);
    thread::scope(|scope| {
        let outsiders: Vec<_> = (1..=OUTSIDERS)
            .map(|seed| {
                let handle = guest.host.handle.clone();
                let (opened, exchanged) = (&opened, &exchanged);
                scope.spawn(move || {
                    let mut state = seed;
                    let mut buffer = vec![0; 3000];
                    loop {
                        let stream = match handle.connect(PORT) {
                            Ok(stream) => stream,
                            Err(error) if error.kind() == ErrorKind::ConnectionAborted => {
                                return;
                            }
                            // 破棄した接続も、カーネルが RESET を引き取るまで数える
                            Err(error) => {
                                assert!(error.to_string().contains("多すぎる"), "{error}");
                                thread::yield_now();
                                continue;
                            }
                        };
                        opened.fetch_add(1, Ordering::Relaxed);
                        for _ in 0..next(&mut state) % 40 {
                            let result = match next(&mut state) % 8 {
                                0 => stream.finish_connect().map(|()| 0),
                                1..=3 => (&stream).write(&buffer),
                                4..=5 => (&stream).read(&mut buffer),
                                6 => {
                                    handle.console_input(b"x");
                                    let _ = handle.console_tail();
                                    Ok(0)
                                }
                                _ => {
                                    if next(&mut state) % 8 == 0 {
                                        stream.shutdown_write();
                                    }
                                    Ok(0)
                                }
                            };
                            match result.map_err(|error| error.kind()) {
                                Err(ErrorKind::WouldBlock) => {
                                    stream.wait(Some(Duration::from_micros(200)));
                                }
                                Err(ErrorKind::ConnectionAborted) => return,
                                Ok(3000) => {
                                    exchanged.fetch_add(1, Ordering::Relaxed);
                                }
                                _ => {}
                            }
                        }
                    }
                })
            })
            .collect();

        let stop = Stop(&guest.host.handle);
        let mut state = 99;
        let start = Instant::now();
        // 接続できた後の動きも、十分に通るまで続ける
        while opened.load(Ordering::Relaxed) < CONNECTIONS
            || exchanged.load(Ordering::Relaxed) < EXCHANGES
        {
            assert!(start.elapsed() < 6 * TIMEOUT, "進まない");
            let random = next(&mut state);
            // 送る方が多いと、返事が溜まり続けて接続が片付かない
            for _ in 0..random % 4 {
                guest.receive();
            }
            if random % 16 == 0 {
                guest.host.handle.take_input(8);
                guest.host.handle.push_output(b"y");
                guest.host.handle.take_irqs();
            }
            let ports: Vec<_> = guest
                .host
                .handle
                .vsock()
                .connections
                .keys()
                .copied()
                .collect();
            assert!(ports.len() <= MAX_CONNECTIONS);
            let Some(port) = ports.get(next(&mut state) as usize % ports.len().max(1)) else {
                continue;
            };
            // 0 と 8 は、ない種類
            let op = match next(&mut state) % 16 {
                0..=5 => packet::RESPONSE,
                6..=11 => packet::DATA,
                _ => (next(&mut state) % 9) as u16,
            };
            let payload = pattern(if op == packet::DATA { 700 } else { 0 });
            let header = Header {
                src_cid: GUEST_CID.into(),
                dst_cid: HOST_CID,
                src_port: PORT,
                dst_port: *port,
                len: payload.len() as u32,
                kind: TYPE_STREAM,
                op,
                flags: next(&mut state) % 4,
                buf_alloc: next(&mut state) % 5000,
                fwd_cnt: next(&mut state) % 5000,
            };
            let result = guest.send_raw(&header, &payload);
            assert!([0, EAGAIN].contains(&result), "{result}");
        }
        drop(stop);
        for outsider in outsiders {
            outsider.join().unwrap();
        }
    });
    assert!(guest.host.handle.vsock().connections.is_empty());
}
