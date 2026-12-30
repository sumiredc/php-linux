//! セッションの期限 (`session_timeout_ms` と `idle_timeout_ms`)。
//!
//! PHP が閉じ忘れ、通信路の切断も伝わらないときの、最後の対策。PHP にも、ゲストにも、通信路の処理にも頼らず、
//! 専用のスレッドがプロセスを終わらせる。
//!
//! このスレッドは seccomp を適用した後も動く。待つのには `Condvar` だけを使う (`thread::sleep` が使う
//! `clock_nanosleep` は許可していない)。

use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};
use std::{io, thread};

use sandbox_proto::{Failure, Message, Reply, Timeout, exit_status};

use super::terminate;

/// 起動してから `Open` が届くまでの期限。`.so` は、起動してすぐに送る
pub(super) const UNOPENED: Duration = Duration::from_secs(60);

pub(super) struct Watchdog {
    socket: Arc<OwnedFd>,
    started: Instant,
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    /// どちらも、[`Watchdog::started`] と `idle_since` からの長さ
    session: Duration,
    idle: Duration,
    /// 要求を待ち始めた時刻。処理中は `None`
    idle_since: Option<Instant>,
}

impl Watchdog {
    /// 監視を始め、スレッドが動き出すまで待つ。rlimit と seccomp の前に呼ぶ。
    ///
    /// `unopened` は、`started` から [`set`](Self::set) までの期限。
    pub(super) fn start(
        socket: Arc<OwnedFd>,
        started: Instant,
        unopened: Duration,
    ) -> io::Result<Arc<Self>> {
        let watchdog = Arc::new(Self {
            socket,
            started,
            state: Mutex::new(State {
                session: unopened,
                idle: unopened,
                idle_since: None,
            }),
            changed: Condvar::new(),
        });
        let (running, is_running) = mpsc::channel();
        let thread = watchdog.clone();
        thread::Builder::new()
            .name("deadline".into())
            .spawn(move || {
                running.send(()).expect("start が待っている");
                thread.watch()
            })?;
        is_running.recv().expect("スレッドは終わらない");
        Ok(watchdog)
    }

    /// `Open` で受け取った期限にする。
    pub(super) fn set(&self, session: Duration, idle: Duration) {
        let mut state = self.lock();
        (state.session, state.idle) = (session, idle);
        self.changed.notify_one();
    }

    /// 次の要求を待ち始める。
    pub(super) fn idle(&self) {
        self.lock().idle_since = Some(Instant::now());
        self.changed.notify_one();
    }

    /// 要求の処理か、終了の準備を始める。以後、このスレッドは通信路に書かない。
    ///
    /// 先に期限が来ていれば戻らない。このため、`idle_timeout_ms` で終わるときに、要求が始まっていることはない。
    pub(super) fn busy(&self) {
        // 起こさなくても、期限が来たときに計算し直す
        self.lock().idle_since = None;
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("panic したら、プロセスごと終わる")
    }

    fn watch(&self) -> ! {
        let mut state = self.lock();
        loop {
            let (at, timeout) = state.next(self.started);
            let left = at.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.expire(&state, timeout);
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .expect("panic したら、プロセスごと終わる")
                .0;
        }
    }

    /// `state` のロックを持ったまま終わり、[`busy`](Self::busy) を戻らせない。
    fn expire(&self, state: &State, timeout: Timeout) -> ! {
        // 処理中に書くと、他のフレームの途中に混ざる
        if state.idle_since.is_some() {
            let mut frame = Vec::new();
            Reply::Failed(Failure::Expired { timeout })
                .encode(&mut frame)
                .expect("短い");
            // 届かなくても、終了コードで分かる
            // SAFETY: frame は読み取れる
            unsafe {
                libc::send(
                    self.socket.as_raw_fd(),
                    frame.as_ptr().cast(),
                    frame.len(),
                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                );
            }
        }
        terminate(match timeout {
            Timeout::Session => exit_status::SESSION_TIMEOUT,
            Timeout::Idle => exit_status::IDLE_TIMEOUT,
        })
    }
}

impl State {
    /// 次に来る期限。
    fn next(&self, started: Instant) -> (Instant, Timeout) {
        let session = started + self.session;
        match self.idle_since.map(|since| since + self.idle) {
            Some(idle) if idle < session => (idle, Timeout::Idle),
            _ => (session, Timeout::Session),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_earlier_deadline_comes_next() {
        let started = Instant::now();
        let after = |seconds| started + Duration::from_secs(seconds);
        let next = |idle_since| {
            let state = State {
                session: Duration::from_secs(10),
                idle: Duration::from_secs(3),
                idle_since,
            };
            state.next(started)
        };
        assert_eq!(next(None), (after(10), Timeout::Session));
        assert_eq!(next(Some(after(1))), (after(4), Timeout::Idle));
        assert_eq!(next(Some(after(7))), (after(10), Timeout::Session));
        assert_eq!(next(Some(after(9))), (after(10), Timeout::Session));
    }
}
