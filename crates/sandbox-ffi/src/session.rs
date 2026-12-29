use std::mem;
use std::time::{Duration, Instant};

use sandbox_proto::{Exec, Exit, Failure, ReadFile, Reply, Request, WriteFile};

use crate::images;
use crate::request::{Config, ExecRequest};
use crate::result::{Outcome, Status};
use crate::worker::{self, Deadline, Input, Lost, Worker};

/// 1 つの VM。破棄すると、ワーカーを終了させて回収する。
pub(crate) struct Session {
    state: State,
    /// ファイル操作 1 回の期限
    io_timeout: Duration,
}

enum State {
    Open(Worker),
    /// VM はもうない
    Closed {
        reason: String,
        /// すぐには終わらず、まだ回収できていないワーカー。破棄するときに、もう一度回収する
        leftover: Option<Worker>,
    },
}

impl Session {
    pub(crate) fn open(config: &Config) -> Result<(Self, Outcome), Outcome> {
        let start = Instant::now();
        let deadline = Deadline::new(start, "boot_timeout_ms", config.boot_timeout);
        match boot(config, deadline) {
            Ok(worker) => Ok((
                Self {
                    state: State::Open(worker),
                    io_timeout: config.io_timeout,
                },
                Outcome::ok().took(start.elapsed()),
            )),
            Err(outcome) => Err(outcome.took(start.elapsed())),
        }
    }

    #[cfg(test)]
    pub(crate) fn closed(reason: &str) -> Self {
        Self {
            state: State::Closed {
                reason: reason.into(),
                leftover: None,
            },
            io_timeout: Duration::ZERO,
        }
    }

    /// この呼び出し元が、まだ使えるか。
    pub(crate) fn is_alive(&self) -> bool {
        matches!(&self.state, State::Open(worker) if !worker.is_forked())
    }

    /// VM を破棄する。`reason` は、次からの呼び出しで返す。
    pub(crate) fn abandon(&mut self, reason: impl Into<String>) {
        let closed = State::Closed {
            reason: reason.into(),
            leftover: None,
        };
        if let State::Open(mut worker) = mem::replace(&mut self.state, closed)
            && !worker.destroy()
            && let State::Closed { leftover, .. } = &mut self.state
        {
            *leftover = Some(worker);
        }
    }

    pub(crate) fn exec(&mut self, request: ExecRequest, stdin: &[u8]) -> Outcome {
        let ExecRequest {
            exec,
            timeout,
            output_limit,
        } = request;
        self.call("timeout_ms", timeout, |worker, output| {
            output.limit = output_limit;
            run(worker, exec, stdin, output)
        })
    }

    pub(crate) fn write_file(&mut self, path: String, data: &[u8]) -> Outcome {
        self.call("io_timeout_ms", self.io_timeout, |worker, _| {
            let size = data.len() as u64;
            worker.send(&Request::WriteFile(WriteFile { path, size }))?;
            match worker.next(&mut Input::new(data))? {
                Reply::Done => Ok(Outcome::ok()),
                Reply::Failed(Failure::File { code, message }) => {
                    Ok(Outcome::file_error(code, message))
                }
                _ => Err(Lost::unexpected().into()),
            }
        })
    }

    /// 内容は `stdout` に入れる。失敗したら、途中までの内容は返さない。
    pub(crate) fn read_file(&mut self, path: String, max_bytes: usize) -> Outcome {
        self.call("io_timeout_ms", self.io_timeout, |worker, output| {
            let limit = max_bytes as u64;
            worker.send(&Request::ReadFile(ReadFile {
                path,
                max_bytes: limit,
            }))?;
            let mut content = Vec::new();
            loop {
                match worker.next(&mut Input::none())? {
                    Reply::Stdout(data) if data.len() <= max_bytes - content.len() => {
                        content.extend_from_slice(&data);
                    }
                    Reply::Stdout(_) => {
                        let message = "max_bytes を超える内容を送ってきた";
                        return Err(Lost::Violation(message.into()).into());
                    }
                    Reply::Done => {
                        output.stdout = content;
                        return Ok(Outcome::ok());
                    }
                    Reply::Failed(Failure::File { code, message }) => {
                        return Ok(Outcome::file_error(code, message));
                    }
                    _ => return Err(Lost::unexpected().into()),
                }
            }
        })
    }

    /// 要求を 1 つ処理する。`f` は、要求を送って終端の応答までを受け取る。`limit` は、設定の `name` が決めた
    /// 期限。
    fn call(
        &mut self,
        name: &'static str,
        limit: Duration,
        f: impl FnOnce(&mut Worker, &mut Output) -> Result<Outcome, Stop>,
    ) -> Outcome {
        let start = Instant::now();
        let deadline = Deadline::new(start, name, limit);
        let worker = match &mut self.state {
            State::Open(worker) if worker.is_forked() => {
                return Outcome::failure(
                    Status::InvalidRequest,
                    "fork した子プロセスからは、親プロセスのセッションを使えない",
                );
            }
            State::Open(worker) => worker,
            State::Closed { reason, .. } => {
                return Outcome::failure(Status::SessionClosed, reason.clone());
            }
        };
        // 待機中に止まっていたら、要求は始まっていない。処理中の失敗とは区別する
        if let Err(lost) = worker.begin(deadline) {
            let status = match lost {
                Lost::TimedOut => Status::Timeout,
                _ => Status::SessionClosed,
            };
            let reason = worker.explain(lost);
            self.abandon(&*reason);
            return Outcome::failure(status, reason).took(start.elapsed());
        }

        let mut output = Output::default();
        let outcome = match f(worker, &mut output) {
            Ok(outcome) => {
                // 結果は確定している。この後に VM が止まるか期限が来ても、結果は返す
                if let Err(lost) = worker.finish_input() {
                    let reason = worker.explain(lost);
                    self.abandon(reason);
                }
                outcome.alive(self.is_alive())
            }
            Err(Stop::OutputLimit) => {
                let message = format!(
                    "stdout と stderr の合計が output_limit_bytes の {} バイトを超えたため、VM を破棄した",
                    output.limit
                );
                self.abandon(&*message);
                Outcome::failure(Status::OutputLimit, message)
            }
            Err(Stop::Lost(lost)) => {
                let outcome = failure(worker, lost);
                self.abandon(outcome.message());
                outcome
            }
        };
        let mut outcome = outcome.took(start.elapsed());
        (outcome.stdout, outcome.stderr) = (output.stdout, output.stderr);
        outcome
    }
}

/// 要求の処理中に、ワーカーを使えなくなった。
fn failure(worker: &Worker, lost: Lost) -> Outcome {
    let status = match lost {
        Lost::TimedOut => Status::Timeout,
        _ => Status::EngineError,
    };
    Outcome::failure(status, worker.explain(lost))
}

fn boot(config: &Config, deadline: Deadline) -> Result<Worker, Outcome> {
    let engine_error = |message| Outcome::failure(Status::EngineError, message);
    let dir = worker::directory().map_err(engine_error)?;
    let image = images::open(&dir, config.image.as_deref())?;
    let mut worker = Worker::spawn(&dir, image, deadline).map_err(engine_error)?;
    let request = Request::Open(config.vm.clone());
    let ready = worker
        .send(&request)
        .and_then(|()| match worker.next(&mut Input::none())? {
            Reply::Done => Ok(()),
            _ => Err(Lost::unexpected()),
        });
    match ready {
        Ok(()) => Ok(worker),
        Err(lost) => Err(failure(&worker, lost)),
    }
}

enum Stop {
    OutputLimit,
    Lost(Lost),
}

impl From<Lost> for Stop {
    fn from(lost: Lost) -> Self {
        Self::Lost(lost)
    }
}

fn run(
    worker: &mut Worker,
    request: Exec,
    stdin: &[u8],
    output: &mut Output,
) -> Result<Outcome, Stop> {
    worker.send(&Request::Exec(request))?;
    let mut input = Input::new(stdin);
    loop {
        let fits = match worker.next(&mut input)? {
            Reply::Stdout(data) => output.push(&data, |output| &mut output.stdout),
            Reply::Stderr(data) => output.push(&data, |output| &mut output.stderr),
            Reply::Exited(exit) => {
                return match exit {
                    Exit::Code(code) => Ok(Outcome::exited(code)),
                    Exit::Signal(signal @ 1..=64) => Ok(Outcome::signaled(signal)),
                    Exit::Signal(signal) => {
                        let message = format!("存在しないシグナルで終了したと伝えてきた: {signal}");
                        Err(Lost::Violation(message).into())
                    }
                };
            }
            Reply::Failed(Failure::Start { message }) => {
                return Ok(Outcome::failure(Status::StartFailed, message));
            }
            Reply::Done | Reply::Failed(_) => return Err(Lost::unexpected().into()),
        };
        if !fits {
            return Err(Stop::OutputLimit);
        }
    }
}

#[derive(Default)]
struct Output {
    /// stdout と stderr の合計の上限
    limit: usize,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Output {
    /// 上限までを足す。入り切らなければ `false`。
    fn push(&mut self, data: &[u8], stream: fn(&mut Self) -> &mut Vec<u8>) -> bool {
        let room = self.limit - self.stdout.len() - self.stderr.len();
        let fits = data.len() <= room;
        stream(self).extend_from_slice(&data[..data.len().min(room)]);
        fits
    }
}
