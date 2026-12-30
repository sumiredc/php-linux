//! ホストからゲストのプログラムへの接続 (`AF_VSOCK`)。
//!
//! go-linux の `internal/vsock` を手本にした (`LICENSE-go-linux`)。カーネル側は unkernel の
//! `net/vmw_vsock/kwvsock.c` で、パケットの中身は virtio-vsock と同じ。
//!
//! # ホストのメモリの上限
//!
//! ゲスト宛てのパケットは溜めず、カーネルが取りに来たときに、接続の状態から 1 つだけ作る。
//! ホストが持つのは次の物だけで、どれにも上限がある。
//!
//! - 接続 [`MAX_CONNECTIONS`] 本と、それぞれの受信 [`RECEIVE_BUFFER`]、送信 [`SEND_BUFFER`]
//! - 接続のないパケットへの返事 (RESET) [`MAX_REPLIES`] 個
//! - 作りかけのパケット 1 つ
//!
//! # 決まりを破るゲスト
//!
//! - 渡した受信枠を超えるデータや、状態に合わない種類のパケット: その接続だけをリセットする。
//!   ホスト側の読み書きは `InvalidData` になる
//! - 接続のないパケット。ゲストから始まる接続を含む: RESET を返す。返事を引き取らずに
//!   送り続けると、返事が上限に達した所で、パケットを受け取らず `EAGAIN` を返す
//! - 長さやアドレスが不正なパケット: 捨てて、エラー番号を返す
//! - 接続に答えない、受信枠を返さない: 接続が進まないだけ。期限は呼ぶ側が決める

#[cfg(any(all(test, kernel_linked), feature = "fuzzing"))]
pub(crate) mod hostile;
mod packet;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, ErrorKind, Read, Write};
use std::mem;
use std::ops::Bound;
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::Arc;
use std::time::Duration;

use crate::event::Event;
use crate::handle::{Handle, Irq};
use crate::host_functions;
use crate::vm::Host;
use packet::{HEADER_SIZE, HOST_CID, Header, TYPE_STREAM};

const MAX_CONNECTIONS: usize = 16;
/// ゲストに渡す受信枠。Linux の既定値と同じ
const RECEIVE_BUFFER: usize = 256 * 1024;
const SEND_BUFFER: usize = 256 * 1024;
const MAX_REPLIES: usize = 64;
/// Linux の `VIRTIO_VSOCK_MAX_PKT_BUF_SIZE`
const MAX_PAYLOAD: u32 = 64 * 1024;
const FIRST_HOST_PORT: u32 = 49152;

const EAGAIN: i32 = -11;
const EFAULT: i32 = -14;
const EINVAL: i32 = -22;

/// ゲストのプログラムへの接続。ブロックしない。
///
/// すぐに進められない操作は [`ErrorKind::WouldBlock`] を返す。その後、同じ操作をやり直せる
/// ようになると、fd ([`AsFd`]) が読み取り可能になる。書き込みを待つときも、`poll` には
/// `POLLIN` を渡す。fd を直接読んではならない。`WouldBlock` を返していない操作は、できるように
/// なっても知らせない。そのため、待つ前に必ず `WouldBlock` まで進める。逆に、`WouldBlock` を返した
/// 操作ができるようになると、やり直すまで fd は読み取り可能なままになる。途中でやめる操作も、
/// 一度はやり直す ([`shutdown_write`](Self::shutdown_write) の後の書き込みは `BrokenPipe` で済む)。
///
/// 破棄すると接続をリセットする。まだ送っていないデータは捨てる。
///
/// 読み書きのエラー:
/// - `ConnectionRefused`: そのポートで待つプログラムがない。起動の途中なら、少し待って繋ぎ直す
/// - `ConnectionReset`: ゲストが接続をリセットした
/// - `ConnectionAborted`: VM が止まった
/// - `InvalidData`: ゲストのカーネルが vsock の決まりを破った
/// - `BrokenPipe` (書き込みだけ): ゲストがもう受信しないか、[`shutdown_write`](Self::shutdown_write)
///   の後
///
/// 読み取りでは、届いていたデータを全て返した後にエラーになる。
pub struct VsockStream {
    handle: Handle,
    host_port: u32,
    event: Arc<Event>,
}

impl Handle {
    /// ゲストの `port` への接続を始める。答えは待たない。起動の前に呼んでもよい。
    ///
    /// エラーになるのは、VM が止まった後 (`ConnectionAborted`)、接続が多すぎるとき、fd を
    /// 作れないとき。
    pub fn connect(&self, port: u32) -> io::Result<VsockStream> {
        let event = Arc::new(Event::new()?);
        let host_port = self.update_vsock(|vsock| vsock.connect(port, event.clone()))?;
        Ok(VsockStream {
            handle: self.clone(),
            host_port,
            event,
        })
    }

    /// 状態を変え、カーネルに取らせる物ができたら割り込みで知らせる。
    fn update_vsock<R>(&self, update: impl FnOnce(&mut Vsock) -> R) -> R {
        let (result, notify) = {
            let mut vsock = self.vsock();
            (update(&mut vsock), vsock.has_packet())
        };
        if notify {
            self.raise_irq(Irq::Vsock);
        }
        result
    }
}

impl VsockStream {
    /// 接続できたかを調べる。まだなら `WouldBlock` を返す。
    ///
    /// 呼ばなくてもよい。接続できるまで、読み書きも `WouldBlock` を返す。
    ///
    /// 接続の完了を待つ間だけ使う。書き込みと同じ待ちの印を使うため、書き込みが `WouldBlock` を返した後に呼ぶと、
    /// その書き込みを待つ印も消える。
    pub fn finish_connect(&self) -> io::Result<()> {
        self.update(Connection::finish_connect)
    }

    /// これ以上送らないことを、書いた物を全て送った後でゲストに伝える。読み取りは続けられる。
    pub fn shutdown_write(&self) {
        self.update(|connection| connection.shutdown_wanted = true);
    }

    /// fd が読み取り可能になるか、`timeout` が経つまで待つ。`None` なら期限はない。
    /// 何もなくても戻ることがあるため、戻ったら操作をやり直す。
    pub fn wait(&self, timeout: Option<Duration>) {
        self.event.wait(timeout);
    }

    fn update<R>(&self, update: impl FnOnce(&mut Connection) -> R) -> R {
        self.handle.update_vsock(|vsock| {
            let connection = vsock.connections.get_mut(&self.host_port);
            let connection = connection.expect("VsockStream が破棄されるまで残る");
            let result = update(connection);
            connection.update_event();
            result
        })
    }
}

impl Read for &VsockStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.update(|connection| connection.read(buffer))
    }
}

impl Write for &VsockStream {
    /// 送信バッファに入れた量を返す。ゲストが受け取ったとは限らない。
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.update(|connection| connection.write(bytes))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl AsFd for VsockStream {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.event.as_fd()
    }
}

impl Drop for VsockStream {
    fn drop(&mut self) {
        self.handle
            .update_vsock(|vsock| vsock.release(self.host_port));
    }
}

/// VM 1 つの vsock。[`Handle`] を通して、VM のスレッドと他のスレッドが触る。
pub(crate) struct Vsock {
    /// カーネルのドライバーが動き始めるまでは None
    guest: Option<Guest>,
    /// VM が止まった
    closed: bool,
    /// キーはホスト側のポート
    connections: BTreeMap<u32, Connection>,
    next_port: u32,
    /// 最後にパケットを作った接続。次はその後ろから順に選ぶ
    last_served: u32,
    replies: VecDeque<Header>,
    /// `replies` に空きがなく、ゲストのパケットを断った
    refused: bool,
    /// カーネルに長さを知らせた後は、中身を変えられない
    staged: Option<Vec<u8>>,
}

struct Guest {
    cid: u64,
    max_payload: usize,
}

struct Connection {
    guest_port: u32,
    state: State,
    /// REQUEST をカーネルに渡した
    requested: bool,
    /// RESET をカーネルに渡す必要がある
    reset_wanted: bool,
    /// `VsockStream` が破棄された
    released: bool,

    received: VecDeque<u8>,
    /// 読み手が `received` から取り出した量
    fwd_cnt: u32,
    /// ゲストに最後に知らせた `fwd_cnt`
    fwd_cnt_sent: u32,
    credit_update_wanted: bool,
    /// ゲストはもう送らない
    peer_sent_all: bool,

    unsent: VecDeque<u8>,
    sent_cnt: u32,
    peer_buf_alloc: u32,
    peer_fwd_cnt: u32,
    /// 受信枠を使い切ったことを伝えた。枠が増えるまで繰り返さない
    credit_requested: bool,
    /// ゲストはもう受信しない
    peer_receives_no_more: bool,
    shutdown_wanted: bool,
    shutdown_sent: bool,

    /// `WouldBlock` を返し、まだやり直されていない操作
    read_blocked: bool,
    write_blocked: bool,
    event: Arc<Event>,
    event_is_set: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Connecting,
    Open,
    Ended(End),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    /// ゲストが両方向を閉じた
    Closed,
    Refused,
    Reset,
    Violation,
    VmStopped,
}

impl From<End> for io::Error {
    fn from(end: End) -> Self {
        let (kind, text) = match end {
            End::Closed => (ErrorKind::BrokenPipe, "ゲストが接続を閉じた"),
            End::Refused => (ErrorKind::ConnectionRefused, "ゲストが接続を拒否した"),
            End::Reset => (ErrorKind::ConnectionReset, "ゲストが接続をリセットした"),
            End::Violation => (ErrorKind::InvalidData, "ゲストが vsock の決まりを破った"),
            End::VmStopped => (ErrorKind::ConnectionAborted, "VM が止まった"),
        };
        Self::new(kind, text)
    }
}

impl Vsock {
    pub(crate) fn new() -> Self {
        Self {
            guest: None,
            closed: false,
            connections: BTreeMap::new(),
            next_port: FIRST_HOST_PORT,
            last_served: 0,
            replies: VecDeque::new(),
            refused: false,
            staged: None,
        }
    }

    /// VM が止まった。全ての接続を終わらせ、待っているスレッドを起こす。
    pub(crate) fn close(&mut self) {
        self.closed = true;
        self.guest = None;
        self.staged = None;
        self.replies.clear();
        self.connections.retain(|_, connection| {
            connection.end(End::VmStopped);
            connection.reset_wanted = false;
            connection.update_event();
            !connection.released
        });
    }

    fn connect(&mut self, guest_port: u32, event: Arc<Event>) -> io::Result<u32> {
        if self.closed {
            return Err(End::VmStopped.into());
        }
        if self.connections.len() >= MAX_CONNECTIONS {
            return Err(io::Error::other("vsock の接続が多すぎる"));
        }
        // 前の接続のパケットが遅れて届いても混ざらないよう、番号はなるべく使い回さない
        let host_port = loop {
            let port = self.next_port;
            self.next_port = match port + 1 {
                // どのポートでもよいことを表す値で、使えない
                u32::MAX => FIRST_HOST_PORT,
                next => next,
            };
            if !self.connections.contains_key(&port) {
                break port;
            }
        };
        self.connections
            .insert(host_port, Connection::new(guest_port, event));
        Ok(host_port)
    }

    fn release(&mut self, host_port: u32) {
        let Some(connection) = self.connections.get_mut(&host_port) else {
            return;
        };
        if !matches!(connection.state, State::Ended(_)) {
            connection.reset_wanted = connection.requested;
            connection.end(End::Reset);
        }
        connection.received = VecDeque::new();
        connection.released = true;
        if !connection.reset_wanted {
            self.connections.remove(&host_port);
        }
    }

    /// カーネルのドライバーが動き始めた。
    fn start(&mut self, cid: u32, max_packet: u32) -> i32 {
        let max_payload = max_packet.saturating_sub(HEADER_SIZE as u32);
        if self.closed || self.guest.is_some() || max_payload == 0 {
            return EINVAL;
        }
        self.guest = Some(Guest {
            cid: cid.into(),
            max_payload: max_payload.min(MAX_PAYLOAD) as usize,
        });
        0
    }

    /// ゲストからのパケットを処理する。`EAGAIN` を返すときは、何も変えない。
    fn receive(&mut self, header: &Header, payload: &[u8]) -> i32 {
        let Some(guest) = &self.guest else {
            return EINVAL;
        };
        let connection = self.connections.get_mut(&header.dst_port).filter(|c| {
            c.guest_port == header.src_port
                && !matches!(c.state, State::Ended(_))
                && header.src_cid == guest.cid
                && header.dst_cid == HOST_CID
                && header.kind == TYPE_STREAM
        });
        if let Some(connection) = connection {
            connection.receive(header, payload);
            connection.update_event();
        } else if header.op != packet::RESET {
            if self.replies.len() >= MAX_REPLIES {
                self.refused = true;
                return EAGAIN;
            }
            self.replies.push_back(header.reset_reply());
        }
        0
    }

    fn has_packet(&self) -> bool {
        self.guest.is_some()
            && (self.staged.is_some()
                || !self.replies.is_empty()
                || self.connections.values().any(|c| c.next_op().is_some()))
    }

    /// カーネルに次に渡すパケット。取り出されるまで変わらない。
    fn stage(&mut self) -> Option<&[u8]> {
        if self.staged.is_none() {
            self.staged = self.next_packet();
        }
        self.staged.as_deref()
    }

    fn next_packet(&mut self) -> Option<Vec<u8>> {
        let guest = self.guest.as_ref()?;
        if let Some(reply) = self.replies.pop_front() {
            return Some(reply.encode().to_vec());
        }
        let after = (Bound::Excluded(self.last_served), Bound::Unbounded);
        let (host_port, op) = self
            .connections
            .range(after)
            .chain(self.connections.range(..=self.last_served))
            .find_map(|(port, connection)| Some((*port, connection.next_op()?)))?;
        self.last_served = host_port;
        let connection = self.connections.get_mut(&host_port)?;
        let packet = connection.take_packet(op, host_port, guest);
        if connection.released && !connection.reset_wanted {
            self.connections.remove(&host_port);
        }
        Some(packet)
    }
}

impl Connection {
    fn new(guest_port: u32, event: Arc<Event>) -> Self {
        Self {
            guest_port,
            state: State::Connecting,
            requested: false,
            reset_wanted: false,
            released: false,
            received: VecDeque::new(),
            fwd_cnt: 0,
            fwd_cnt_sent: 0,
            credit_update_wanted: false,
            peer_sent_all: false,
            unsent: VecDeque::new(),
            sent_cnt: 0,
            peer_buf_alloc: 0,
            peer_fwd_cnt: 0,
            credit_requested: false,
            peer_receives_no_more: false,
            shutdown_wanted: false,
            shutdown_sent: false,
            read_blocked: false,
            write_blocked: false,
            event,
            event_is_set: false,
        }
    }

    /// 最初の理由を残す。届いたデータは、まだ読める。
    fn end(&mut self, end: End) {
        if !matches!(self.state, State::Ended(_)) {
            self.state = State::Ended(end);
            self.unsent = VecDeque::new();
        }
    }

    fn violation(&mut self) {
        self.reset_wanted = true;
        self.end(End::Violation);
    }

    fn receive(&mut self, header: &Header, payload: &[u8]) {
        self.peer_buf_alloc = header.buf_alloc;
        self.peer_fwd_cnt = header.fwd_cnt;
        if self.credit() > 0 {
            self.credit_requested = false;
        }
        match (header.op, self.state) {
            (packet::RESET, State::Connecting) => self.end(End::Refused),
            (packet::RESET, _) => self.end(End::Reset),
            (packet::RESPONSE, State::Connecting) if self.requested => self.state = State::Open,
            (packet::DATA, State::Open)
                if !self.peer_sent_all && self.received.len() + payload.len() <= RECEIVE_BUFFER =>
            {
                self.received.extend(payload);
            }
            (packet::SHUTDOWN, State::Open) => {
                self.peer_sent_all |= header.flags & packet::SHUTDOWN_SEND != 0;
                if header.flags & packet::SHUTDOWN_RECEIVE != 0 {
                    self.peer_receives_no_more = true;
                    self.unsent = VecDeque::new();
                }
                if self.peer_sent_all && self.peer_receives_no_more {
                    // ゲストの close は、RESET を受け取ると完了する
                    self.reset_wanted = true;
                    self.end(End::Closed);
                }
            }
            (packet::CREDIT_UPDATE, State::Open) => {}
            (packet::CREDIT_REQUEST, State::Open) => self.credit_update_wanted = true,
            _ => self.violation(),
        }
    }

    /// ゲストの受信バッファの空き。ゲストの数字が矛盾していれば 0 とする
    fn credit(&self) -> usize {
        let in_flight = self.sent_cnt.wrapping_sub(self.peer_fwd_cnt);
        self.peer_buf_alloc.saturating_sub(in_flight) as usize
    }

    /// 次にゲストへ送るパケットの種類
    fn next_op(&self) -> Option<u16> {
        if self.reset_wanted {
            return Some(packet::RESET);
        }
        match self.state {
            State::Connecting => (!self.requested).then_some(packet::REQUEST),
            State::Ended(_) => None,
            State::Open if !self.unsent.is_empty() && self.credit() > 0 => Some(packet::DATA),
            State::Open if !self.unsent.is_empty() && !self.credit_requested => {
                Some(packet::CREDIT_REQUEST)
            }
            State::Open
                if self.unsent.is_empty() && self.shutdown_wanted && !self.shutdown_sent =>
            {
                Some(packet::SHUTDOWN)
            }
            State::Open => self.credit_update_wanted.then_some(packet::CREDIT_UPDATE),
        }
    }

    fn take_packet(&mut self, op: u16, host_port: u32, guest: &Guest) -> Vec<u8> {
        let mut len = 0;
        match op {
            packet::RESET => self.reset_wanted = false,
            packet::REQUEST => self.requested = true,
            packet::CREDIT_REQUEST => self.credit_requested = true,
            packet::SHUTDOWN => self.shutdown_sent = true,
            packet::DATA => len = self.unsent.len().min(self.credit()).min(guest.max_payload),
            _ => {}
        }
        // どのパケットも fwd_cnt を伝える
        self.credit_update_wanted = false;
        self.fwd_cnt_sent = self.fwd_cnt;
        let header = Header {
            src_cid: HOST_CID,
            dst_cid: guest.cid,
            src_port: host_port,
            dst_port: self.guest_port,
            len: len as u32,
            kind: TYPE_STREAM,
            op,
            flags: if op == packet::SHUTDOWN {
                packet::SHUTDOWN_SEND
            } else {
                0
            },
            buf_alloc: RECEIVE_BUFFER as u32,
            fwd_cnt: self.fwd_cnt,
        };
        let mut packet = vec![0; HEADER_SIZE + len];
        packet[..HEADER_SIZE].copy_from_slice(&header.encode());
        self.unsent
            .read_exact(&mut packet[HEADER_SIZE..])
            .expect("len は unsent の長さ以下");
        self.sent_cnt = self.sent_cnt.wrapping_add(len as u32);
        if len > 0 {
            self.update_event();
        }
        packet
    }

    fn finish_connect(&mut self) -> io::Result<()> {
        self.write_blocked = self.state == State::Connecting;
        match self.state {
            State::Connecting => Err(ErrorKind::WouldBlock.into()),
            State::Open | State::Ended(End::Closed) => Ok(()),
            State::Ended(end) => Err(end.into()),
        }
    }

    fn can_read(&self) -> bool {
        !self.received.is_empty() || self.peer_sent_all || matches!(self.state, State::Ended(_))
    }

    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        self.read_blocked = !self.can_read();
        if self.received.is_empty() {
            return match self.state {
                _ if self.peer_sent_all => Ok(0),
                State::Ended(end) => Err(end.into()),
                _ => Err(ErrorKind::WouldBlock.into()),
            };
        }
        let count = self.received.read(buffer)?;
        self.fwd_cnt = self.fwd_cnt.wrapping_add(count as u32);
        // Linux が一度に送る量は、自分の受信バッファの大きさも超えない。
        // それが小さいときも止まらないように、小さい方の 1/4 を読むごとに知らせる
        let window = (RECEIVE_BUFFER as u32).min(self.peer_buf_alloc);
        if self.fwd_cnt.wrapping_sub(self.fwd_cnt_sent) >= window / 4 {
            self.credit_update_wanted = true;
        }
        Ok(count)
    }

    fn can_write(&self) -> bool {
        match self.state {
            State::Connecting => false,
            State::Open => {
                self.shutdown_wanted
                    || self.peer_receives_no_more
                    || self.unsent.len() < SEND_BUFFER
            }
            State::Ended(_) => true,
        }
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        self.write_blocked = !self.can_write();
        if self.write_blocked {
            return Err(ErrorKind::WouldBlock.into());
        }
        if let State::Ended(end) = self.state {
            return Err(end.into());
        }
        if self.shutdown_wanted || self.peer_receives_no_more {
            return Err(ErrorKind::BrokenPipe.into());
        }
        let count = bytes.len().min(SEND_BUFFER - self.unsent.len());
        self.unsent.extend(&bytes[..count]);
        Ok(count)
    }

    /// `WouldBlock` を返した操作を、やり直せる間だけ立てる。
    fn update_event(&mut self) {
        let ready = self.read_blocked && self.can_read() || self.write_blocked && self.can_write();
        if ready != mem::replace(&mut self.event_is_set, ready) {
            if ready {
                self.event.set();
            } else {
                self.event.clear();
            }
        }
    }
}

impl Host {
    fn vsock_send(&self, header: u64, data: u64, len: u32) -> i32 {
        if len > MAX_PAYLOAD {
            return EINVAL;
        }
        let Ok(raw) = self.memory.read_array(header, 0) else {
            return EFAULT;
        };
        let header = Header::decode(&raw);
        if header.len != len {
            return EINVAL;
        }
        let mut payload = vec![0; len as usize];
        if self.memory.read(data, &mut payload).is_err() {
            return EFAULT;
        }
        self.handle
            .update_vsock(|vsock| vsock.receive(&header, &payload))
    }

    fn vsock_rx_len(&self) -> u32 {
        // HEADER_SIZE + MAX_PAYLOAD 以下なので、必ず収まる
        self.handle.vsock().stage().map_or(0, <[u8]>::len) as u32
    }

    /// 次のパケットを取り出し、先頭の `max` バイトまでを写す。`buffer` が 0 なら写さない。
    fn vsock_recv(&self, buffer: u64, max: u32) -> i32 {
        let (packet, resume) = {
            let mut vsock = self.handle.vsock();
            vsock.stage();
            let packet = vsock.staged.take();
            let room = vsock.replies.len() < MAX_REPLIES;
            let resume = vsock.refused && room;
            vsock.refused &= !room;
            (packet, resume)
        };
        if resume {
            // 断ったパケットを送り直させる
            self.handle.raise_irq(Irq::Vsock);
        }
        let Some(packet) = packet else {
            return 0;
        };
        let count = packet.len().min(max as usize);
        if buffer != 0 && self.memory.write(buffer, &packet[..count]).is_err() {
            return EFAULT;
        }
        packet.len() as i32
    }
}

// 戻り値は C では符号なしだが、カーネルは負のエラー番号として読む
host_functions! {
    fn w2c_unkernel_wasm_driver_vsock_init(host: &Host, guest_cid: u32, max_packet: u32) -> u32 {
        Ok(host.handle.vsock().start(guest_cid, max_packet) as u32)
    }

    fn w2c_unkernel_wasm_driver_vsock_send(host: &Host, header: u64, data: u64, len: u32) -> u32 {
        Ok(host.vsock_send(header, data, len) as u32)
    }

    fn w2c_unkernel_wasm_driver_vsock_rx_len(host: &Host) -> u32 {
        Ok(host.vsock_rx_len())
    }

    fn w2c_unkernel_wasm_driver_vsock_recv(host: &Host, buffer: u64, max: u32) -> u32 {
        Ok(host.vsock_recv(buffer, max) as u32)
    }

    /// スナップショットは使わないため、復元後に残す接続はない
    fn w2c_unkernel_wasm_driver_vsock_keep(_host: &Host, _guest_port: u32, _host_port: u32) -> u32 {
        Ok(0)
    }
}
