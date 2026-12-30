//! ワーカーのプロセスと通信路。決まりは [`sandbox_proto`] にある。
//!
//! # プロセスの扱い
//!
//! 起動した後は、PID ではなく pidfd だけを使う。呼び出し元のプロセスには `waitpid(-1)` で他人の子を
//! 回収するコードや、`SIGCHLD` を無視する設定がありうる。回収された PID は別のプロセスに再利用される
//! ため、PID への操作は無関係のプロセスを止めうる。先に回収されていても (`ECHILD`)、終わったことは
//! 確かなので、エラーにはしない。
//!
//! `pidfd_open` (Linux 5.3) と `waitid(P_PIDFD)` (5.4) が要る。使えなければ、ワーカーを起動せずに
//! エラーにする。
//!
//! # 期限
//!
//! ワーカーを信頼しないため、待つときだけでなく、送受信を繰り返すたびに [`Deadline`] を確かめる。少しずつ
//! 送り続けられても、期限は延びない。期限の後にするのは [`Worker::destroy`] だけで、これも
//! [`KILL_GRACE`] までしか待たない。

use std::ffi::{CStr, CString, OsStr, c_void};
use std::fs::{self, File};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{io, mem, ptr};

use sandbox_proto::{
    Decoder, Error, Failure, IMAGE_FD, MAX_DATA, Message, PROTOCOL_VERSION, Reply, Request,
    Timeout, WORKER_FD, exit_status, preamble,
};

const FILE_NAME: &str = "php-linux-worker";
/// ワーカーに渡す fd のうち、最も大きい番号
const LAST_FD: libc::c_int = IMAGE_FD;
const _: () = assert!(WORKER_FD < IMAGE_FD);
/// 通信路が切れてから、ワーカーの終了を待つ時間。普通は、切れるのとほぼ同時に終わる
const EXIT_GRACE: Duration = Duration::from_secs(1);
/// SIGKILL してから、終了を待つ時間。普通は数ミリ秒で終わる。カーネルの中で止まっているプロセスは、
/// SIGKILL でもすぐには終わらない
const KILL_GRACE: Duration = Duration::from_secs(2);

/// 1 回の呼び出しか、セッション全体の期限。`CLOCK_MONOTONIC` で測るため、時刻の変更の影響は受けず、ホストのサスペンド中は
/// 進まない。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Deadline {
    at: Instant,
    /// 期限を決めた設定の名前と値
    source: (&'static str, Duration),
}

impl Deadline {
    /// `start` から数える。
    pub(crate) fn new(start: Instant, name: &'static str, limit: Duration) -> Self {
        Self {
            at: start + limit,
            source: (name, limit),
        }
    }

    /// 早い方。同じなら `self`。
    pub(crate) fn min(self, other: Self) -> Self {
        if other.at < self.at { other } else { self }
    }

    fn passed(&self) -> bool {
        Instant::now() >= self.at
    }
}

/// セッション全体の期限を決める設定
pub(crate) const SESSION_TIMEOUT: &str = "session_timeout_ms";

/// ワーカーを使えなくなった理由の分類。`status` と `error.code` を決める。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cause {
    /// 呼び出しの期限
    CallTimeout,
    /// セッションの期限。`.so` とワーカーのどちらが先に気付いても、同じ物になる
    Expired(Timeout),
    /// それ以外
    Died,
}

/// ワーカーを使えなくなった理由。
#[derive(Debug)]
pub(crate) enum Lost {
    /// ワーカーが伝えてきた。ゲストが作れる文字列を含む
    Engine(String),
    /// ワーカーが、自分で監視する期限で終わったと伝えてきた
    Expired(Timeout),
    /// 何も言わずに終わった
    Died,
    /// 決まりに反する物を送ってきた
    Violation(String),
    /// 期限までに終わらなかった
    TimedOut,
}

impl Lost {
    pub(crate) fn unexpected() -> Self {
        Self::Violation("フレームの順序が正しくない".into())
    }
}

impl From<Error> for Lost {
    fn from(error: Error) -> Self {
        Self::Violation(match error {
            Error::BadMagic => "このプロトコルを話していない".into(),
            Error::VersionMismatch { peer } => format!(
                "プロトコルの版が違う (.so は {PROTOCOL_VERSION}、ワーカーは {peer})。\
                 .so とワーカーは、同じビルドの物を使う"
            ),
            error => error.to_string(),
        })
    }
}

/// 送る stdin。終わりの印までを含む。
pub(crate) struct Input<'a> {
    rest: &'a [u8],
    ended: bool,
}

impl<'a> Input<'a> {
    pub(crate) fn new(stdin: &'a [u8]) -> Self {
        Self {
            rest: stdin,
            ended: false,
        }
    }

    /// stdin のない要求で使う。終わりの印も送らない。
    pub(crate) fn none() -> Self {
        Self {
            rest: &[],
            ended: true,
        }
    }

    fn next(&mut self) -> Option<Request> {
        if self.ended {
            return None;
        }
        if self.rest.is_empty() {
            self.ended = true;
            return Some(Request::StdinEnd);
        }
        let (chunk, rest) = self.rest.split_at(self.rest.len().min(MAX_DATA));
        self.rest = rest;
        Some(Request::Stdin(chunk.to_vec()))
    }
}

/// 起動したワーカー。破棄すると、強制終了して回収する。
pub(crate) struct Worker {
    /// 今の呼び出しの期限
    deadline: Deadline,
    socket: OwnedFd,
    pidfd: OwnedFd,
    /// 起動したプロセス。fork した子プロセスで破棄されたら、fd を閉じるだけにする
    owner: u32,
    /// 終了を確かめた。通信路に残っている物は、まだ読める
    exited: bool,
    /// 強制終了と回収を済ませた
    destroyed: bool,
    decoder: Decoder<Reply>,
    buffer: Box<[u8]>,
    outbox: Vec<u8>,
    sent: usize,
    /// 送信が失敗した。もう何も送れないが、届く物はまだ読める
    send_failed: bool,
    /// `StdinEnd` をまだ送っていない
    input_open: bool,
}

impl Worker {
    /// `dir` のワーカーを起動する。`image` は、起動したら閉じる。起動そのものは途中でやめられず、`deadline` は
    /// その後の [`next`](Self::next) から働く。
    pub(crate) fn spawn(dir: &Path, image: File, deadline: Deadline) -> Result<Self, String> {
        let path = dir.join(FILE_NAME);
        let failed = |what: &str, error| format!("{what}: {error}");
        probe_pidfd().map_err(|e| failed("pidfd を使えない (Linux 5.4 以上が要る)", e))?;
        let (socket, theirs) = socket_pair().map_err(|e| failed("通信路を作れない", e))?;
        let image =
            above_worker_fds(image.into()).map_err(|e| failed("イメージの fd を作れない", e))?;
        let pid = launch(&path, &theirs, &image)
            .map_err(|e| failed(&format!("ワーカー {} を起動できない", path.display()), e))?;
        drop((theirs, image));
        let pidfd = own_pidfd(pid).map_err(|e| match e.raw_os_error() {
            Some(libc::ESRCH | libc::ECHILD) => {
                "ワーカーが、起動した直後に終了した (終わり方は不明)".into()
            }
            _ => failed("ワーカーの pidfd を開けない", e),
        })?;
        Ok(Self {
            deadline,
            socket,
            pidfd,
            owner: std::process::id(),
            exited: false,
            destroyed: false,
            decoder: Decoder::new(),
            buffer: vec![0; MAX_DATA].into(),
            outbox: preamble().to_vec(),
            sent: 0,
            send_failed: false,
            input_open: false,
        })
    }

    /// 起動したプロセスではなく、そこから fork した子プロセスにいる。
    pub(crate) fn is_forked(&self) -> bool {
        self.owner != std::process::id()
    }

    /// 要求を送信待ちに入れる。実際には [`next`](Self::next) が送る。
    pub(crate) fn send(&mut self, request: &Request) -> Result<(), Lost> {
        self.input_open = matches!(request, Request::Exec(_) | Request::WriteFile(_));
        request.encode(&mut self.outbox).map_err(Lost::from)
    }

    /// 次の応答を待つ。その間に `input` も送る。
    pub(crate) fn next(&mut self, input: &mut Input) -> Result<Reply, Lost> {
        loop {
            // 出力が続いていても、送る方も進める
            self.flush(input);
            match self.receive()? {
                Some(reply) => return Ok(reply),
                None => self.wait(),
            }
        }
    }

    /// 要求の終端を受け取った後に呼ぶ。残りの stdin は省き、次の要求を送れるようにする。
    pub(crate) fn finish_input(&mut self) -> Result<(), Lost> {
        let mut end = if self.input_open {
            Input::new(&[])
        } else {
            Input::none()
        };
        loop {
            self.flush(&mut end);
            if self.outbox.is_empty() {
                return Ok(());
            }
            match self.receive()? {
                Some(_) => return Err(Lost::unexpected()),
                None if self.send_failed => return Err(Lost::Died),
                None => self.wait(),
            }
        }
    }

    /// 呼び出しを始める。待機中のワーカーが、まだ使えるかを確かめる。待たない。
    pub(crate) fn begin(&mut self, call: Deadline, session: Deadline) -> Result<(), Lost> {
        // 待機中に終わっていたら、セッションの期限を過ぎていても、先に終わった理由を返す
        self.deadline = call;
        self.exited = self.exited || poll(&mut [readable(&self.pidfd)], Instant::now());
        if self.receive()?.is_some() {
            return Err(Lost::unexpected());
        }
        self.deadline = call.min(session);
        if self.deadline.passed() {
            return Err(Lost::TimedOut);
        }
        Ok(())
    }

    /// 使えなくなった理由の、分類と文。ワーカーは、この後すぐに破棄する。
    pub(crate) fn explain(&self, lost: Lost) -> (Cause, String) {
        let expired = |timeout| {
            let message = match timeout {
                Timeout::Session => "session_timeout_ms を過ぎたため、VM が終了した",
                Timeout::Idle => "idle_timeout_ms の間使われなかったため、VM が終了した",
            };
            (Cause::Expired(timeout), message.to_owned())
        };
        let message = match lost {
            Lost::Engine(message) => message,
            Lost::Violation(message) => format!("ワーカーとの通信の誤り: {message}"),
            Lost::Expired(timeout) => return expired(timeout),
            Lost::TimedOut => {
                let (name, limit) = self.deadline.source;
                let cause = match name {
                    SESSION_TIMEOUT => Cause::Expired(Timeout::Session),
                    _ => Cause::CallTimeout,
                };
                let limit = limit.as_millis();
                let message = format!("{name} の {limit} ミリ秒を過ぎたため、VM を破棄した");
                return (cause, message);
            }
            Lost::Died => {
                let until = self.deadline.at.min(Instant::now() + EXIT_GRACE);
                if !poll(&mut [readable(&self.pidfd)], until) {
                    return (Cause::Died, "ワーカーが通信路を閉じた".into());
                }
                match reap(&self.pidfd) {
                    Some(End::Code(exit_status::SESSION_TIMEOUT)) => {
                        return expired(Timeout::Session);
                    }
                    Some(End::Code(exit_status::IDLE_TIMEOUT)) => return expired(Timeout::Idle),
                    // seccomp が止めた
                    Some(End::Signal(libc::SIGSYS)) => format!(
                        "ワーカーがシグナル {} で終了した (許可されていないシステムコールを呼んだ)",
                        libc::SIGSYS
                    ),
                    Some(End::Signal(signal)) => {
                        format!("ワーカーがシグナル {signal} で終了した")
                    }
                    Some(End::Code(code)) => {
                        let meaning = match code {
                            exit_status::PROTOCOL => " (.so の要求を受け付けなかった)",
                            exit_status::SETUP => " (起動の準備に失敗した)",
                            exit_status::PANIC => " (内部エラー)",
                            _ => "",
                        };
                        format!("ワーカーが終了コード {code} で終了した{meaning}")
                    }
                    None => {
                        "ワーカーが終了した (終わり方は、他のコードに回収されたため不明)".into()
                    }
                }
            }
        };
        (Cause::Died, message)
    }

    /// 送れるだけ送る。失敗しても、終わりの理由が届いていることがあるため、読む側で判断する。
    fn flush(&mut self, input: &mut Input) {
        while !self.send_failed && !self.deadline.passed() {
            if self.sent == self.outbox.len() {
                self.outbox.clear();
                self.sent = 0;
                let Some(request) = input.next() else { return };
                self.input_open = request != Request::StdinEnd;
                request
                    .encode(&mut self.outbox)
                    .expect("stdin は MAX_DATA ごとに分けてある");
            }
            let rest = &self.outbox[self.sent..];
            // SAFETY: rest は読み取れる
            let count = unsafe {
                libc::send(
                    self.socket.as_raw_fd(),
                    rest.as_ptr().cast(),
                    rest.len(),
                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                )
            };
            match usize::try_from(count) {
                Ok(count) => self.sent += count,
                Err(_) if interrupted() => {}
                Err(_) if would_block() => return,
                Err(_) => self.send_failed = true,
            }
        }
    }

    /// 届いている応答を 1 つ返す。待たない。
    fn receive(&mut self) -> Result<Option<Reply>, Lost> {
        loop {
            match self.decoder.next()? {
                Some(Reply::Failed(Failure::Engine { message })) => {
                    return Err(Lost::Engine(message));
                }
                Some(Reply::Failed(Failure::Expired { timeout })) => {
                    return Err(Lost::Expired(timeout));
                }
                Some(reply) => return Ok(Some(reply)),
                None => {}
            }
            // 届いた分の処理は量に限りがあるため、ここで確かめれば足りる
            if self.deadline.passed() {
                return Err(Lost::TimedOut);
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
            match usize::try_from(count) {
                Ok(0) => return Err(Lost::Died),
                Ok(count) => self.decoder.push(&self.buffer[..count]),
                Err(_) if interrupted() => {}
                Err(_) if would_block() => {
                    return if self.exited {
                        Err(Lost::Died)
                    } else {
                        Ok(None)
                    };
                }
                Err(_) => return Err(Lost::Died),
            }
        }
    }

    /// 送受信できるようになるか、ワーカーが終わるか、期限が来るまで待つ。
    ///
    /// 終了は通信路の切断だけに頼らない。他のスレッドが起動の途中に fork すると、その子プロセスが
    /// ワーカー側の fd を持ち続け、切断が伝わらないため。
    fn wait(&mut self) {
        let mut fds = [readable(&self.socket), readable(&self.pidfd)];
        // 送れなくなった通信路は、常に書き込める状態になる。待つと、休まずに回り続ける
        if !self.outbox.is_empty() && !self.send_failed {
            fds[0].events |= libc::POLLOUT;
        }
        poll(&mut fds, self.deadline.at);
        self.exited = fds[1].revents != 0;
    }

    /// 強制終了して回収する。[`KILL_GRACE`] までに終わらなければ、回収せずに `false` を返す。後でもう一度
    /// 呼べば回収できる。
    pub(crate) fn destroy(&mut self) -> bool {
        if self.destroyed || self.is_forked() {
            return true;
        }
        #[cfg(test)]
        crate::fault::point("destroy");
        // SAFETY: fd は開いている。もう終わっていれば ESRCH になるだけ
        unsafe {
            // SIGKILL を送れない環境でも、切断すればワーカーは自分で終わる
            libc::shutdown(self.socket.as_raw_fd(), libc::SHUT_RDWR);
            kill(&self.pidfd);
        }
        self.destroyed = poll(&mut [readable(&self.pidfd)], Instant::now() + KILL_GRACE);
        if self.destroyed {
            reap(&self.pidfd);
        }
        self.destroyed
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // 他の panic の後始末でも動く。そこからさらに panic を出すと、プロセスごと落ちる
        crate::guard(|| self.destroy());
    }
}

/// `.so` のあるディレクトリ。ワーカーとイメージの設定は、ここだけから探す。環境変数や `PATH` は使わない。
pub(crate) fn directory() -> Result<PathBuf, String> {
    #[cfg(test)]
    if let Some(dir) = crate::fault::directory() {
        return Ok(dir);
    }
    // SAFETY: info は、成功したときだけ読む。dli_fname は .so が読み込まれている間有効で、
    // このコード自身がその .so の中にある
    let library = unsafe {
        let mut info: libc::Dl_info = mem::zeroed();
        let own_address = directory as fn() -> Result<PathBuf, String> as *const c_void;
        if libc::dladdr(own_address, &mut info) == 0 || info.dli_fname.is_null() {
            return Err(".so の場所が分からない".into());
        }
        Path::new(OsStr::from_bytes(CStr::from_ptr(info.dli_fname).to_bytes()))
    };
    // 今の作業ディレクトリは、読み込んだときとは違うことがある
    if !library.is_absolute() {
        return Err(".so は絶対パスで読み込む".into());
    }
    // シンボリックリンクで読み込まれたら、リンク先の隣を探す
    let mut path = fs::canonicalize(library)
        .map_err(|e| format!(".so ({}) が見つからない: {e}", library.display()))?;
    path.pop();
    Ok(path)
}

fn socket_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    let kind = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
    // SAFETY: fds は書き込める
    if unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 今開いた fd で、他に使う者はいない
    let [ours, theirs] = fds.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
    Ok((above_worker_fds(ours)?, above_worker_fds(theirs)?))
}

/// ワーカーに渡す番号 (`WORKER_FD` と `IMAGE_FD`) より大きい番号に移す。呼び出し元が標準入出力を
/// 閉じていると、0 から 2 が割り当てられ、`echo` などが通信路に書き込む。[`launch`] が fd を並べる
/// ときにも上書きされる。
fn above_worker_fds(fd: OwnedFd) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() > LAST_FD {
        return Ok(fd);
    }
    // SAFETY: fd は開いている
    match unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, LAST_FD + 1) } {
        -1 => Err(io::Error::last_os_error()),
        // SAFETY: 今開いた fd で、他に使う者はいない
        moved => Ok(unsafe { OwnedFd::from_raw_fd(moved) }),
    }
}

/// ワーカーを起動する。引数と環境変数は渡さない。
///
/// `posix_spawn` を使う。スレッドが動いているプロセスでも、fork から exec の間に安全でない処理を
/// 挟まず、PHP のメモリが大きくても遅くならない。
fn launch(path: &Path, socket: &OwnedFd, image: &OwnedFd) -> io::Result<libc::pid_t> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let name = CString::new(FILE_NAME)?;
    let argv = [name.as_ptr().cast_mut(), ptr::null_mut()];
    let envp = [ptr::null_mut()];
    let check = |result| match result {
        0 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error)),
    };

    let mut actions = mem::MaybeUninit::uninit();
    let mut attributes = mem::MaybeUninit::uninit();
    let mut pid = 0;
    // SAFETY: actions と attributes は、初期化してから使い、最後に 1 度だけ破棄する。
    // 渡すポインタは、呼び出しの間有効
    unsafe {
        check(libc::posix_spawn_file_actions_init(actions.as_mut_ptr()))?;
        let mut actions = actions.assume_init();
        let result = check(libc::posix_spawnattr_init(attributes.as_mut_ptr())).and_then(|()| {
            let mut attributes = attributes.assume_init();
            let result = (|| {
                let null = c"/dev/null".as_ptr();
                check(libc::posix_spawn_file_actions_addopen(
                    &mut actions,
                    0,
                    null,
                    libc::O_RDWR,
                    0,
                ))?;
                for fd in [1, 2] {
                    check(libc::posix_spawn_file_actions_adddup2(&mut actions, 0, fd))?;
                }
                for (fd, target) in [(socket, WORKER_FD), (image, IMAGE_FD)] {
                    let fd = fd.as_raw_fd();
                    check(libc::posix_spawn_file_actions_adddup2(
                        &mut actions,
                        fd,
                        target,
                    ))?;
                }
                // PHP や拡張が close-on-exec なしで開いた fd (DB 接続など) を渡さない。ワーカーも自分で閉じる
                check(libc::posix_spawn_file_actions_addclosefrom_np(
                    &mut actions,
                    LAST_FD + 1,
                ))?;

                // 遮断と無視の設定は exec の後も残る。PHP の設定をワーカーに引き継がせない
                let mut signals = mem::zeroed();
                libc::sigemptyset(&mut signals);
                check(libc::posix_spawnattr_setsigmask(&mut attributes, &signals))?;
                libc::sigfillset(&mut signals);
                libc::sigdelset(&mut signals, libc::SIGKILL);
                libc::sigdelset(&mut signals, libc::SIGSTOP);
                check(libc::posix_spawnattr_setsigdefault(
                    &mut attributes,
                    &signals,
                ))?;
                // 新しいセッションで動かす。同じプロセスグループでは、端末の Ctrl-C がワーカーにも届き、
                // PHP がシグナルを処理して続ける場合でも VM を失う。PHP が終わったら、切断で終わる
                let flags = libc::POSIX_SPAWN_SETSIGMASK as libc::c_short
                    | libc::POSIX_SPAWN_SETSIGDEF as libc::c_short
                    | libc::POSIX_SPAWN_SETSID;
                check(libc::posix_spawnattr_setflags(&mut attributes, flags))?;

                check(libc::posix_spawn(
                    &mut pid,
                    path.as_ptr(),
                    &actions,
                    &attributes,
                    argv.as_ptr(),
                    envp.as_ptr(),
                ))
            })();
            libc::posix_spawnattr_destroy(&mut attributes);
            result
        });
        libc::posix_spawn_file_actions_destroy(&mut actions);
        result?;
    }
    Ok(pid)
}

/// 起動した直後の子プロセスの pidfd を開く。
///
/// `posix_spawn` と `pidfd_open` の間に、ワーカーが外から止められて回収され、しかも PID が 1 周して
/// 再利用されると、別のプロセスを指す。自分の子であることを確かめ、そうでなければ何もしない。
/// 既に回収されていたら、`ESRCH` か `ECHILD` を返す。
fn own_pidfd(pid: libc::pid_t) -> io::Result<OwnedFd> {
    match pidfd_open(pid) {
        Ok(pidfd) => {
            wait_child(&pidfd, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT)?;
            Ok(pidfd)
        }
        // PID はもう自分の子を指さないため、触れない
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Err(error),
        Err(error) => {
            // fd の上限など。ワーカーは通信路が切れると自分で終わるが、確実に止めて回収する
            // SAFETY: 起動した直後で、上に書いた偶然を除き、PID は自分の子を指す
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                // pidfd がなく poll で待てないため、短い間隔で調べる。0 は、まだ終わっていない
                let give_up = Instant::now() + KILL_GRACE;
                while libc::waitpid(pid, ptr::null_mut(), libc::WNOHANG) == 0
                    && Instant::now() < give_up
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            Err(error)
        }
    }
}

/// 必要な機能があるかを、ワーカーを起動する前に、自分のプロセスで確かめる。
fn probe_pidfd() -> io::Result<()> {
    let own = pidfd_open(std::process::id() as libc::pid_t)?;
    match wait_child(&own, libc::WEXITED | libc::WNOHANG) {
        // 自分は自分の子ではない
        Err(error) if error.raw_os_error() == Some(libc::ECHILD) => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Ok(()),
    }
}

/// close-on-exec は必ず付く。
fn pidfd_open(pid: libc::pid_t) -> io::Result<OwnedFd> {
    // SAFETY: ポインタを渡さない
    match unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } {
        -1 => Err(io::Error::last_os_error()),
        // SAFETY: 今開いた fd で、他に使う者はいない
        fd => above_worker_fds(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) }),
    }
}

/// # Safety
///
/// `pidfd` は、このプロセスが起動したワーカーを指すこと。
unsafe fn kill(pidfd: &OwnedFd) {
    let info = ptr::null::<libc::siginfo_t>();
    // SAFETY: info は NULL でよい
    unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            libc::SIGKILL,
            info,
            0,
        );
    }
}

enum End {
    Code(i32),
    Signal(i32),
}

/// 終わったワーカーを回収する。他のコードが先に回収していたら `None`。
///
/// 終わった後に呼ぶため普通は待たないが、デバッガーが付いていると待つことがあるため、`WNOHANG` を付ける。
fn reap(pidfd: &OwnedFd) -> Option<End> {
    let info = wait_child(pidfd, libc::WEXITED | libc::WNOHANG).ok()?;
    // SAFETY: 成功した waitid が埋めている。回収できなければ、全て 0 のまま
    let status = unsafe { info.si_status() };
    match info.si_code {
        0 => None,
        libc::CLD_EXITED => Some(End::Code(status)),
        _ => Some(End::Signal(status)),
    }
}

fn wait_child(pidfd: &OwnedFd, options: libc::c_int) -> io::Result<libc::siginfo_t> {
    // SAFETY: info は書き込め、全て 0 でも正しい値
    unsafe {
        let mut info = mem::zeroed();
        let id = pidfd.as_raw_fd() as libc::id_t;
        while libc::waitid(libc::P_PIDFD, id, &mut info, options) != 0 {
            if !interrupted() {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(info)
    }
}

fn readable(fd: &OwnedFd) -> libc::pollfd {
    libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }
}

/// どれかが使えるようになるまで待つ。`until` が来たら `false`。過ぎていても、1 度は確かめる。
fn poll(fds: &mut [libc::pollfd], until: Instant) -> bool {
    loop {
        // シグナルが届き続けても延びないように、毎回計算し直す。切り捨てると、最後の 1 ミリ秒を休まずに回る
        let left = until.saturating_duration_since(Instant::now());
        let left = left.as_micros().div_ceil(1000);
        let timeout = left.try_into().unwrap_or(libc::c_int::MAX);
        // SAFETY: fds は呼び出しの間有効
        let count = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if count >= 0 || !interrupted() {
            return count > 0;
        }
    }
}

fn would_block() -> bool {
    io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock
}

fn interrupted() -> bool {
    io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
}
