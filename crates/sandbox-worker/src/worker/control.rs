use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use sandbox_proto::{
    Decoder, Error, Exec, Exit, Failure, FileErrorCode, MAX_DATA, MAX_REPLY_JSON, Message, Open,
    ReadFile, Reply, Request, WriteFile, exit_status, preamble,
};

use super::deadline::Watchdog;
use super::{VmEnd, files, setup};
use crate::handle::Handle;
use crate::session::{self, Command, Event, ExitStatus, Session};
use crate::vm::max_processes;
use crate::vsock::VsockStream;

const MEMORY_MB: std::ops::RangeInclusive<u32> = 64..=2048;
/// 1 日まで
const TIMEOUT_MS: std::ops::RangeInclusive<u64> = 1..=24 * 60 * 60 * 1000;
/// 起動中のゲストに断られてから、繋ぎ直すまでの時間
const RETRY: Duration = Duration::from_millis(2);
/// 終わると決めてから、残りを相手が受け取るのを待つ時間
const GRACE: Duration = Duration::from_secs(5);
/// ゲストのサービスが先に止まったときに、VM の停止を待つ時間。BusyBox の init は、プロセスを
/// 止めてから電源を切るまでに、必ず 2 秒待つ
const SHUTDOWN: Duration = Duration::from_secs(3);
/// `Failure::Engine` に入れる、パニックの文言とコンソールの末尾それぞれの上限
const MAX_TEXT: usize = 4096;
// 不正なバイトは 3 バイトの文字に置き換わる。JSON のエスケープ (2 倍) より大きい
const _: () = assert!(3 * (2 * MAX_TEXT + 200) <= MAX_REPLY_JSON);

/// 通信路の処理。待つ所は全て [`wait`](Self::wait) を通り、切断を見逃さない。
pub(super) struct Control {
    socket: Arc<OwnedFd>,
    watchdog: Arc<Watchdog>,
    decoder: Decoder<Request>,
    buffer: Box<[u8; MAX_DATA]>,
    handle: Handle,
    vm_end: Arc<VmEnd>,
    vm_ended: bool,
    /// 検査した設定を渡すと、メインスレッドが VM を動かし始める
    start: Sender<Open>,
    /// 終わると決めた後の期限。相手が読まなくても、これを過ぎたら終了する
    give_up_at: Option<Instant>,
}

/// 処理をやめる理由
enum Stop {
    /// 相手が通信路を閉じた
    Closed,
    /// 相手が読まないまま、期限を過ぎた
    GaveUp,
    /// VM を使えなくなった。ゲストが作れる文字列を含む
    Engine(String),
    /// 相手が決まりに反した
    Protocol(String),
    /// 相手の版が違うか、相手がこのプロトコルを話していない。フレームを送っても通じない
    Incompatible,
}

type Result<T> = std::result::Result<T, Stop>;

/// ゲストで動かすコマンドの、入出力の扱い。
struct Streams {
    kind: Kind,
    /// `StdinEnd` を受け取ったか、受け取ることのない要求である
    stdin_ended: bool,
    /// ファイル操作の stderr の先頭
    diagnostics: Vec<u8>,
}

enum Kind {
    Exec,
    /// 続く `Stdin` の残り
    Write(u64),
    /// 読み込める残り。ゲストが大きさを偽っても、これを超えて送らない
    Read(u64),
}

/// コマンドの終わり方。
enum End {
    Exited(Exit),
    StartFailed(String),
    /// `Kind::Read` の上限を超えたため、途中でやめた
    TooLarge,
}

impl Streams {
    fn new(kind: Kind) -> Self {
        Self {
            stdin_ended: matches!(kind, Kind::Read(_)),
            kind,
            diagnostics: Vec::new(),
        }
    }

    /// 届いた `Stdin` の量を確かめる。
    fn accept(&mut self, len: usize) -> Result<()> {
        if let Kind::Write(left) = &mut self.kind {
            *left = left.checked_sub(len as u64).ok_or_else(wrong_size)?;
        }
        Ok(())
    }

    fn end_stdin(&mut self) -> Result<()> {
        self.stdin_ended = true;
        match self.kind {
            Kind::Write(1..) => Err(wrong_size()),
            _ => Ok(()),
        }
    }
}

fn wrong_size() -> Stop {
    Stop::Protocol("プロトコル違反: 内容の長さが WriteFile の size と違う".into())
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        match error {
            Error::BadMagic | Error::VersionMismatch { .. } => Self::Incompatible,
            error => Self::Protocol(format!("プロトコル違反: {error}")),
        }
    }
}

fn unexpected() -> Stop {
    Stop::Protocol("プロトコル違反: フレームの順序が正しくない".into())
}

impl Control {
    pub(super) fn new(
        socket: Arc<OwnedFd>,
        watchdog: Arc<Watchdog>,
        handle: Handle,
        vm_end: Arc<VmEnd>,
        start: Sender<Open>,
    ) -> Self {
        Self {
            socket,
            watchdog,
            decoder: Decoder::new(),
            buffer: Box::new([0; MAX_DATA]),
            handle,
            vm_end,
            vm_ended: false,
            start,
            give_up_at: None,
        }
    }

    /// 終わるまで動かし、プロセスの終了コードを返す。
    pub(super) fn run(&mut self) -> i32 {
        let Err(stop) = self.serve();
        self.watchdog.busy();
        let (message, status) = match stop {
            Stop::Closed => return exit_status::CLOSED,
            Stop::GaveUp => return exit_status::ENGINE,
            Stop::Incompatible => return exit_status::PROTOCOL,
            Stop::Engine(reason) => (self.engine_message(&reason), exit_status::ENGINE),
            Stop::Protocol(message) => (message, exit_status::PROTOCOL),
        };
        self.limit_time();
        let _ = self.send(&Reply::Failed(Failure::Engine { message }));
        status
    }

    fn serve(&mut self) -> Result<std::convert::Infallible> {
        // 相手の版を見る前に送る。違っていても、相手はこれで気付ける
        self.send_bytes(&preamble())?;
        let Request::Open(open) = self.receive()? else {
            return Err(unexpected());
        };
        let Open {
            memory_limit_mb,
            session_timeout_ms,
            idle_timeout_ms,
            jit: _,
        } = open;
        if !MEMORY_MB.contains(&memory_limit_mb) {
            return Err(Stop::Protocol(format!(
                "memory_limit_mb が範囲外: {memory_limit_mb}"
            )));
        }
        for (name, value) in [
            ("session_timeout_ms", session_timeout_ms),
            ("idle_timeout_ms", idle_timeout_ms),
        ] {
            if !TIMEOUT_MS.contains(&value) {
                return Err(Stop::Protocol(format!("{name} が範囲外: {value}")));
            }
        }
        self.watchdog.set(
            Duration::from_millis(session_timeout_ms),
            Duration::from_millis(idle_timeout_ms),
        );
        self.start.send(open).expect("メインスレッドは待っている");
        let stream = self.boot()?;
        self.set_up(stream, max_processes(memory_limit_mb))?;
        self.send(&Reply::Done)?;
        loop {
            self.watchdog.idle();
            let request = self.receive()?;
            self.watchdog.busy();
            match request {
                Request::Exec(request) => self.exec(request)?,
                Request::WriteFile(request) => self.write_file(&request)?,
                Request::ReadFile(request) => self.read_file(&request)?,
                _ => return Err(unexpected()),
            }
        }
    }

    /// ゲストのセッションサービスが待ち受けを始めるまで待ち、最初の接続を返す。
    fn boot(&mut self) -> Result<VsockStream> {
        loop {
            let stream = self.connect()?;
            loop {
                match stream.finish_connect() {
                    Ok(()) => return Ok(stream),
                    Err(error) => match error.kind() {
                        ErrorKind::WouldBlock => self.wait_quietly(Some(stream.as_fd()), None)?,
                        ErrorKind::ConnectionRefused => break,
                        _ => return Err(self.guest_failed(&error)),
                    },
                }
            }
            drop(stream);
            self.wait_quietly(None, Some(RETRY))?;
        }
    }

    /// 指定したイメージで起動したことを確かめ、上限と `/work` を用意する。
    fn set_up(&mut self, stream: VsockStream, max_processes: usize) -> Result<()> {
        let env: [(&str, &str); 0] = [];
        let limit = max_processes.to_string();
        let args = ["sh", "-c", setup::SCRIPT, "sh", &limit];
        let command =
            Command::new(&args, env, "/", "root").expect("固定のコマンドで、条件を満たす");
        let mut session = Session::new(stream, command);
        session.end_stdin();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        loop {
            let mut timeout = Some(Duration::ZERO);
            match session.poll() {
                Ok(Some(Event::Stdout(data))) => keep(&mut stdout, data),
                Ok(Some(Event::Stderr(data))) => keep(&mut stderr, data),
                Ok(Some(Event::Exited(status))) => {
                    return setup::check(&stdout, &stderr, status).map_err(Stop::Engine);
                }
                Ok(Some(Event::StartFailed(message))) => {
                    return Err(Stop::Engine(format!(
                        "イメージのシェルを動かせない: {message}"
                    )));
                }
                Ok(None) => timeout = None,
                Err(error) => return Err(self.guest_failed(&error)),
            }
            self.wait_quietly(Some(session.as_fd()), timeout)?;
        }
    }

    fn connect(&mut self) -> Result<VsockStream> {
        self.handle
            .connect(session::PORT)
            .map_err(|error| self.guest_failed(&error))
    }

    fn exec(&mut self, request: Exec) -> Result<()> {
        let mut streams = Streams::new(Kind::Exec);
        let command = Command::new(&request.command, &request.env, &request.cwd, &request.user);
        let reply = match command {
            Ok(command) => match self.run_command(command, &mut streams)? {
                End::Exited(exit) => Reply::Exited(exit),
                End::StartFailed(message) => start_failed(&message),
                End::TooLarge => unreachable!("exec の出力は、.so が制限する"),
            },
            Err(error) => start_failed(&error.to_string()),
        };
        self.finish(&reply, &streams)
    }

    fn write_file(&mut self, request: &WriteFile) -> Result<()> {
        let command = files::write(request).map_err(|e| bad_path(&e))?;
        self.file_operation(command, Streams::new(Kind::Write(request.size)))
    }

    fn read_file(&mut self, request: &ReadFile) -> Result<()> {
        let command = files::read(request).map_err(|e| bad_path(&e))?;
        self.file_operation(command, Streams::new(Kind::Read(request.max_bytes)))
    }

    fn file_operation(&mut self, command: Command, mut streams: Streams) -> Result<()> {
        let end = self.run_command(command, &mut streams)?;
        let detail = String::from_utf8_lossy(&streams.diagnostics);
        let detail = detail.trim_end();
        let result = match &end {
            // cat は stdin の終わりまで読むため、書き込みの成功より先に StdinEnd が届いている。逆に、届いていても
            // cat が読んだとは限らない。読まずに終わると、残りは kwtty が捨てる。壊れた cat は、気付ける分だけ止める
            End::Exited(Exit::Code(0)) if !streams.stdin_ended => {
                Err("内容を受け取り終える前に、成功したと伝えてきた".into())
            }
            End::Exited(exit) => {
                files::check(*exit, detail).ok_or_else(|| format!("{exit:?}: {detail}"))
            }
            End::StartFailed(message) if files::is_shortage(message) => {
                Ok(Err(FileErrorCode::NoSpace))
            }
            End::StartFailed(message) => Err(message.clone()),
            End::TooLarge => Ok(Err(FileErrorCode::TooLarge)),
        };
        let reply = match result {
            Ok(Ok(())) => Reply::Done,
            Ok(Err(code)) => {
                let mut message = files::describe(code).to_owned();
                if !detail.is_empty() {
                    message = format!("{message}: {detail}");
                }
                Reply::Failed(Failure::File {
                    code,
                    message: printable(message.as_bytes(), MAX_TEXT + 100),
                })
            }
            // ゲストのシェルや cat が壊されたか、手順の途中で止められた
            Err(reason) => {
                return Err(Stop::Engine(format!(
                    "ゲストでファイル操作の手順を動かせない: {reason}"
                )));
            }
        };
        self.finish(&reply, &streams)
    }

    /// 終端の応答を送り、残りの stdin を読み捨てる。
    fn finish(&mut self, reply: &Reply, streams: &Streams) -> Result<()> {
        self.send(reply)?;
        let mut stdin_ended = streams.stdin_ended;
        while !stdin_ended {
            match self.receive()? {
                Request::Stdin(_) => {}
                Request::StdinEnd => stdin_ended = true,
                _ => return Err(unexpected()),
            }
        }
        Ok(())
    }

    /// コマンドが終わるまで stdin と出力を流す。
    fn run_command(&mut self, command: Command, streams: &mut Streams) -> Result<End> {
        let mut session = Session::new(self.connect()?, command);
        if streams.stdin_ended {
            session.end_stdin();
        }
        let mut stdin = Vec::new();
        let mut written = 0;
        // 出力が続いていても、1 周ごとに stdin と切断も調べる
        loop {
            let mut blocked = false;
            match session.poll() {
                Ok(Some(Event::Stdout(data))) => match &mut streams.kind {
                    Kind::Exec => self.send(&Reply::Stdout(data.to_vec()))?,
                    Kind::Write(_) => {}
                    Kind::Read(left) => match left.checked_sub(data.len() as u64) {
                        Some(rest) => {
                            *left = rest;
                            self.send(&Reply::Stdout(data.to_vec()))?;
                        }
                        None => return Ok(End::TooLarge),
                    },
                },
                Ok(Some(Event::Stderr(data))) => match streams.kind {
                    Kind::Exec => self.send(&Reply::Stderr(data.to_vec()))?,
                    _ => keep(&mut streams.diagnostics, data),
                },
                Ok(Some(Event::Exited(status))) => {
                    return Ok(End::Exited(match status {
                        ExitStatus::Code(code) => Exit::Code(code),
                        ExitStatus::Signal(signal) => Exit::Signal(signal),
                    }));
                }
                Ok(Some(Event::StartFailed(message))) => return Ok(End::StartFailed(message)),
                Ok(None) => blocked = true,
                // VM が止まったときも、それまでの出力を全て渡した後でここに来る
                Err(error) => return Err(self.guest_failed(&error)),
            }

            if written == stdin.len()
                && let Some(request) = self.try_receive()?
            {
                match request {
                    Request::Stdin(data) if !streams.stdin_ended => {
                        streams.accept(data.len())?;
                        (stdin, written) = (data, 0);
                    }
                    Request::StdinEnd if !streams.stdin_ended => {
                        streams.end_stdin()?;
                        session.end_stdin();
                    }
                    _ => return Err(unexpected()),
                }
                // 続きが既に手元にあると、通信路を待っても起こされない
                blocked = false;
            }
            if written < stdin.len() {
                let count = session.write_stdin(&stdin[written..]);
                written += count;
                blocked &= count == 0;
            }

            // ゲストが受け取るまで、次の stdin は読まない
            let events = if written == stdin.len() {
                libc::POLLIN
            } else {
                0
            };
            let timeout = (!blocked).then_some(Duration::ZERO);
            self.wait(events, Some(session.as_fd()), timeout)?;
        }
    }

    /// ゲストとの接続の失敗を、終わる理由にする。
    fn guest_failed(&mut self, error: &io::Error) -> Stop {
        let until = match error.kind() {
            // VM が止まった。接続が切れた少し後に、理由が届く
            ErrorKind::ConnectionAborted => {
                self.limit_time();
                None
            }
            // 電源を切る途中では、VM より先にサービスが止まる
            ErrorKind::UnexpectedEof
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionRefused => Some(Instant::now() + SHUTDOWN),
            _ => Some(Instant::now()),
        };
        loop {
            if let Err(stop) = self.check_vm() {
                return stop;
            }
            let left = until.map(|until| until.saturating_duration_since(Instant::now()));
            if left == Some(Duration::ZERO) {
                return Stop::Engine(format!("ゲストとの通信に失敗した: {error}"));
            }
            if let Err(stop) = self.wait(0, None, left) {
                return stop;
            }
        }
    }

    fn check_vm(&self) -> Result<()> {
        if !self.vm_ended {
            return Ok(());
        }
        let reason = self.vm_end.reason.get();
        Err(Stop::Engine(reason.cloned().unwrap_or_default()))
    }

    fn engine_message(&self, reason: &str) -> String {
        // パニックの文言を除き、理由は短い
        let reason = printable(reason.as_bytes(), MAX_TEXT + 100);
        let console = printable(&self.handle.console_tail(), MAX_TEXT);
        if console.trim().is_empty() {
            return reason;
        }
        format!("{reason}\nコンソールの末尾:\n{console}")
    }

    /// 次の要求を待つ。その間に VM が止まったら、エラーにする。
    fn receive(&mut self) -> Result<Request> {
        loop {
            self.check_vm()?;
            if let Some(request) = self.try_receive()? {
                return Ok(request);
            }
            self.wait(libc::POLLIN, None, None)?;
        }
    }

    /// 要求が来てはならない間に待つ。VM が止まるか、要求が来たらエラーにする。
    fn wait_quietly(&mut self, guest: Option<BorrowedFd>, timeout: Option<Duration>) -> Result<()> {
        self.wait(libc::POLLIN, guest, timeout)?;
        self.check_vm()?;
        match self.try_receive()? {
            None => Ok(()),
            Some(_) => Err(unexpected()),
        }
    }

    /// 要求が揃っていれば返す。待たない。
    fn try_receive(&mut self) -> Result<Option<Request>> {
        if let Some(request) = self.decoder.next()? {
            return Ok(Some(request));
        }
        // SAFETY: buffer は書き込める
        let count = unsafe {
            libc::recv(
                self.socket.as_raw_fd(),
                self.buffer.as_mut_ptr().cast(),
                self.buffer.len(),
                libc::MSG_DONTWAIT,
            )
        };
        match transferred(count)? {
            None => Ok(None),
            Some(0) => Err(Stop::Closed),
            Some(count) => {
                self.decoder.push(&self.buffer[..count]);
                Ok(self.decoder.next()?)
            }
        }
    }

    fn send(&mut self, reply: &Reply) -> Result<()> {
        let mut bytes = Vec::new();
        reply
            .encode(&mut bytes)
            .expect("出力も文言も、フレームの上限より短い");
        self.send_bytes(&bytes)
    }

    /// 全て送るまで待つ。
    fn send_bytes(&mut self, mut bytes: &[u8]) -> Result<()> {
        while !bytes.is_empty() {
            // SAFETY: bytes は読み取れる
            let count = unsafe {
                libc::send(
                    self.socket.as_raw_fd(),
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                )
            };
            match transferred(count)? {
                Some(count) => bytes = &bytes[count..],
                None => self.wait(libc::POLLOUT, None, None)?,
            }
        }
        Ok(())
    }

    /// 通信路の `events`、`guest` の読み取り、VM の停止、`timeout` のどれかまで待つ。
    /// 何もなくても戻ることがある。通信路が切れたらエラーにする。
    fn wait(
        &mut self,
        events: libc::c_short,
        guest: Option<BorrowedFd>,
        timeout: Option<Duration>,
    ) -> Result<()> {
        let left = match self
            .give_up_at
            .map(|at| at.checked_duration_since(Instant::now()))
        {
            Some(None) => return Err(Stop::GaveUp),
            Some(left) => left,
            None => None,
        };
        let timeout = [timeout, left].into_iter().flatten().min();
        // 早く起きて何度も回らないように切り上げる
        let timeout = timeout.map_or(-1, |t| t.as_micros().div_ceil(1000) as libc::c_int);

        let poll = |fd, events| libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        const SKIP: libc::c_int = -1; // poll は負の fd を無視する
        let vm = if self.vm_ended {
            SKIP
        } else {
            self.vm_end.event.as_fd().as_raw_fd()
        };
        let mut fds = [
            // 相手が片方向だけ閉じても、続きは送られてこないため、切断とみなす
            poll(self.socket.as_raw_fd(), events | libc::POLLRDHUP),
            poll(vm, libc::POLLIN),
            poll(guest.map_or(SKIP, |fd| fd.as_raw_fd()), libc::POLLIN),
        ];
        // SAFETY: fds は呼び出しの間有効
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) } < 0 {
            let error = io::Error::last_os_error();
            assert_eq!(error.kind(), ErrorKind::Interrupted, "poll: {error}");
            return Ok(());
        }
        if fds[0].revents & !(libc::POLLIN | libc::POLLOUT) != 0 {
            return Err(Stop::Closed);
        }
        if fds[1].revents != 0 {
            self.vm_ended = true;
            self.limit_time();
        }
        Ok(())
    }

    fn limit_time(&mut self) {
        self.give_up_at
            .get_or_insert_with(|| Instant::now() + GRACE);
    }
}

/// パスは `.so` が検査している。
fn bad_path(error: &session::InvalidCommand) -> Stop {
    Stop::Protocol(format!("プロトコル違反: パスが正しくない: {error}"))
}

/// 先頭の `MAX_TEXT` バイトだけを残す。
fn keep(kept: &mut Vec<u8>, data: &[u8]) {
    let room = MAX_TEXT - kept.len();
    kept.extend_from_slice(&data[..data.len().min(room)]);
}

fn start_failed(message: &str) -> Reply {
    Reply::Failed(Failure::Start {
        message: printable(message.as_bytes(), MAX_TEXT),
    })
}

/// `recv` と `send` の戻り値。`None` は、今はできないことを表す。
fn transferred(count: isize) -> Result<Option<usize>> {
    if let Ok(count) = usize::try_from(count) {
        return Ok(Some(count));
    }
    match io::Error::last_os_error().kind() {
        ErrorKind::WouldBlock | ErrorKind::Interrupted => Ok(None),
        _ => Err(Stop::Closed),
    }
}

/// 末尾の `max` バイトを、端末やログを乱さない文字列にする。改行とタブは残す。
fn printable(bytes: &[u8], max: usize) -> String {
    let tail = &bytes[bytes.len().saturating_sub(max)..];
    String::from_utf8_lossy(tail)
        .chars()
        .filter(|c| *c != '\r')
        .map(|c| match c {
            '\n' | '\t' => c,
            // 行の区切りと、文字の並ぶ向きを変える文字
            '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => char::REPLACEMENT_CHARACTER,
            c if c.is_control() => char::REPLACEMENT_CHARACTER,
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_text_is_cleaned_and_bounded() {
        assert_eq!(printable(b"a\r\n\tb", 100), "a\n\tb");
        assert_eq!(
            printable("\x1b[31m\0日\u{9b}\x7f".as_bytes(), 100),
            "\u{fffd}[31m\u{fffd}日\u{fffd}\u{fffd}"
        );
        assert_eq!(
            printable(
                "\u{2027}\u{2028}\u{2029}\u{202a}\u{202e}\u{202f}".as_bytes(),
                100
            ),
            "\u{2027}\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{202f}"
        );
        assert_eq!(
            printable("\u{2065}\u{2066}\u{2069}\u{206a}".as_bytes(), 100),
            "\u{2065}\u{fffd}\u{fffd}\u{206a}"
        );
        assert_eq!(printable(b"0123456789", 4), "6789");
        // 文字の途中で切れても、不正な文字列にならない
        assert_eq!(printable("日本".as_bytes(), 4), "\u{fffd}本");
    }
}
