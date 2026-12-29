use std::time::Instant;

use sandbox_proto::{Exec, Exit, Failure, ReadFile, Reply, Request, WriteFile};

use crate::images;
use crate::request::Config;
use crate::result::{Outcome, Status};
use crate::worker::{self, Input, Lost, Worker};

/// stdout と stderr の合計の上限。`output_limit_bytes` (#17) の既定値と同じ。止まらない出力で、
/// PHP のメモリを使い切らせないため、指定できるようになるまでも固定で設ける。
const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;

/// 1 つの VM。破棄すると、ワーカーを終了させて回収する。
pub(crate) struct Session(State);

enum State {
    Open(Worker),
    /// VM はもうない。理由を持つ
    Closed(String),
}

impl Session {
    pub(crate) fn open(config: &Config) -> Result<(Self, Outcome), Outcome> {
        let start = Instant::now();
        match boot(config) {
            Ok(worker) => Ok((
                Self(State::Open(worker)),
                Outcome::ok().took(start.elapsed()),
            )),
            Err(outcome) => Err(outcome.took(start.elapsed())),
        }
    }

    #[cfg(test)]
    pub(crate) fn closed(reason: &str) -> Self {
        Self(State::Closed(reason.into()))
    }

    /// この呼び出し元が、まだ使えるか。
    pub(crate) fn is_alive(&self) -> bool {
        matches!(&self.0, State::Open(worker) if !worker.is_forked())
    }

    /// VM を破棄する。`reason` は、次からの呼び出しで返す。
    pub(crate) fn abandon(&mut self, reason: impl Into<String>) {
        self.0 = State::Closed(reason.into());
    }

    pub(crate) fn exec(&mut self, request: Exec, stdin: &[u8]) -> Outcome {
        self.call(|worker, output| run(worker, request, stdin, output))
    }

    pub(crate) fn write_file(&mut self, path: String, data: &[u8]) -> Outcome {
        self.call(|worker, _| {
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
        self.call(|worker, output| {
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

    /// 要求を 1 つ処理する。`f` は、要求を送って終端の応答までを受け取る。
    fn call(
        &mut self,
        f: impl FnOnce(&mut Worker, &mut Output) -> Result<Outcome, Stop>,
    ) -> Outcome {
        let start = Instant::now();
        let worker = match &mut self.0 {
            State::Open(worker) if worker.is_forked() => {
                return Outcome::failure(
                    Status::InvalidRequest,
                    "fork した子プロセスからは、親プロセスのセッションを使えない",
                );
            }
            State::Open(worker) => worker,
            State::Closed(reason) => {
                return Outcome::failure(Status::SessionClosed, reason.clone());
            }
        };
        // 待機中に止まっていたら、要求は始まっていない。処理中の失敗とは区別する
        if let Err(lost) = worker.check_idle() {
            let reason = worker.explain(lost);
            self.abandon(&*reason);
            return Outcome::failure(Status::SessionClosed, reason).took(start.elapsed());
        }

        let mut output = Output::default();
        let outcome = match f(worker, &mut output) {
            Ok(outcome) => {
                // 結果は確定している。この後に VM が止まっても、結果は返す
                if let Err(lost) = worker.finish_input() {
                    let reason = worker.explain(lost);
                    self.abandon(reason);
                }
                outcome.alive(self.is_alive())
            }
            Err(Stop::OutputLimit) => {
                let message = format!(
                    "stdout と stderr の合計が {OUTPUT_LIMIT} バイトを超えたため、VM を破棄した"
                );
                self.abandon(&*message);
                Outcome::failure(Status::OutputLimit, message)
            }
            Err(Stop::Lost(lost)) => {
                let reason = worker.explain(lost);
                self.abandon(&*reason);
                Outcome::failure(Status::EngineError, reason)
            }
        };
        let mut outcome = outcome.took(start.elapsed());
        (outcome.stdout, outcome.stderr) = (output.stdout, output.stderr);
        outcome
    }
}

fn boot(config: &Config) -> Result<Worker, Outcome> {
    let engine_error = |message| Outcome::failure(Status::EngineError, message);
    let dir = worker::directory().map_err(engine_error)?;
    let image = images::open(&dir, config.image.as_deref())?;
    let mut worker = Worker::spawn(&dir, image).map_err(engine_error)?;
    let request = Request::Open(config.vm.clone());
    let ready = worker
        .send(&request)
        .and_then(|()| match worker.next(&mut Input::none())? {
            Reply::Done => Ok(()),
            _ => Err(Lost::unexpected()),
        });
    match ready {
        Ok(()) => Ok(worker),
        Err(lost) => Err(engine_error(worker.explain(lost))),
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
                return Ok(match exit {
                    Exit::Code(code) => Outcome::exited(code),
                    Exit::Signal(signal) => Outcome::signaled(signal),
                });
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
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Output {
    /// 上限までを足す。入り切らなければ `false`。
    fn push(&mut self, data: &[u8], stream: fn(&mut Self) -> &mut Vec<u8>) -> bool {
        let room = OUTPUT_LIMIT - self.stdout.len() - self.stderr.len();
        let fits = data.len() <= room;
        stream(self).extend_from_slice(&data[..data.len().min(room)]);
        fits
    }
}
