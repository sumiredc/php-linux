//! 実行ファイルを起動し、`.so` の代わりに socketpair 越しに操作する。

#[cfg(not(kernel_linked))]
#[test]
#[ignore = "kernel/out がない。kernel/build.sh を実行する"]
fn worker() {}

#[cfg(kernel_linked)]
mod linked {
    use std::collections::BTreeMap;
    use std::fs::{self, File};
    use std::io::{self, Read, Write};
    use std::net::Shutdown;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::net::{UnixDatagram, UnixStream};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use sandbox_proto::{
        Decoder, Exec, Exit, Failure, FileErrorCode, IMAGE_FD, MAX_DATA, Message, Open, ReadFile,
        Reply, Request, WORKER_FD, WriteFile, exit_status, preamble,
    };

    /// 止まったときに、CI の期限を待たずに失敗させる
    const TIMEOUT: Duration = Duration::from_secs(60);
    /// 切断から終了までの上限。他のテストと同時に動くため、余裕を見る
    const PROMPT: Duration = Duration::from_secs(3);
    /// これだけの間進まなければ、詰まったとみなす
    const SETTLED: Duration = Duration::from_millis(300);

    fn alpine() -> File {
        File::open(alpine_path())
            .expect("images/out/alpine.erofs がない。images/fetch.sh を実行する")
    }

    fn alpine_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../images/out/alpine.erofs")
    }

    fn spawn(socket: Option<OwnedFd>, image: Option<OwnedFd>) -> Child {
        // 並べ替えるときに上書きしないように、先に大きい番号に移す
        let fds = [(socket, WORKER_FD), (image, IMAGE_FD)].map(|(fd, target)| {
            let moved = fd.map(|fd| {
                // SAFETY: fd は開いている。できた fd は、他に持つ者がいない
                unsafe {
                    let moved = libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10);
                    assert!(moved >= 10);
                    OwnedFd::from_raw_fd(moved)
                }
            });
            (moved, target)
        });
        let mut command = Command::new(env!("CARGO_BIN_EXE_php-linux-worker"));
        command
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: fork の後で、非同期シグナル安全な関数だけを呼ぶ
        unsafe {
            command.pre_exec(move || {
                for (fd, target) in &fds {
                    let result = match fd {
                        Some(fd) => libc::dup2(fd.as_raw_fd(), *target),
                        // close だと、exec の失敗を伝えるための std の fd を閉じることがある
                        None => libc::fcntl(*target, libc::F_SETFD, libc::FD_CLOEXEC).max(0),
                    };
                    if result < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                // ワーカーが自分で空に戻すことを、全てのテストで前提にする
                let mut mask = std::mem::zeroed();
                libc::sigemptyset(&mut mask);
                libc::sigaddset(&mut mask, libc::SIGSEGV);
                libc::sigprocmask(libc::SIG_SETMASK, &mask, std::ptr::null_mut());
                Ok(())
            });
        }
        command.spawn().unwrap()
    }

    struct Worker {
        child: Child,
        socket: UnixStream,
        replies: Decoder<Reply>,
    }

    struct Output {
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        end: Reply,
    }

    impl Output {
        fn text(&self) -> (&str, &str, &Reply) {
            let text = |bytes| str::from_utf8(bytes).unwrap();
            (text(&self.stdout), text(&self.stderr), &self.end)
        }
    }

    const SUCCESS: Reply = Reply::Exited(Exit::Code(0));

    fn open(memory_limit_mb: u32) -> Request {
        Request::Open(Open { memory_limit_mb })
    }

    fn request(args: &[&str]) -> Exec {
        Exec {
            command: args.iter().map(|arg| (*arg).to_owned()).collect(),
            env: BTreeMap::new(),
            cwd: "/work".into(),
            user: "user".into(),
        }
    }

    fn sh(script: &str) -> Exec {
        request(&["sh", "-c", script])
    }

    fn root_sh(script: &str) -> Exec {
        Exec {
            user: "root".into(),
            ..sh(script)
        }
    }

    fn send(mut socket: &UnixStream, request: &Request) -> io::Result<()> {
        let mut bytes = Vec::new();
        request.encode(&mut bytes).unwrap();
        socket.write_all(&bytes)
    }

    fn send_stdin(socket: &UnixStream, stdin: &[u8]) -> io::Result<()> {
        for chunk in stdin.chunks(MAX_DATA) {
            send(socket, &Request::Stdin(chunk.to_vec()))?;
        }
        send(socket, &Request::StdinEnd)
    }

    fn binary(len: u32) -> Vec<u8> {
        (0..len)
            .map(|i| (i.wrapping_mul(0x9e37_79b1) >> 24) as u8)
            .collect()
    }

    impl Worker {
        /// 起動だけする。まだ何も送らない。
        fn silent() -> Self {
            Self::with_image(alpine().into())
        }

        fn with_image(image: OwnedFd) -> Self {
            let (socket, theirs) = UnixStream::pair().unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            socket.set_write_timeout(Some(TIMEOUT)).unwrap();
            Self {
                child: spawn(Some(theirs.into()), Some(image)),
                socket,
                replies: Decoder::new(),
            }
        }

        fn greeted() -> Self {
            let worker = Self::silent();
            (&worker.socket).write_all(&preamble()).unwrap();
            worker
        }

        fn opened() -> Self {
            let mut worker = Self::greeted();
            worker.send(&open(128));
            assert_eq!(worker.reply(), Some(Reply::Done));
            worker
        }

        fn send(&self, request: &Request) {
            send(&self.socket, request).unwrap();
        }

        /// ワーカーが閉じたら `None`。
        fn reply(&mut self) -> Option<Reply> {
            self.reply_in_steps(MAX_DATA, Duration::ZERO)
        }

        fn reply_in_steps(&mut self, size: usize, pause: Duration) -> Option<Reply> {
            let mut buffer = vec![0; size];
            loop {
                if let Some(reply) = self.replies.next().unwrap() {
                    return Some(reply);
                }
                match self.socket.read(&mut buffer) {
                    Ok(0) => {
                        self.replies.finish().unwrap();
                        return None;
                    }
                    Ok(count) => self.replies.push(&buffer[..count]),
                    // ワーカーが読まずに残した物があると、EOF の代わりにこうなる
                    Err(error) if error.kind() == io::ErrorKind::ConnectionReset => return None,
                    Err(error) => panic!("{error}"),
                }
                thread::sleep(pause);
            }
        }

        fn exec(&mut self, request: Exec, stdin: &[u8]) -> Output {
            self.exec_in_steps(request, stdin, MAX_DATA, Duration::ZERO)
        }

        /// 読み取りの量と間隔を指定して実行する。stdin は同時に別のスレッドから送る。
        fn exec_in_steps(
            &mut self,
            request: Exec,
            stdin: &[u8],
            size: usize,
            pause: Duration,
        ) -> Output {
            self.send(&Request::Exec(request));
            let socket = self.socket.try_clone().unwrap();
            thread::scope(|scope| {
                // VM が止まると途中で失敗する。結果は応答で確かめる
                scope.spawn(move || {
                    let _ = send_stdin(&socket, stdin);
                });
                let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
                loop {
                    match self.reply_in_steps(size, pause).expect("終端の前に切れた") {
                        Reply::Stdout(data) => stdout.extend(data),
                        Reply::Stderr(data) => stderr.extend(data),
                        end => {
                            return Output {
                                stdout,
                                stderr,
                                end,
                            };
                        }
                    }
                }
            })
        }

        fn run(&mut self, script: &str) -> Output {
            self.exec(sh(script), b"")
        }

        fn root_run(&mut self, script: &str) -> Output {
            self.exec(root_sh(script), b"")
        }

        /// 最後の応答が `Failure::Engine` であることを確かめ、文言を返す。
        fn engine_failure(&mut self) -> String {
            loop {
                match self.reply() {
                    Some(Reply::Stdout(_) | Reply::Stderr(_)) => {}
                    Some(reply) => {
                        assert_eq!(self.reply(), None, "{reply:?} の後");
                        return engine_message(reply);
                    }
                    None => panic!("理由を送らずに終わった"),
                }
            }
        }

        /// スレッドごとの、`/proc/<pid>/task/<tid>/` にあるファイルの中身
        fn threads(&self, file: &str) -> Vec<String> {
            fs::read_dir(format!("/proc/{}/task", self.child.id()))
                .unwrap()
                .map(|task| fs::read_to_string(task.unwrap().path().join(file)).unwrap())
                .collect()
        }

        /// 通信路のスレッドが使った CPU 時間 (utime + stime)
        fn control_cpu(&self) -> Duration {
            let stats = self.threads("stat");
            let stat = stats.iter().find_map(|stat| stat.split_once("(control) "));
            // 名前の次が 3 番目の項目
            let fields: Vec<_> = stat.unwrap().1.split(' ').collect();
            let ticks: u64 = [14, 15]
                .map(|n| fields[n - 3].parse::<u64>().unwrap())
                .iter()
                .sum();
            // SAFETY: 引数に条件はない
            let per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
            Duration::from_millis(ticks * 1000 / per_second as u64)
        }

        /// ワーカーの出力を読まず、詰まって増えなくなるまで待つ。
        fn wait_for_blocked_output(&self) {
            let mut last = 0;
            let mut since = Instant::now();
            while last == 0 || since.elapsed() < SETTLED {
                assert!(since.elapsed() < TIMEOUT);
                let mut queued = 0;
                // SAFETY: queued は書き込める
                let result =
                    unsafe { libc::ioctl(self.socket.as_raw_fd(), libc::FIONREAD, &mut queued) };
                assert_eq!(result, 0);
                if queued != last {
                    (last, since) = (queued, Instant::now());
                }
                thread::sleep(Duration::from_millis(10));
            }
        }

        /// どこにも入らなくなるまで stdin を送る。
        fn fill_stdin(&self) {
            let mut bytes = Vec::new();
            let stdin = Request::Stdin(vec![0; MAX_DATA]);
            for _ in 0..64 {
                stdin.encode(&mut bytes).unwrap();
            }
            self.socket.set_nonblocking(true).unwrap();
            let mut sent = 0;
            let mut since = Instant::now();
            while since.elapsed() < SETTLED {
                match (&self.socket).write(&bytes[sent..]) {
                    Ok(count) => {
                        assert!(count > 0, "全て送れてしまった");
                        sent += count;
                        since = Instant::now();
                    }
                    Err(error) => {
                        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                        thread::sleep(Duration::from_millis(10));
                    }
                }
            }
        }

        /// 終了を待ち、終了コードと、かかった時間を返す。stdout と stderr には何も出ないこと。
        fn wait(&mut self, limit: Duration) -> (i32, Duration) {
            let start = Instant::now();
            let status = loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    break status;
                }
                assert!(start.elapsed() < limit, "ワーカーが {limit:?} で終わらない");
                thread::sleep(Duration::from_millis(1));
            };
            let elapsed = start.elapsed();
            let (stdout, stderr) = output(&mut self.child);
            assert_eq!((stdout.as_str(), stderr.as_str()), ("", ""));
            let code = status.code();
            (code.unwrap_or_else(|| panic!("{status}")), elapsed)
        }

        #[track_caller]
        fn expect_exit(mut self, code: i32) {
            assert_eq!(self.wait(PROMPT).0, code);
        }

        fn close(self) {
            self.socket.shutdown(Shutdown::Both).unwrap();
            self.expect_exit(exit_status::CLOSED);
        }
    }

    impl Drop for Worker {
        fn drop(&mut self) {
            // 失敗したテストの後にも残さない
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn output(child: &mut Child) -> (String, String) {
        let (mut stdout, mut stderr) = (String::new(), String::new());
        let (out, err) = (child.stdout.as_mut(), child.stderr.as_mut());
        out.unwrap().read_to_string(&mut stdout).unwrap();
        err.unwrap().read_to_string(&mut stderr).unwrap();
        (stdout, stderr)
    }

    fn engine_message(reply: Reply) -> String {
        match reply {
            Reply::Failed(Failure::Engine { message }) => {
                assert!(message.len() < 32 * 1024, "{} バイト", message.len());
                assert!(!message.contains(['\x1b', '\r', '\0']), "{message:?}");
                message
            }
            reply => panic!("{reply:?}"),
        }
    }

    fn start_message(output: Output) -> String {
        assert_eq!((output.stdout, output.stderr), (vec![], vec![]));
        match output.end {
            Reply::Failed(Failure::Start { message }) => message,
            end => panic!("{end:?}"),
        }
    }

    #[test]
    fn runs_commands_until_closed() {
        let start = Instant::now();
        let mut worker = Worker::opened();
        let ready = start.elapsed();
        // eprintln! と違い、成功しても表示される
        writeln!(
            io::stderr(),
            "プロセスの起動から Open の完了まで: {ready:?}"
        )
        .unwrap();

        let output = worker.run("uname -m; echo err >&2; exit 3");
        let end = Reply::Exited(Exit::Code(3));
        assert_eq!(output.text(), ("aarch64\n", "err\n", &end));
        let output = worker.run("kill -9 $$");
        assert_eq!(output.end, Reply::Exited(Exit::Signal(9)));

        // VM は同じで、stdin は混ざらない
        let output = worker.exec(sh("cat >/tmp/shared"), b"kept");
        assert_eq!(output.end, SUCCESS);
        let output = worker.exec(request(&["cat", "/tmp/shared", "-"]), b"+next");
        assert_eq!(output.text(), ("kept+next", "", &SUCCESS));

        let mut custom = sh(r#"echo "$A|$PWD|$(id -u)""#);
        custom.env.insert("A".into(), "b c".into());
        custom.cwd = "/tmp".into();
        assert_eq!(worker.exec(custom, b"").text().0, "b c|/tmp|1000\n");
        worker.close();
    }

    #[test]
    fn an_unusable_image_is_reported_without_a_shell() {
        let mut damaged = fs::read(alpine_path()).unwrap();
        damaged[4096..].fill(0xff);
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("damaged.erofs");
        fs::write(&path, damaged).unwrap();
        for (image, expected) in [
            (File::open("/dev/null").unwrap(), "通常のファイルではない"),
            (File::open(&path).unwrap(), "基本シェルで起動した"),
        ] {
            let mut worker = Worker::with_image(image.into());
            (&worker.socket).write_all(&preamble()).unwrap();
            worker.send(&open(128));
            // Done は届かない
            let message = engine_message(worker.reply().unwrap());
            assert!(message.contains(expected), "{message}");
            assert_eq!(worker.reply(), None);
            worker.expect_exit(exit_status::ENGINE);
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn large_binary_data_survives_a_slow_reader() {
        let mut worker = Worker::opened();
        let data = binary(1_500_000);
        let pause = Duration::from_micros(500);
        let output = worker.exec_in_steps(request(&["cat"]), &data, 3000, pause);
        assert_eq!(output.end, SUCCESS);
        assert!(output.stdout == data, "{} バイト", output.stdout.len());
        assert!(output.stderr.is_empty());

        // 出力が終わるまで stdin を読まないコマンド
        let script = "yes | head -c 1000000; yes e | head -c 1000000 >&2; wc -c";
        let output = worker.exec(sh(script), &data);
        assert_eq!(output.end, SUCCESS);
        assert!(output.stdout == [&b"y\n".repeat(500_000)[..], b"1500000\n"].concat());
        assert!(output.stderr == b"e\n".repeat(500_000));
        worker.close();
    }

    #[test]
    fn unread_stdin_is_discarded() {
        let mut worker = Worker::opened();
        let data = binary(1_500_000);
        let output = worker.exec(request(&["head", "-c", "5"]), &data);
        assert_eq!((&output.stdout[..], &output.end), (&data[..5], &SUCCESS));
        let output = worker.exec(request(&["cat"]), b"next");
        assert_eq!(output.text(), ("next", "", &SUCCESS));
        worker.close();
    }

    #[test]
    fn frames_that_arrive_together_are_all_handled() {
        let mut worker = Worker::opened();
        worker.send(&Request::Exec(request(&["cat"])));
        worker.send(&Request::Stdin(b"x".to_vec()));
        assert_eq!(worker.reply(), Some(Reply::Stdout(b"x".to_vec())));
        // ゲストからは何も届かない状態にする
        thread::sleep(Duration::from_millis(100));
        let mut bytes = Vec::new();
        for request in [Request::Stdin(vec![]), Request::StdinEnd] {
            request.encode(&mut bytes).unwrap();
        }
        (&worker.socket).write_all(&bytes).unwrap();
        assert_eq!(worker.reply(), Some(SUCCESS));
        worker.close();
    }

    #[test]
    fn a_command_that_cannot_start_keeps_the_vm() {
        let mut worker = Worker::opened();
        let data = binary(1_000_000);
        let mut fail = |request| start_message(worker.exec(request, &data));
        let message = fail(request(&["missing"]));
        assert_eq!(message, "exec missing: No such file or directory");
        let mut nobody = request(&["true"]);
        nobody.user = "nobody-here".into();
        assert_eq!(fail(nobody), "no user nobody-here");
        assert!(fail(request(&["echo", "a\0b"])).contains("NUL"));
        assert!(fail(request(&["echo", &"x".repeat(1 << 16)])).contains("65535"));
        assert!(!fail(request(&[])).is_empty());
        assert_eq!(worker.run("echo ok").text(), ("ok\n", "", &SUCCESS));
        worker.close();
    }

    fn blocked_output() -> Worker {
        let worker = Worker::opened();
        worker.send(&Request::Exec(request(&["yes"])));
        worker.wait_for_blocked_output();
        worker
    }

    fn blocked_stdin() -> Worker {
        let worker = Worker::opened();
        worker.send(&Request::Exec(request(&["sleep", "1000"])));
        worker.fill_stdin();
        worker
    }

    #[test]
    fn waiting_does_not_use_the_cpu() {
        const WINDOW: Duration = Duration::from_millis(500);
        for (name, worker) in [
            ("待機中", Worker::opened()),
            ("出力が詰まっている", blocked_output()),
            ("stdin が詰まっている", blocked_stdin()),
        ] {
            // 遅い環境では落ち着くまでに時間がかかる。空回りしていれば、何度測っても減らない
            let measure = || {
                let before = worker.control_cpu();
                thread::sleep(WINDOW);
                worker.control_cpu() - before
            };
            let limit = WINDOW / 25;
            let used: Vec<_> = (0..10)
                .map_while(|_| Some(measure()).filter(|used| *used > limit))
                .collect();
            assert!(used.len() < 10, "{name}: {WINDOW:?} ごとに {used:?}");
        }
    }

    #[test]
    fn inherited_signal_mask_is_cleared() {
        // spawn が SIGSEGV を止めている。止まったままだと、ゲストの trap で異常終了する
        let worker = Worker::opened();
        let threads = worker.threads("status");
        assert_eq!(threads.len(), 2);
        for status in threads {
            let mask = status.lines().find_map(|l| l.strip_prefix("SigBlk:"));
            let mask = u64::from_str_radix(mask.unwrap().trim(), 16).unwrap();
            assert_eq!(mask, 0, "{status}");
        }
        worker.close();
    }

    #[test]
    fn disconnection_ends_the_worker_in_every_state() {
        let running = |script: &str, wait_ms| {
            let worker = Worker::opened();
            worker.send(&Request::Exec(sh(script)));
            thread::sleep(Duration::from_millis(wait_ms));
            worker
        };
        type Start<'a> = &'a (dyn Fn() -> Worker + Sync);
        let states: [(&str, Start); 10] = [
            ("何も送っていない", &Worker::silent),
            ("Open の前", &Worker::greeted),
            ("イメージの確認中", &|| {
                let worker = Worker::greeted();
                worker.send(&open(128));
                // ゲストのサービスが動き始めた頃
                thread::sleep(Duration::from_millis(80));
                worker
            }),
            ("起動中", &|| {
                let worker = Worker::greeted();
                worker.send(&open(128));
                // VM を動かし始めた所
                thread::sleep(Duration::from_millis(15));
                worker
            }),
            ("待機中", &|| {
                let worker = Worker::opened();
                thread::sleep(Duration::from_millis(100));
                worker
            }),
            ("実行中", &|| running("sleep 1000", 100)),
            ("計算中", &|| running("while :; do :; done", 200)),
            ("出力が詰まっている", &blocked_output),
            ("stdin が詰まっている", &blocked_stdin),
            ("残りの stdin を待っている", &|| {
                let mut worker = running("exit 0", 0);
                assert_eq!(worker.reply(), Some(SUCCESS));
                worker
            }),
        ];
        thread::scope(|scope| {
            for (name, start) in states {
                scope.spawn(move || {
                    // fd を持ち続ける者がいても、shutdown なら伝わる
                    let shutdown = [Shutdown::Both, Shutdown::Write].map(|how| {
                        let mut worker = start();
                        let _other = worker.socket.try_clone().unwrap();
                        worker.socket.shutdown(how).unwrap();
                        worker.wait(PROMPT)
                    });
                    let mut worker = start();
                    let (unused, _) = UnixStream::pair().unwrap();
                    drop(std::mem::replace(&mut worker.socket, unused));
                    let results = [shutdown[0], shutdown[1], worker.wait(PROMPT)];

                    assert_eq!(results.map(|(code, _)| code), [0; 3], "{name}");
                    let times = results.map(|(_, elapsed)| elapsed);
                    writeln!(io::stderr(), "切断 ({name}): {times:?}").unwrap();
                });
            }
        });
    }

    #[test]
    fn the_end_of_the_vm_is_reported() {
        // 実行中。出力が届いてから止めさせる
        let mut worker = Worker::opened();
        let script =
            r"echo before; read _; printf '\033[31mfrom-the-guest\r\n' >/dev/console; poweroff -f";
        worker.send(&Request::Exec(root_sh(script)));
        assert_eq!(worker.reply(), Some(Reply::Stdout(b"before\n".to_vec())));
        worker.send(&Request::Stdin(b"\n".to_vec()));
        let message = worker.engine_failure();
        assert!(message.starts_with("ゲストが電源を切った\n"), "{message}");
        assert!(message.contains("[31mfrom-the-guest\n"), "{message}");
        worker.expect_exit(exit_status::ENGINE);

        // 待機中。何も要求していなくても届く
        let mut worker = Worker::opened();
        assert_eq!(worker.root_run("(sleep 0.3; reboot -f) &").end, SUCCESS);
        let message = worker.engine_failure();
        assert!(message.contains("再起動"), "{message}");
        worker.expect_exit(exit_status::ENGINE);
    }

    #[test]
    fn an_orderly_shutdown_is_reported_as_the_end_of_the_vm() {
        // VM より先にサービスが止まり、実行中の接続が切れる
        for (command, reason) in [("poweroff", "電源を切った"), ("reboot", "再起動")] {
            let mut worker = Worker::opened();
            let message = engine_message(worker.root_run(&format!("{command}; sleep 1000")).end);
            assert!(message.contains(reason), "{message}");
            worker.expect_exit(exit_status::ENGINE);
        }
        // サービスだけが止まったら、いつまでも待たない
        let mut worker = Worker::opened();
        let message = engine_message(worker.root_run("kill -9 $PPID; sleep 1000").end);
        assert!(message.contains("通信に失敗した"), "{message}");
        worker.expect_exit(exit_status::ENGINE);
    }

    #[test]
    fn kernel_panic_is_reported() {
        let mut worker = Worker::opened();
        let output = worker.root_run("echo c >/proc/sysrq-trigger");
        let message = engine_message(output.end);
        assert!(message.starts_with("カーネルパニック: "), "{message}");
        assert!(message.contains("sysrq"), "{message}");
        worker.expect_exit(exit_status::ENGINE);

        let mut worker = Worker::opened();
        let script = "(sleep 0.3; echo c >/proc/sysrq-trigger) &";
        assert_eq!(worker.root_run(script).end, SUCCESS);
        let message = worker.engine_failure();
        assert!(message.starts_with("カーネルパニック: "), "{message}");
        worker.expect_exit(exit_status::ENGINE);
    }

    #[test]
    fn a_peer_that_does_not_read_cannot_keep_a_dead_vm() {
        let mut worker = Worker::opened();
        // 出力が詰まり、進まなくなってから止める
        let script = "
            while :; do head -c 10000 /dev/zero; echo >>/tmp/n; done &
            while sleep 0.5; new=$(wc -c </tmp/n); [ \"$new\" != \"$old\" ]; do old=$new; done
            poweroff -f";
        worker.send(&Request::Exec(root_sh(script)));
        let (status, elapsed) = worker.wait(TIMEOUT);
        assert_eq!(status, exit_status::ENGINE);
        assert!(elapsed > Duration::from_secs(5), "{elapsed:?}");
    }

    #[test]
    fn incompatible_peers_are_refused() {
        let mut other_version = preamble();
        other_version[4] += 1;
        let cases: [&[u8]; 3] = [&other_version, b"GET / HTTP/1.1\r\n\r\n", &[0xff; 100_000]];
        for bytes in cases {
            let mut worker = Worker::silent();
            // 途中で閉じられることもある
            let _ = (&worker.socket).write_all(bytes);
            // 版は伝わるが、フレームは届かない
            let mut received = Vec::new();
            if let Err(error) = worker.socket.read_to_end(&mut received) {
                assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
            }
            assert_eq!(received, preamble());
            worker.expect_exit(exit_status::PROTOCOL);
        }
    }

    #[test]
    fn protocol_violations_end_the_worker() {
        let refused = |mut worker: Worker, expected: &str| {
            let message = worker.engine_failure();
            assert!(message.contains(expected), "{message}");
            worker.expect_exit(exit_status::PROTOCOL);
        };
        for memory_mb in [0, 63, 2049, u32::MAX] {
            let worker = Worker::greeted();
            worker.send(&open(memory_mb));
            refused(worker, "memory_limit_mb");
        }
        for bytes in [&[0x7f, 0, 0, 0, 0][..], &[1, 0xff, 0xff, 0xff, 0xff]] {
            let worker = Worker::greeted();
            (&worker.socket).write_all(bytes).unwrap();
            refused(worker, "プロトコル違反");
        }

        let order = "順序";
        let worker = Worker::greeted();
        worker.send(&Request::Exec(sh("true")));
        refused(worker, order);
        // 起動の完了を待たない
        let worker = Worker::greeted();
        worker.send(&open(128));
        worker.send(&Request::Exec(sh("true")));
        refused(worker, order);
        for request in [open(128), Request::StdinEnd, Request::Stdin(vec![1])] {
            let worker = Worker::opened();
            worker.send(&request);
            refused(worker, order);
        }
        // stdin の終わりの後と、実行中
        let worker = Worker::opened();
        worker.send(&Request::Exec(sh("sleep 1000")));
        worker.send(&Request::StdinEnd);
        worker.send(&Request::StdinEnd);
        refused(worker, order);
        let worker = Worker::opened();
        worker.send(&Request::Exec(sh("sleep 1000")));
        worker.send(&Request::Exec(sh("true")));
        refused(worker, order);

        // 内容が、伝えた大きさと違う
        for data in [&b"1"[..], b"123"] {
            let worker = Worker::opened();
            worker.send(&write_file("/tmp/a", 2));
            send_stdin(&worker.socket, data).unwrap();
            refused(worker, "size");
        }
        let worker = Worker::opened();
        worker.send(&read_file("/tmp/a\0", 1));
        refused(worker, "NUL");
        // ReadFile には stdin がない
        let worker = Worker::opened();
        worker.send(&read_file("/etc/passwd", 100_000));
        worker.send(&Request::StdinEnd);
        refused(worker, order);
    }

    fn write_file(path: &str, size: u64) -> Request {
        let path = path.into();
        Request::WriteFile(WriteFile { path, size })
    }

    fn read_file(path: &str, max_bytes: u64) -> Request {
        let path = path.into();
        Request::ReadFile(ReadFile { path, max_bytes })
    }

    #[test]
    fn files_are_written_and_read() {
        let mut worker = Worker::opened();
        let data = binary(1_500_000);
        let size = data.len() as u64;
        worker.send(&write_file("/work/a/f", size));
        send_stdin(&worker.socket, &data).unwrap();
        assert_eq!(worker.reply(), Some(Reply::Done));

        worker.send(&read_file("/work/a/f", size));
        let mut content = Vec::new();
        let pause = Duration::from_micros(500);
        let end = loop {
            match worker.reply_in_steps(3000, pause).unwrap() {
                Reply::Stdout(data) => content.extend(data),
                end => break end,
            }
        };
        assert_eq!(end, Reply::Done);
        assert!(content == data, "{} バイト", content.len());

        let mut fail = |request, stdin: Option<&[u8]>| {
            worker.send(&request);
            if let Some(stdin) = stdin {
                send_stdin(&worker.socket, stdin).unwrap();
            }
            match worker.reply() {
                Some(Reply::Failed(Failure::File { code, .. })) => code,
                reply => panic!("{reply:?}"),
            }
        };
        // 使わなかった内容は、次の要求に混ざらない
        let code = fail(write_file("/etc/f", size), Some(&data));
        assert_eq!(code, FileErrorCode::PermissionDenied);
        let code = fail(read_file("/work/a/f", size - 1), None);
        assert_eq!(code, FileErrorCode::TooLarge);
        assert_eq!(worker.run("wc -c <a/f").text().0, "1500000\n");
        worker.close();
    }

    #[test]
    fn the_smallest_and_the_largest_memory_are_accepted() {
        for memory_mb in [64, 2048] {
            let mut worker = Worker::greeted();
            worker.send(&open(memory_mb));
            assert_eq!(worker.reply(), Some(Reply::Done));
            let output = worker.run("awk '/MemTotal/ { print int($2 / 1024) }' /proc/meminfo");
            let total: u32 = output.text().0.trim().parse().unwrap();
            assert!(total <= memory_mb && total > memory_mb / 2, "{total}");
            worker.close();
        }
    }

    #[test]
    fn a_wrong_file_descriptor_is_a_setup_error() {
        let datagram = UnixDatagram::pair().unwrap().0;
        let file = File::open("/dev/null").unwrap();
        let writable = File::options()
            .read(true)
            .write(true)
            .open("/dev/null")
            .unwrap();
        let socket = || Some(UnixStream::pair().unwrap().0.into());
        for (socket, image, expected) in [
            (None, Some(alpine().into()), "fd 3"),
            (Some(datagram.into()), Some(alpine().into()), "fd 3"),
            (Some(file.into()), Some(alpine().into()), "fd 3"),
            // イメージなしでは、基本シェルでも起動しない
            (socket(), None, "fd 4"),
            (socket(), Some(writable.into()), "fd 4"),
        ] {
            let mut child = spawn(socket, image);
            let status = child.wait().unwrap();
            assert_eq!(status.code(), Some(exit_status::SETUP));
            let (stdout, stderr) = output(&mut child);
            assert_eq!(stdout, "");
            assert!(stderr.contains(expected), "{stderr}");
        }
    }
}
