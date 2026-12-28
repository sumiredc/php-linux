//! 実際のカーネルの中での、コマンドの実行。

#[cfg(not(kernel_linked))]
#[test]
#[ignore = "kernel/out がない。kernel/build.sh を実行する"]
fn kernel() {}

#[cfg(kernel_linked)]
mod common;

#[cfg(kernel_linked)]
mod linked {
    use std::io::ErrorKind;
    use std::os::fd::{AsFd, AsRawFd};
    use std::thread;
    use std::time::{Duration, Instant};

    use sandbox_worker::session::{self, Command, Event, ExitStatus, InvalidCommand, Session};
    use sandbox_worker::{Exit, Halt};

    use super::common::{Machine, TIMEOUT, config};

    #[derive(Debug, PartialEq, Eq)]
    enum End {
        Exited(ExitStatus),
        StartFailed(String),
    }

    const SUCCESS: End = End::Exited(ExitStatus::Code(0));

    struct Output {
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        end: End,
    }

    impl Output {
        fn text(&self) -> (&str, &str, &End) {
            let text = |bytes| str::from_utf8(bytes).unwrap();
            (text(&self.stdout), text(&self.stderr), &self.end)
        }
    }

    fn command(args: &[&str]) -> Command {
        Command::new(args, [("LANG", "C")], "/", "root").unwrap()
    }

    fn start(machine: &Machine, command: Command) -> Session {
        Session::new(machine.connect(session::PORT), command)
    }

    /// `deadline` までに終われば、その結果を返す。
    fn drive(session: &mut Session, mut stdin: &[u8], deadline: Instant) -> Option<Output> {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let mut ended = false;
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            let mut blocked = false;
            let end = match session.poll().unwrap() {
                Some(Event::Stdout(data)) => {
                    stdout.extend(data);
                    None
                }
                Some(Event::Stderr(data)) => {
                    stderr.extend(data);
                    None
                }
                Some(Event::Exited(status)) => Some(End::Exited(status)),
                Some(Event::StartFailed(message)) => Some(End::StartFailed(message)),
                None => {
                    blocked = true;
                    None
                }
            };
            if let Some(end) = end {
                return Some(Output {
                    stdout,
                    stderr,
                    end,
                });
            }
            if !stdin.is_empty() {
                let count = session.write_stdin(stdin);
                stdin = &stdin[count..];
                blocked &= count == 0;
            }
            if stdin.is_empty() && !ended {
                session.end_stdin();
                ended = true;
            }
            if blocked {
                wait(session, left);
            }
        }
    }

    /// #9 のワーカーと同じく、fd だけで待つ。
    fn wait(session: &Session, timeout: Duration) {
        let mut fd = libc::pollfd {
            fd: session.as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd は呼び出しの間有効
        unsafe { libc::poll(&mut fd, 1, timeout.as_millis() as i32 + 1) };
    }

    fn run_command(machine: &Machine, command: Command, stdin: &[u8]) -> Output {
        let mut session = start(machine, command);
        drive(&mut session, stdin, Instant::now() + TIMEOUT)
            .unwrap_or_else(|| panic!("時間切れ:\n{}", machine.console()))
    }

    fn run(machine: &Machine, args: &[&str], stdin: &[u8]) -> Output {
        run_command(machine, command(args), stdin)
    }

    fn sh(machine: &Machine, script: &str) -> Output {
        run(machine, &["sh", "-c", script], b"")
    }

    fn binary(len: u32) -> Vec<u8> {
        (0..len)
            .map(|i| (i.wrapping_mul(0x9e37_79b1) >> 24) as u8)
            .collect()
    }

    #[test]
    fn commands_run_one_after_another_in_one_vm() {
        // コンソールを待たず、起動と同時に繋ぎ始める
        let machine = Machine::boot(config(128));
        let uname = run(&machine, &["uname", "-a"], b"");
        let (stdout, stderr, end) = uname.text();
        assert!(stdout.starts_with("Linux "), "{stdout}");
        assert!(stdout.contains("aarch64"), "{stdout}");
        assert_eq!((stderr, end), ("", &SUCCESS));

        let written = run(&machine, &["sh", "-c", "cat >/tmp/shared"], b"kept\n");
        assert_eq!(written.text(), ("", "", &SUCCESS));
        let read = run(&machine, &["cat", "/tmp/shared"], b"");
        assert_eq!(read.text(), ("kept\n", "", &SUCCESS));

        // 接続の上限 (16) よりも多く続けて実行できる
        for i in 0..20 {
            let output = sh(&machine, &format!("exit {i}"));
            assert_eq!(output.end, End::Exited(ExitStatus::Code(i)));
        }

        // 接続の答えを待たずに始められる。待つプログラムがなければエラーになる
        let connect = |port| machine.handle.connect(port).unwrap();
        let mut refused = Session::new(connect(5000), command(&["true"]));
        let error = loop {
            match refused.poll() {
                Ok(event) => assert_eq!(event, None),
                Err(error) => break error,
            }
            wait(&refused, TIMEOUT);
        };
        assert_eq!(error.kind(), ErrorKind::ConnectionRefused);

        let mut off = Session::new(connect(session::PORT), command(&["poweroff", "-f"]));
        let start = Instant::now();
        // 実行中に VM が止まると、エラーになる
        while let Ok(event) = off.poll() {
            assert!(start.elapsed() < TIMEOUT, "{event:?}");
            if event.is_none() {
                wait(&off, TIMEOUT);
            }
        }
        assert_eq!(machine.finish().exit, Exit::Halt(Halt::PowerOff));
    }

    #[test]
    fn output_streams_and_endings_are_told_apart() {
        let machine = Machine::boot(config(128));
        let output = sh(&machine, "echo out; echo err >&2; exit 3");
        let end = End::Exited(ExitStatus::Code(3));
        assert_eq!(output.text(), ("out\n", "err\n", &end));

        let output = sh(&machine, "echo before; kill -9 $$");
        let end = End::Exited(ExitStatus::Signal(9));
        assert_eq!(output.text(), ("before\n", "", &end));
        // シェルが 128 + 番号にした物は、普通の終了
        let output = sh(&machine, "sh -c 'kill -15 $$'; exit $?");
        assert_eq!(output.end, End::Exited(ExitStatus::Code(143)));

        let failed = |command| {
            let output = run_command(&machine, command, b"unread");
            assert_eq!((output.stdout, output.stderr), (vec![], vec![]));
            match output.end {
                End::StartFailed(message) => message,
                end => panic!("{end:?}"),
            }
        };
        let new = |program, cwd, user| Command::new(&[program], [("A", "b")], cwd, user).unwrap();
        assert_eq!(
            failed(new("missing", "/", "root")),
            "exec missing: No such file or directory"
        );
        assert_eq!(
            failed(new("/etc", "/", "root")),
            "exec /etc: Permission denied"
        );
        assert_eq!(
            failed(new("true", "/", "nobody-here")),
            "no user nobody-here"
        );
        assert_eq!(
            failed(new("true", "/missing", "root")),
            "chdir /missing: No such file or directory"
        );
        // 失敗の後も VM は使える
        assert_eq!(run(&machine, &["true"], b"").end, SUCCESS);
    }

    #[test]
    fn arguments_and_environment_arrive_unchanged() {
        let machine = Machine::boot(config(128));
        let values = [
            "",
            " a  b ",
            "x\ny\n",
            "'\"`$(id)\\",
            "*",
            "日本語",
            "-n",
            "=",
        ];
        let script = r#"printf '%s\0' "$@" "$FIRST" "$SECOND" "$EMPTY" "$PWD" "$(id -u)""#;
        let mut args = vec!["sh", "-c", script, "sh"];
        args.extend(values);
        let env = [("FIRST", values[1]), ("SECOND", "K=\n'v'"), ("EMPTY", "")];
        let command = Command::new(&args, env, "/tmp", "root").unwrap();
        let output = run_command(&machine, command, b"");
        let (stdout, stderr, end) = output.text();
        assert_eq!((stderr, end), ("", &SUCCESS));
        let mut expected = values.to_vec();
        expected.extend([values[1], "K=\n'v'", "", "/tmp", "0", ""]);
        assert_eq!(stdout.split('\0').collect::<Vec<_>>(), expected);

        // 上限ちょうどの OPEN
        let long = |len| {
            let args = ["sh", "-c", "echo ${#1}", "sh", &"x".repeat(len)];
            Command::new(&args, [("A", "b")], "/", "root")
        };
        let Err(InvalidCommand::TooLong { len, max }) = long(1 << 16) else {
            panic!("64 KiB の引数を受け付けた");
        };
        assert_eq!(max, (1 << 16) - 1);
        let longest = (1 << 16) - (len - max);
        assert!(long(longest + 1).is_err());
        let output = run_command(&machine, long(longest).unwrap(), b"");
        assert_eq!(output.text(), (&*format!("{longest}\n"), "", &SUCCESS));
    }

    #[test]
    fn binary_data_round_trips() {
        let machine = Machine::boot(config(128));
        let data = binary(1_500_000);
        let output = run(&machine, &["cat"], &data);
        assert_eq!(output.end, SUCCESS);
        assert!(output.stdout == data, "{} バイト", output.stdout.len());
        assert!(output.stderr.is_empty());

        // 出力が終わるまで stdin を読まないコマンドでも、互いに待って止まらない
        let script = "yes | head -c 1500000; yes e | head -c 1500000 >&2; wc -c";
        let output = run(&machine, &["sh", "-c", script], &data);
        assert_eq!(output.end, SUCCESS);
        assert!(output.stdout == [&b"y\n".repeat(750_000)[..], b"1500000\n"].concat());
        assert!(output.stderr == b"e\n".repeat(750_000));
    }

    #[test]
    fn unread_stdin_does_not_block_the_exit() {
        let machine = Machine::boot(config(128));
        let data = binary(1_500_000);
        assert_eq!(run(&machine, &["true"], &data).end, SUCCESS);
        let output = run(&machine, &["head", "-c", "5"], &data);
        assert_eq!(output.end, SUCCESS);
        assert_eq!(output.stdout, data[..5]);
        // 次のコマンドには混ざらない
        assert_eq!(run(&machine, &["cat"], b"next").text().0, "next");
    }

    #[test]
    fn unread_output_stops_the_command() {
        let machine = Machine::boot(config(128));
        let script = "head -c 3000000 /dev/zero; echo done >/tmp/done";
        let mut session = start(&machine, command(&["sh", "-c", script]));
        session.end_stdin(); // OPEN も送られる
        thread::sleep(Duration::from_millis(500));
        let blocked = sh(&machine, "test ! -e /tmp/done");
        assert_eq!(blocked.end, SUCCESS, "読まない間に書き終えた");
        let output = drive(&mut session, b"", Instant::now() + TIMEOUT).unwrap();
        assert_eq!(output.end, SUCCESS);
        assert_eq!(output.stdout.len(), 3_000_000);
    }

    #[test]
    fn background_processes_stay_without_holding_the_command() {
        let machine = Machine::boot(config(128));
        // どれも stdout と stderr を開いたまま残る
        let start_time = Instant::now();
        let output = sh(&machine, "sleep 1000 & echo $!");
        assert_eq!(output.end, SUCCESS);
        let pid = output.text().0.trim().to_owned();
        let alive = |pid: &str| sh(&machine, &format!("kill -0 {pid}")).end == SUCCESS;
        assert!(alive(&pid));

        // 出力を続けるプロセスでも終わる
        let output = sh(&machine, "yes & exit 4");
        assert_eq!(output.end, End::Exited(ExitStatus::Code(4)));
        assert!(start_time.elapsed() < TIMEOUT / 2);
        assert!(alive(&pid));

        // 少しずつ書き続けると終了状態は普通届かないが、呼ぶ側は期限でやめられ、VM も使える。
        // ホストが 50 ms 以上止まると、出力が途切れたとみなされて届くこともある
        let script = "while :; do echo; done & exit 0";
        let mut session = start(&machine, command(&["sh", "-c", script]));
        let deadline = Instant::now() + Duration::from_millis(500);
        if let Some(output) = drive(&mut session, b"", deadline) {
            assert_eq!(output.end, SUCCESS);
        }
        assert!(Instant::now() < deadline + Duration::from_secs(5));
        drop(session);
        assert!(alive(&pid));
    }
}
