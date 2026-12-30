//! 決まりを守るとは限らないゲストと、[`VsockStream`] の利用者を、入力の順番で演じる。
//!
//! 接続ごとに、[`super`] の文書の決まりから、あるべき姿 ([`Peer`]) を別に求め、返る値、渡されるパケット、届くデータを
//! 1 つずつ比べる。製品のコードから状態を読むのは、上限の確認だけ。

use std::os::fd::AsRawFd;

use super::packet::{
    CREDIT_REQUEST, CREDIT_UPDATE, DATA, REQUEST, RESET, RESPONSE, SHUTDOWN, SHUTDOWN_RECEIVE,
    SHUTDOWN_SEND,
};
use super::*;
use crate::hostile::{Digest, Guard, Input, check};
use crate::memory::WASM_PAGE_SIZE;
use crate::wasi::Wasi;

const PAGES: u64 = 2;
const SIZE: u64 = PAGES * WASM_PAGE_SIZE;
const HEADER_AT: u64 = 0;
/// 最も大きい中身が、メモリの終わりにちょうど収まる
const DATA_AT: u64 = SIZE - MAX_PAYLOAD as u64;
const PACKET_AT: u64 = 256;
/// 1 つの入力で写す量の目安
const WORK: usize = 8 << 20;

/// libFuzzer が選んだか、乱数の入力を 1 つ動かす。
pub fn run(data: &[u8]) {
    check(data, |data| {
        let mut lab = Lab::new(data);
        while !lab.input.is_empty() && lab.work < WORK {
            lab.step();
            lab.inspect();
        }
        lab.digest
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// REQUEST をまだ渡していない
    New,
    Requested,
    Open,
    Ended(ErrorKind),
}

/// 1 本の接続の、あるべき姿
struct Peer {
    /// None なら破棄された。ゲストに RESET を渡すまで残る
    stream: Option<VsockStream>,
    host_port: u32,
    guest_port: u32,
    phase: Phase,
    reset_due: bool,

    /// ゲストが送った量と、利用者が読んだ量
    arrived: usize,
    read: usize,
    guest_sent_all: bool,
    /// 利用者が書いた量と、ゲストに渡した量
    written: usize,
    delivered: usize,
    guest_is_deaf: bool,
    shutdown_wanted: bool,
    shutdown_seen: bool,

    /// 数字の始まり。桁があふれる所を試すため、0 とは限らない
    base: u32,
    buf_alloc: u32,
    guest_fwd_cnt: u32,

    /// 最後のパケットでゲストに伝えた、読んだ量
    told: usize,
    /// 読んだ量を伝える必要がある。ゲストが尋ねたか、枠の 1/4 を読んだ
    update_due: bool,
    /// 枠を使い切ったことを伝え、まだ増えていない
    credit_asked: bool,
    /// 渡す物があるのに、先に渡された接続
    overtaken_by: Vec<u32>,
    /// `WouldBlock` を返し、まだやり直していない操作
    read_blocked: bool,
    write_blocked: bool,
}

struct Lab<'a> {
    host: Host,
    _guard: Guard,
    input: Input<'a>,
    guest: Option<(u32, usize)>,
    closed: bool,
    peers: Vec<Peer>,
    replies: VecDeque<Header>,
    /// 長さを知らせたパケット。中身は、その時点で決まる
    staged: Option<Vec<u8>>,
    refused: bool,
    /// ゲストが取り終えて、次の割り込みを待っている
    idle: bool,
    work: usize,
    digest: Digest,
}

/// 流れの `at` 番目のバイト。向きと接続で変える
fn pattern(port: u32, to_guest: bool, at: usize) -> u8 {
    (at as u32)
        .wrapping_mul(0x9e37_79b1)
        .wrapping_add(port.wrapping_mul(31))
        .wrapping_add(to_guest.into())
        .to_be_bytes()[0]
}

fn matches(port: u32, to_guest: bool, start: usize, bytes: &[u8]) -> bool {
    (start..)
        .zip(bytes)
        .all(|(at, byte)| *byte == pattern(port, to_guest, at))
}

impl Peer {
    fn is_live(&self) -> bool {
        !matches!(self.phase, Phase::Ended(_))
    }

    /// 最初の理由だけが残り、送っていないデータは捨てられる
    fn end(&mut self, kind: ErrorKind) {
        if self.is_live() {
            self.phase = Phase::Ended(kind);
        }
    }

    fn credit(&self) -> usize {
        let sent = self.base.wrapping_add(self.delivered as u32);
        let in_flight = sent.wrapping_sub(self.guest_fwd_cnt);
        self.buf_alloc.saturating_sub(in_flight) as usize
    }

    /// ゲストからのパケットを受けた後の姿
    fn hear(&mut self, header: &Header) {
        self.buf_alloc = header.buf_alloc;
        self.guest_fwd_cnt = header.fwd_cnt;
        self.credit_asked &= self.credit() == 0;
        let len = header.len as usize;
        let is_open = self.phase == Phase::Open;
        match header.op {
            RESET if is_open => self.end(ErrorKind::ConnectionReset),
            RESET => self.end(ErrorKind::ConnectionRefused),
            RESPONSE if self.phase == Phase::Requested => self.phase = Phase::Open,
            DATA if is_open
                && !self.guest_sent_all
                && self.arrived - self.read + len <= RECEIVE_BUFFER =>
            {
                self.arrived += len;
            }
            SHUTDOWN if is_open => {
                self.guest_sent_all |= header.flags & SHUTDOWN_SEND != 0;
                self.guest_is_deaf |= header.flags & SHUTDOWN_RECEIVE != 0;
                if self.guest_sent_all && self.guest_is_deaf {
                    self.reset_due = true;
                    self.end(ErrorKind::BrokenPipe);
                }
            }
            CREDIT_UPDATE if is_open => {}
            CREDIT_REQUEST if is_open => self.update_due = true,
            _ => {
                self.reset_due = true;
                self.end(ErrorKind::InvalidData);
            }
        }
    }

    fn unsent(&self) -> usize {
        match self.phase {
            Phase::Open if !self.guest_is_deaf => self.written - self.delivered,
            _ => 0,
        }
    }

    /// ゲストに渡す物が残っているか
    fn owes(&self) -> bool {
        let has_data = self.unsent() > 0;
        match self.phase {
            _ if self.reset_due => true,
            Phase::New => true,
            Phase::Requested | Phase::Ended(_) => false,
            Phase::Open => {
                self.update_due
                    || has_data && (self.credit() > 0 || !self.credit_asked)
                    || !has_data && self.shutdown_wanted && !self.shutdown_seen
            }
        }
    }

    /// 利用者が `count` バイトを読んだ。
    fn note_read(&mut self, count: usize) {
        self.read += count;
        // Linux は、自分と相手の受信バッファの小さい方までしか、続けて送らない
        let window = RECEIVE_BUFFER.min(self.buf_alloc as usize);
        self.update_due |= count > 0 && self.read - self.told >= window / 4;
    }

    /// `WouldBlock` を返した操作を、やり直せる
    fn is_ready(&self) -> bool {
        let can_read = self.arrived > self.read || self.guest_sent_all || !self.is_live();
        let can_write = match self.phase {
            Phase::New | Phase::Requested => false,
            Phase::Open => {
                self.shutdown_wanted
                    || self.guest_is_deaf
                    || self.written - self.delivered < SEND_BUFFER
            }
            Phase::Ended(_) => true,
        };
        self.read_blocked && can_read || self.write_blocked && can_write
    }

    /// ゲストに渡されたパケットが、今の姿に合うか
    fn check_packet(&mut self, header: &Header, payload: &[u8], max_payload: usize) {
        assert_eq!(header.buf_alloc, RECEIVE_BUFFER as u32);
        assert_eq!(header.fwd_cnt, self.base.wrapping_add(self.read as u32));
        assert_eq!(
            header.flags,
            if header.op == SHUTDOWN {
                SHUTDOWN_SEND
            } else {
                0
            }
        );
        assert!(header.op == DATA || payload.is_empty());
        // どのパケットも、読んだ量を伝える
        self.told = self.read;
        let update_due = mem::take(&mut self.update_due);
        if self.reset_due {
            assert_eq!(header.op, RESET, "終わった接続のパケット");
            self.reset_due = false;
            return;
        }
        let unsent = self.unsent();
        match (header.op, self.phase) {
            (REQUEST, Phase::New) => self.phase = Phase::Requested,
            (DATA, Phase::Open) => {
                assert!(!payload.is_empty() && payload.len() <= max_payload);
                assert!(payload.len() <= unsent && payload.len() <= self.credit());
                assert!(matches(self.host_port, true, self.delivered, payload));
                self.delivered += payload.len();
            }
            (SHUTDOWN, Phase::Open) => {
                assert!(self.shutdown_wanted && !self.shutdown_seen && unsent == 0);
                self.shutdown_seen = true;
            }
            (CREDIT_REQUEST, Phase::Open) => {
                assert!(unsent > 0 && self.credit() == 0 && !self.credit_asked);
                self.credit_asked = true;
            }
            (CREDIT_UPDATE, Phase::Open) => assert!(update_due, "用のない CREDIT_UPDATE"),
            (op, _) => panic!("今の状態では送らないはずのパケット: {op}"),
        }
    }
}

impl<'a> Lab<'a> {
    fn new(data: &'a [u8]) -> Self {
        let (memory, guard) = Guard::memory(PAGES, PAGES);
        let host = Host::new(
            memory,
            Handle::new().unwrap(),
            Wasi::new(Vec::new(), Vec::new()),
        );
        let mut lab = Self {
            _guard: guard,
            host,
            input: Input::new(data),
            guest: None,
            closed: false,
            peers: Vec::new(),
            replies: VecDeque::new(),
            staged: None,
            refused: false,
            idle: false,
            work: 0,
            digest: Digest::new(),
        };
        // 多くの入力では、始めからドライバーが動いている
        if !lab.input.one_in(16) {
            lab.start(3, 44 + 4096);
        }
        lab
    }

    fn step(&mut self) {
        match self.input.byte() % 16 {
            0 => {
                let input = &self.input;
                let cid = input.pick(&[3, 2, 0, u32::MAX]);
                let max = input.pick(&[44 + 4096, 0, 44, 45, 44 + 65536, 44 + 65537, u32::MAX]);
                self.start(cid, max);
            }
            1 => self.connect(),
            2 | 3 => self.read(),
            4 | 5 => self.write(),
            6 => self.finish_or_shut(),
            7 => self.release(),
            8..=11 => self.send(),
            12..=14 => {
                for _ in 0..=self.input.byte() % 32 {
                    if !self.receive() {
                        break;
                    }
                }
            }
            _ if self.input.one_in(32) => {
                self.host.handle.vsock().close();
                self.closed = true;
                self.guest = None;
                self.replies.clear();
                self.staged = None;
                self.peers.retain_mut(|peer| {
                    peer.end(ErrorKind::ConnectionAborted);
                    peer.reset_due = false;
                    peer.stream.is_some()
                });
            }
            _ => self.noise(),
        }
    }

    fn start(&mut self, cid: u32, max_packet: u32) {
        // SAFETY: host は生きている
        let result =
            unsafe { w2c_unkernel_wasm_driver_vsock_init(&self.host, cid, max_packet) as i32 };
        let ok = !self.closed && self.guest.is_none() && max_packet > HEADER_SIZE as u32;
        assert_eq!(result, if ok { 0 } else { EINVAL });
        if ok {
            let max = (max_packet as usize - HEADER_SIZE).min(MAX_PAYLOAD as usize);
            self.guest = Some((cid, max));
            // カーネルは、始めた後に 1 度は取りに来る
            self.idle = false;
        }
    }

    /// 生きているかを問わず、接続を 1 つ選ぶ。
    fn choose(&self) -> Option<usize> {
        let choice = self.input.byte();
        (!self.peers.is_empty()).then(|| usize::from(choice) % self.peers.len())
    }

    /// 利用者がまだ持っている接続を 1 つ選ぶ。
    fn held(&self) -> Option<usize> {
        self.choose().filter(|i| self.peers[*i].stream.is_some())
    }

    fn connect(&mut self) {
        let guest_port = self.input.pick(&[1022, 1023, 0, u32::MAX]);
        let base = self
            .input
            .pick(&[0, u32::MAX - 100, u32::MAX - 70000, 1 << 31]);
        if base == 1 << 31 {
            // 番号が一周し、使っている物を避ける所も通す
            self.host.handle.vsock().next_port = u32::MAX - 1;
        }
        let result = self.host.handle.connect(guest_port);
        if self.closed {
            assert_eq!(result.err().unwrap().kind(), ErrorKind::ConnectionAborted);
            return;
        }
        if self.peers.len() >= MAX_CONNECTIONS {
            assert!(result.is_err(), "接続が上限を超えた");
            return;
        }
        let stream = result.unwrap();
        let host_port = stream.host_port;
        assert!(self.peers.iter().all(|peer| peer.host_port != host_port));
        // 4 GiB を送らずに、桁があふれる所を試す
        stream.update(|connection| {
            connection.fwd_cnt = base;
            connection.fwd_cnt_sent = base;
            connection.sent_cnt = base;
            connection.peer_fwd_cnt = base;
        });
        self.peers.push(Peer {
            stream: Some(stream),
            host_port,
            guest_port,
            phase: Phase::New,
            reset_due: false,
            arrived: 0,
            read: 0,
            guest_sent_all: false,
            written: 0,
            delivered: 0,
            guest_is_deaf: false,
            shutdown_wanted: false,
            shutdown_seen: false,
            base,
            buf_alloc: 0,
            guest_fwd_cnt: base,
            told: 0,
            update_due: false,
            credit_asked: false,
            overtaken_by: Vec::new(),
            read_blocked: false,
            write_blocked: false,
        });
    }

    /// 読み書きの結果を、あるべき値と比べて記録する。
    fn compare(&mut self, actual: io::Result<usize>, expected: Result<usize, ErrorKind>) {
        let actual = actual.map_err(|error| error.kind());
        assert_eq!(actual, expected);
        self.digest.add(format!("{actual:?}").as_bytes());
    }

    fn read(&mut self) {
        let Some(index) = self.held() else { return };
        let len = self.input.pick(&[1, 0, 100, 4096, 65536, 300_000]);
        let mut buffer = vec![0; len];
        let peer = &mut self.peers[index];
        let result = peer.stream.as_ref().unwrap().read(&mut buffer);
        let mut ready = (peer.arrived - peer.read).min(len);
        // 輪の継ぎ目で、途中までになることがある
        if let Ok(count @ 1..) = result {
            assert!(count <= ready);
            ready = count;
        }
        let expected = match peer.phase {
            _ if len == 0 || ready > 0 || peer.guest_sent_all => Ok(ready),
            Phase::Ended(kind) => Err(kind),
            _ => Err(ErrorKind::WouldBlock),
        };
        assert!(matches(peer.host_port, false, peer.read, &buffer[..ready]));
        peer.note_read(ready);
        if len > 0 {
            peer.read_blocked = expected == Err(ErrorKind::WouldBlock);
        }
        self.work += ready;
        self.compare(result, expected);
    }

    fn write(&mut self) {
        let Some(index) = self.held() else { return };
        let len = self.input.pick(&[1, 0, 100, 5000, 65536, 300_000]);
        let peer = &mut self.peers[index];
        let start = peer.written;
        let bytes: Vec<u8> = (start..start + len)
            .map(|at| pattern(peer.host_port, true, at))
            .collect();
        let result = peer.stream.as_ref().unwrap().write(&bytes);
        let room = SEND_BUFFER - (peer.written - peer.delivered);
        let expected = match peer.phase {
            _ if len == 0 => Ok(0),
            Phase::New | Phase::Requested => Err(ErrorKind::WouldBlock),
            Phase::Ended(kind) => Err(kind),
            Phase::Open if peer.shutdown_wanted || peer.guest_is_deaf => Err(ErrorKind::BrokenPipe),
            Phase::Open if room == 0 => Err(ErrorKind::WouldBlock),
            Phase::Open => Ok(len.min(room)),
        };
        peer.written += expected.unwrap_or(0);
        if len > 0 {
            peer.write_blocked = expected == Err(ErrorKind::WouldBlock);
        }
        self.work += len;
        self.compare(result, expected);
    }

    fn finish_or_shut(&mut self) {
        let Some(index) = self.held() else { return };
        let shut = self.input.byte() % 2 == 1;
        let peer = &mut self.peers[index];
        let stream = peer.stream.as_ref().unwrap();
        if shut {
            stream.shutdown_write();
            peer.shutdown_wanted = true;
            return;
        }
        let result = stream.finish_connect().map(|()| 0);
        let expected = match peer.phase {
            Phase::New | Phase::Requested => Err(ErrorKind::WouldBlock),
            // ゲストが閉じただけなら、接続はできていた
            Phase::Open | Phase::Ended(ErrorKind::BrokenPipe) => Ok(0),
            Phase::Ended(kind) => Err(kind),
        };
        // 接続の完了は、書き込みと同じ待ち方をする
        peer.write_blocked = expected == Err(ErrorKind::WouldBlock);
        self.compare(result, expected);
    }

    fn release(&mut self) {
        let Some(index) = self.held() else { return };
        let peer = &mut self.peers[index];
        peer.stream = None;
        if peer.is_live() {
            peer.reset_due = peer.phase != Phase::New;
            peer.end(ErrorKind::ConnectionReset);
        }
        if !peer.reset_due {
            self.peers.remove(index);
        }
    }

    fn send(&mut self) {
        let input = &self.input;
        let peer = self.choose().map(|index| &self.peers[index]);
        let (kind, odd) = (input.byte(), input.byte());
        let op = [
            RESPONSE,
            DATA,
            DATA,
            DATA,
            SHUTDOWN,
            CREDIT_UPDATE,
            CREDIT_REQUEST,
            RESET,
            REQUEST,
            0,
            8,
            u16::MAX,
        ][usize::from(kind % 12)];
        let len = match op {
            DATA => input.pick(&[1, 0, 1000, 4096, 65535, 65536, 65537]),
            _ => input.pick(&[0, 0, 0, 5]),
        };
        let delivered = peer.map_or(0, |peer| peer.base.wrapping_add(peer.delivered as u32));
        let mut header = Header {
            src_cid: self.guest.map_or(3, |(cid, _)| cid).into(),
            dst_cid: HOST_CID,
            src_port: peer.map_or(1022, |peer| peer.guest_port),
            dst_port: peer.map_or(FIRST_HOST_PORT, |peer| peer.host_port),
            len,
            kind: TYPE_STREAM,
            op,
            flags: if op == SHUTDOWN {
                input.pick(&[1, 2, 2, 3, 0, u32::MAX])
            } else {
                0
            },
            buf_alloc: input.pick(&[1 << 20, 0, 1, 5000, 1 << 18, u32::MAX]),
            fwd_cnt: match input.byte() % 8 {
                6 => delivered.wrapping_add(input.u32()),
                7 => delivered.wrapping_sub(input.byte().into()),
                // 全て取り出した
                _ => delivered,
            },
        };
        let (mut at, mut data, mut sent) = (HEADER_AT, DATA_AT, len);
        let mut times = 1;
        match odd {
            200 => header.src_cid = input.u64(),
            201 => header.dst_cid = input.u64(),
            202 => header.src_port = input.u32(),
            203 => header.dst_port = FIRST_HOST_PORT + u32::from(input.byte()),
            204 => header.kind = input.u16(),
            205 => header.len = input.u32(),
            206 => sent = input.u32(),
            207 => header.src_cid |= 1 << 32,
            208 => at = SIZE - HEADER_SIZE as u64 + u64::from(input.byte() % 2),
            209 => data = SIZE - u64::from(len) + u64::from(input.byte() % 2),
            210 => at = input.address(),
            211 => data = input.address(),
            // 返事の置き場か、受信バッファを一杯にする
            212..=219 => times = if len == 0 { MAX_REPLIES + 1 } else { 6 },
            _ => {}
        }
        // 重なると、中身かヘッダーが変わる
        if at < data.saturating_add(sent.max(len).into())
            && data < at.saturating_add(HEADER_SIZE as u64)
        {
            (at, data) = (HEADER_AT, DATA_AT);
        }
        for _ in 0..times {
            self.deliver(&header, len, at, data, sent);
        }
    }

    /// `header` を `at` に、`len` バイトの中身を `data` に置き、中身は `sent` バイトだと知らせる。
    fn deliver(&mut self, header: &Header, len: u32, at: u64, data: u64, sent: u32) {
        let target = self.peers.iter().position(|peer| {
            peer.is_live()
                && peer.host_port == header.dst_port
                && peer.guest_port == header.src_port
                && Some(header.src_cid) == self.guest.map(|(cid, _)| cid.into())
                && header.dst_cid == HOST_CID
                && header.kind == TYPE_STREAM
        });
        if let Some(index) = target {
            let peer = &self.peers[index];
            let bytes: Vec<u8> = (peer.arrived..peer.arrived + len as usize)
                .map(|at| pattern(peer.host_port, false, at))
                .collect();
            let _ = self.host.memory.write(data, &bytes);
        }
        let _ = self.host.memory.write(at, &header.encode());
        let fits = |start: u64, len: u64| start.checked_add(len).is_some_and(|end| end <= SIZE);
        // SAFETY: host は生きている
        let result =
            unsafe { w2c_unkernel_wasm_driver_vsock_send(&self.host, at, data, sent) as i32 };
        let expected = if sent > MAX_PAYLOAD {
            EINVAL
        } else if !fits(at, HEADER_SIZE as u64) {
            EFAULT
        } else if header.len != sent {
            EINVAL
        } else if !fits(data, sent.into()) {
            EFAULT
        } else if self.guest.is_none() {
            EINVAL
        } else if let Some(index) = target {
            self.peers[index].hear(header);
            0
        } else if header.op == RESET {
            0
        } else if self.replies.len() == MAX_REPLIES {
            self.refused = true;
            EAGAIN
        } else {
            self.replies.push_back(Header {
                src_cid: header.dst_cid,
                dst_cid: header.src_cid,
                src_port: header.dst_port,
                dst_port: header.src_port,
                kind: header.kind,
                op: RESET,
                ..Header::default()
            });
            0
        };
        assert_eq!(result, expected);
        self.work += len as usize;
        self.digest.add(&result.to_le_bytes());
    }

    /// 次のパケットの長さを聞き、初めて見る物なら、中身を確かめる。
    fn stage(&mut self) -> usize {
        // SAFETY: host は生きている
        let len = unsafe { w2c_unkernel_wasm_driver_vsock_rx_len(&self.host) } as usize;
        let staged = self.host.handle.vsock().staged.clone();
        assert_eq!(staged.as_ref().map_or(0, Vec::len), len);
        if self.staged.is_some() {
            assert!(staged == self.staged, "長さを知らせた後に変わった");
            return len;
        }
        if let Some(packet) = &staged {
            self.check_packet(packet);
        } else if self.guest.is_some() {
            assert!(self.replies.is_empty() && !self.peers.iter().any(Peer::owes));
        }
        self.staged = staged;
        len
    }

    fn check_packet(&mut self, packet: &[u8]) {
        let (cid, max_payload) = self.guest.expect("ドライバーが動いている");
        let header = Header::decode(packet[..HEADER_SIZE].try_into().unwrap());
        let payload = &packet[HEADER_SIZE..];
        assert_eq!(header.len as usize, payload.len());
        if let Some(reply) = self.replies.pop_front() {
            assert_eq!(header, reply);
            return;
        }
        assert_eq!(
            (header.src_cid, header.dst_cid, header.kind),
            (HOST_CID, cid.into(), TYPE_STREAM)
        );
        let port = |peer: &Peer| peer.host_port == header.src_port;
        let index = self.peers.iter().position(port).expect("ない接続");
        // 順に回れば、待っている間に、同じ接続が 2 度先に進むことはない
        for (other, peer) in self.peers.iter_mut().enumerate() {
            if other == index || !peer.owes() {
                peer.overtaken_by.clear();
                continue;
            }
            let again = peer.overtaken_by.contains(&header.src_port);
            assert!(!again, "順番が回ってこない");
            peer.overtaken_by.push(header.src_port);
        }
        let peer = &mut self.peers[index];
        assert_eq!(header.dst_port, peer.guest_port);
        peer.check_packet(&header, payload, max_payload);
        if peer.stream.is_none() && !peer.reset_due {
            self.peers.remove(index);
        }
    }

    /// パケットを 1 つ取り出す。なければ false を返す。
    fn receive(&mut self) -> bool {
        let len = self.stage();
        let (buffer, max) = match self.input.byte() {
            250 => (0, len),
            251 => (PACKET_AT, len / 2),
            252 => (SIZE - len as u64, len),
            253 => (SIZE - len as u64 + 1, len),
            254 => (self.input.address(), len),
            255 => (PACKET_AT, u32::MAX as usize),
            _ => (PACKET_AT, len),
        };
        let count = len.min(max);
        // 頼まれた長さの、すぐ後ろ
        let after = PACKET_AT + count as u64;
        self.host.memory.write(after, &[0xa5]).unwrap();
        // SAFETY: host は生きている
        let result =
            unsafe { w2c_unkernel_wasm_driver_vsock_recv(&self.host, buffer, max as u32) as i32 };
        if buffer == PACKET_AT {
            assert_eq!(self.host.memory.read_array(after, 0), Ok([0xa5]));
        }
        self.digest.add(&result.to_le_bytes());
        self.work += len;
        if self.refused && self.replies.len() < MAX_REPLIES {
            self.refused = false;
            let irqs = self.host.handle.take_irqs();
            assert!(irqs & 1 << Irq::Vsock as u32 != 0, "送り直させていない");
            self.host.handle.raise_irq(Irq::Vsock);
        }
        let Some(packet) = self.staged.take() else {
            assert_eq!(result, 0);
            self.idle = self.guest.is_some();
            return false;
        };
        let fits = buffer
            .checked_add(count as u64)
            .is_some_and(|end| end <= SIZE);
        let expected = if buffer == 0 || fits {
            len as i32
        } else {
            EFAULT
        };
        assert_eq!(result, expected);
        if buffer != 0 && fits {
            let mut copy = vec![0; count];
            self.host.memory.read(buffer, &mut copy).unwrap();
            assert!(copy == packet[..count], "渡したパケットの内容が違う");
        }
        true
    }

    /// 長さだけを聞き、取り出さない。次に取り出すまでに、接続の状態が変わりうる
    fn noise(&mut self) {
        let len = self.stage();
        assert_eq!(self.stage(), len);
        let (guest, host) = (self.input.u32(), self.input.u32());
        // SAFETY: host は生きている
        let kept = unsafe { w2c_unkernel_wasm_driver_vsock_keep(&self.host, guest, host) };
        assert_eq!(kept, 0);
    }

    /// 上限と、両側への知らせを確かめる。
    fn inspect(&mut self) {
        let irqs = self.host.handle.take_irqs();
        let vsock = self.host.handle.vsock();
        assert_eq!(vsock.connections.len(), self.peers.len());
        assert!(vsock.connections.len() <= MAX_CONNECTIONS);
        assert!(vsock.replies.len() <= MAX_REPLIES);
        let staged = vsock.staged.as_ref().map_or(0, Vec::len);
        assert!(staged <= HEADER_SIZE + MAX_PAYLOAD as usize);
        for connection in vsock.connections.values() {
            assert!(connection.received.len() <= RECEIVE_BUFFER);
            assert!(connection.unsent.len() <= SEND_BUFFER);
            // 倍々に増やすため、確保した量は上限の 2 倍までになる
            assert!(connection.received.capacity() <= 2 * RECEIVE_BUFFER);
            assert!(connection.unsent.capacity() <= 2 * SEND_BUFFER);
        }
        // 取り終えたゲストには、次の物を割り込みで知らせる
        if self.idle && (!self.replies.is_empty() || self.peers.iter().any(Peer::owes)) {
            assert!(irqs & 1 << Irq::Vsock as u32 != 0, "知らせずに待たせている");
            self.idle = false;
        }
        drop(vsock);
        // 破棄した接続の fd を待つ者はいない
        let held = || {
            self.peers
                .iter()
                .filter_map(|p| Some((p, p.stream.as_ref()?)))
        };
        let mut fds: Vec<_> = held()
            .map(|(_, stream)| libc::pollfd {
                fd: stream.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        // SAFETY: fds は、呼び出しの間は有効
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 0) };
        for ((peer, _), fd) in held().zip(fds) {
            assert_eq!(
                fd.revents != 0,
                peer.is_ready(),
                "fd の知らせが、状態と違う"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hostile::tests::smoke;

    #[test]
    fn no_sequence_of_packets_breaks_the_rules() {
        smoke("vsock", 1000, run);
    }
}
