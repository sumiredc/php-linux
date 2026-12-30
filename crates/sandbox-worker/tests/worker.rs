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
    use std::panic;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use sandbox_proto::{
        Decoder, Exec, Exit, Failure, FileErrorCode, IMAGE_FD, MAX_DATA, Message, Open, ReadFile,
        Reply, Request, Timeout, WORKER_FD, WriteFile, exit_status, preamble,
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
        spawn_with(socket, image, |_| ())
    }

    /// `change` で、起動の仕方を変える。
    fn spawn_with(
        socket: Option<OwnedFd>,
        image: Option<OwnedFd>,
        change: impl FnOnce(&mut Command),
    ) -> Child {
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
        change(&mut command);
        command.spawn().unwrap()
    }

    /// ワーカーに、`errno` を返すシステムコールを 1 つ作る。`arg` 番目の引数の下位 32 ビットが
    /// `value` と等しいか (`equal`) で絞る。
    fn deny(
        command: &mut Command,
        number: libc::c_long,
        (arg, value, equal): (u32, u32, bool),
        errno: i32,
    ) {
        let op = |code: u32, jt, jf, k| libc::sock_filter {
            code: code as u16,
            jt,
            jf,
            k,
        };
        let load = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
        let jump_if = libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K;
        let give = libc::BPF_RET | libc::BPF_K;
        let (yes, no) = if equal { (0, 1) } else { (1, 0) };
        // seccomp_data は、番号 u32、CPU u32、命令の位置 u64、引数 u64 が 6 つ
        let filter = [
            op(load, 0, 0, 0),
            op(jump_if, 0, 3, number as u32),
            op(load, 0, 0, 16 + 8 * arg),
            op(jump_if, yes, no, value),
            op(give, 0, 0, libc::SECCOMP_RET_ERRNO | errno as u32),
            op(give, 0, 0, libc::SECCOMP_RET_ALLOW),
        ];
        // SAFETY: fork の後で、prctl だけを呼ぶ。filter はその間有効
        unsafe {
            command.pre_exec(move || {
                let program = libc::sock_fprog {
                    len: filter.len() as u16,
                    filter: filter.as_ptr().cast_mut(),
                };
                let (on, off) = (1 as libc::c_ulong, 0 as libc::c_ulong);
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, on, off, off, off) != 0
                    || libc::prctl(
                        libc::PR_SET_SECCOMP,
                        libc::SECCOMP_MODE_FILTER as libc::c_ulong,
                        &raw const program,
                    ) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    /// 特権で読んだ、ワーカーの環境変数、作業ディレクトリ、fd (`ci/inspect-process.pl`)
    fn inspect(pid: u32) -> BTreeMap<String, String> {
        inspect_with(pid, &[])
    }

    /// メモリの写像。値は「権限 名前」
    fn inspect_maps(pid: u32) -> BTreeMap<String, String> {
        inspect_with(pid, &["maps"])
    }

    fn inspect_with(pid: u32, options: &[&str]) -> BTreeMap<String, String> {
        let mut command = match std::env::var_os("SANDBOX_PRIVILEGED_PERL") {
            Some(perl) => Command::new(perl),
            None => {
                let mut sudo = Command::new("sudo");
                sudo.args(["-n", "perl"]);
                sudo
            }
        };
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ci/inspect-process.pl");
        let output = command
            .arg(script)
            .arg(pid.to_string())
            .args(options)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| line.split_once('=').unwrap())
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    /// PHP や拡張が開いたままにした fd の代わり。close-on-exec を付けずに引き継がせる。
    fn leak_descriptors(command: &mut Command) {
        let file = File::open("/etc/passwd").unwrap();
        let socket = UnixStream::pair().unwrap().0;
        // SAFETY: fork の後で、fcntl だけを呼ぶ
        unsafe {
            command.pre_exec(move || {
                for (fd, least) in [
                    (file.as_raw_fd(), IMAGE_FD + 1),
                    (socket.as_raw_fd(), 100),
                    (file.as_raw_fd(), 900),
                ] {
                    if libc::fcntl(fd, libc::F_DUPFD, least) < least {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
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
        open_for(memory_limit_mb, 600_000, 120_000)
    }

    fn open_for(memory_limit_mb: u32, session_timeout_ms: u64, idle_timeout_ms: u64) -> Request {
        Request::Open(Open {
            memory_limit_mb,
            session_timeout_ms,
            idle_timeout_ms,
            jit: false,
        })
    }

    fn open_with_jit(memory_limit_mb: u32) -> Request {
        Request::Open(Open {
            memory_limit_mb,
            session_timeout_ms: 600_000,
            idle_timeout_ms: 120_000,
            jit: true,
        })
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
            Self::with_changes(image, |_| ())
        }

        fn with_changes(image: OwnedFd, change: impl FnOnce(&mut Command)) -> Self {
            let (socket, theirs) = UnixStream::pair().unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            socket.set_write_timeout(Some(TIMEOUT)).unwrap();
            Self {
                child: spawn_with(Some(theirs.into()), Some(image), change),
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
            Self::opened_with(128, |_| ())
        }

        fn opened_with(memory_mb: u32, change: impl FnOnce(&mut Command)) -> Self {
            Self::with_changes(alpine().into(), change).open(&open(memory_mb))
        }

        fn opened_for(session_timeout: Duration, idle_timeout: Duration) -> Self {
            let [session, idle] = [session_timeout, idle_timeout].map(|t| t.as_millis() as u64);
            Self::silent().open(&open_for(128, session, idle))
        }

        fn open(mut self, request: &Request) -> Self {
            (&self.socket).write_all(&preamble()).unwrap();
            self.send(request);
            assert_eq!(self.reply(), Some(Reply::Done));
            self
        }

        /// `/proc/<pid>/limits` のソフトリミットとハードリミット
        fn limits(&self, name: &str) -> (u64, u64) {
            let limits = fs::read_to_string(format!("/proc/{}/limits", self.child.id())).unwrap();
            let line = limits.lines().find_map(|line| line.strip_prefix(name));
            let mut values = line.unwrap().split_whitespace();
            let mut next = || values.next().unwrap().parse().unwrap_or(u64::MAX);
            (next(), next())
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

    fn blocked_output(worker: Worker) -> Worker {
        worker.send(&Request::Exec(request(&["yes"])));
        worker.wait_for_blocked_output();
        worker
    }

    fn blocked_stdin(worker: Worker) -> Worker {
        worker.send(&Request::Exec(request(&["sleep", "1000"])));
        worker.fill_stdin();
        worker
    }

    #[test]
    fn waiting_does_not_use_the_cpu() {
        const WINDOW: Duration = Duration::from_millis(500);
        for (name, worker) in [
            ("待機中", Worker::opened()),
            ("出力が詰まっている", blocked_output(Worker::opened())),
            ("stdin が詰まっている", blocked_stdin(Worker::opened())),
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
        assert_eq!(threads.len(), 3);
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
            ("出力が詰まっている", &|| {
                blocked_output(Worker::opened())
            }),
            ("stdin が詰まっている", &|| {
                blocked_stdin(Worker::opened())
            }),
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

    /// `b .` だけの aarch64 の実行ファイル
    fn endless_program() -> Vec<u8> {
        const BASE: u64 = 0x40_0000;
        const CODE: u64 = 64 + 56;
        let mut file = b"\x7fELF\x02\x01\x01".to_vec();
        file.resize(16, 0);
        let half = |file: &mut Vec<u8>, values: &[u16]| {
            values.iter().for_each(|v| file.extend(v.to_le_bytes()));
        };
        let words = |file: &mut Vec<u8>, values: &[u32]| {
            values.iter().for_each(|v| file.extend(v.to_le_bytes()));
        };
        let longs = |file: &mut Vec<u8>, values: &[u64]| {
            values.iter().for_each(|v| file.extend(v.to_le_bytes()));
        };
        half(&mut file, &[2, 183]); // ET_EXEC、EM_AARCH64
        words(&mut file, &[1]);
        longs(&mut file, &[BASE + CODE, 64, 0]);
        words(&mut file, &[0]);
        half(&mut file, &[64, 56, 1, 0, 0, 0]);
        words(&mut file, &[1, 5]); // PT_LOAD、読み込みと実行
        longs(&mut file, &[0, BASE, BASE, CODE + 4, CODE + 4, 4096]);
        words(&mut file, &[0x1400_0000]);
        file
    }

    /// 通信路をつないだまま、何も閉じない。期限だけで終わること。
    #[test]
    fn the_session_deadline_ends_the_worker_in_every_state() {
        const JIT: &str = "機械語の中で回り続けている";
        type Start<'a> = &'a (dyn Fn(Worker) -> Worker + Sync);
        let running = |worker: Worker, script: &str| {
            worker.send(&Request::Exec(sh(script)));
            worker
        };
        let states: [(&str, Start); 7] = [
            ("待機中", &|worker| worker),
            ("実行中", &|worker| running(worker, "sleep 1000")),
            ("計算中", &|worker| {
                running(worker, "while :; do :; done")
            }),
            (JIT, &|worker| {
                let worker = running(worker, "cat >/tmp/a; chmod +x /tmp/a; exec /tmp/a");
                worker.send(&Request::Stdin(endless_program()));
                worker.send(&Request::StdinEnd);
                worker
            }),
            ("出力が詰まっている", &blocked_output),
            ("stdin が詰まっている", &blocked_stdin),
            ("残りの stdin を待っている", &|worker| {
                let mut worker = running(worker, "exit 0");
                assert_eq!(worker.reply(), Some(SUCCESS));
                worker
            }),
        ];
        thread::scope(|scope| {
            for (name, start) in states {
                scope.spawn(move || {
                    let mut limit = Duration::from_secs(3);
                    let (mut worker, begin) = loop {
                        let begin = Instant::now();
                        // 待機の期限の方が後に来る
                        let millis = limit.as_millis() as u64;
                        let mut open = open_for(128, millis, millis);
                        if let Request::Open(open) = &mut open {
                            open.jit = name == JIT;
                        }
                        let prepare = || start(Worker::silent().open(&open));
                        let worker = panic::catch_unwind(panic::AssertUnwindSafe(prepare));
                        match worker {
                            Ok(worker) if begin.elapsed() < limit => break (worker, begin),
                            Err(error) if begin.elapsed() < limit => panic::resume_unwind(error),
                            // 遅い環境では、その状態になる前に期限が来る
                            _ => limit *= 2,
                        }
                        assert!(limit < TIMEOUT, "{name}: 期限の前に準備が終わらない");
                    };
                    let (code, _) = worker.wait(limit + PROMPT);
                    let elapsed = begin.elapsed();
                    assert_eq!(code, exit_status::SESSION_TIMEOUT, "{name}");
                    assert!(elapsed >= limit, "{name}: {elapsed:?}");
                    writeln!(io::stderr(), "期限 ({name}): {elapsed:?}").unwrap();
                });
            }
        });

        // 起動の途中
        let mut worker = Worker::greeted();
        worker.send(&open_for(128, 20, 1));
        assert_eq!(worker.reply(), None);
        worker.expect_exit(exit_status::SESSION_TIMEOUT);
    }

    #[test]
    fn the_idle_deadline_counts_only_the_time_between_requests() {
        const LIMIT: Duration = Duration::from_millis(600);
        let mut worker = Worker::opened_for(TIMEOUT, LIMIT);
        // 要求が続く間と、期限より長い要求の間は終わらない
        for script in ["sleep 0.4", "sleep 0.4", "sleep 1.5"] {
            assert_eq!(worker.run(script).end, SUCCESS);
        }
        // ゲストのプロセスは数えない
        let script = "while :; do :; done >/dev/null 2>&1 &";
        let start = Instant::now();
        assert_eq!(worker.run(script).end, SUCCESS);
        let timeout = Timeout::Idle;
        let expired = Reply::Failed(Failure::Expired { timeout });
        assert_eq!(worker.reply(), Some(expired));
        let elapsed = start.elapsed();
        assert!(elapsed >= LIMIT, "{elapsed:?}");
        assert!(elapsed < LIMIT + PROMPT, "{elapsed:?}");
        assert_eq!(worker.reply(), None);
        worker.expect_exit(exit_status::IDLE_TIMEOUT);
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
        for (session, idle, expected) in [
            (0, 1, "session_timeout_ms"),
            (86_400_001, 1, "session_timeout_ms"),
            (1, 0, "idle_timeout_ms"),
            (1, u64::MAX, "idle_timeout_ms"),
        ] {
            let worker = Worker::greeted();
            worker.send(&open_for(128, session, idle));
            refused(worker, expected);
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
            // 大きすぎれば、終わりを送る前にワーカーが閉じることがある
            if let Err(error) = send_stdin(&worker.socket, data) {
                assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
                assert!(data.len() > 2);
            }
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
            let mut worker = Worker::opened_with(memory_mb, |_| ());
            let mib = |mib: u64| (mib << 20, mib << 20);
            let guest = u64::from(memory_mb);
            // タスク 1 つに 640 KiB
            let processes = (guest * 2).min(512);
            let stacks = (processes + 64) * 640 / 1024;
            assert_eq!(worker.limits("Max data size"), mib(guest + stacks + 256));
            let (soft, hard) = worker.limits("Max address space");
            assert_eq!(soft, hard);
            assert_eq!((soft - 65536) >> 20, 8192 + stacks + 256);
            let with_jit = Worker::silent().open(&open_with_jit(memory_mb));
            let data = guest + stacks + 256 + 32;
            assert_eq!(with_jit.limits("Max data size"), mib(data));
            let (jit, _) = with_jit.limits("Max address space");
            assert_eq!(jit - soft, 96 << 20);
            with_jit.close();
            let output = worker.run("awk '/MemTotal/ { print int($2 / 1024) }' /proc/meminfo");
            let total: u32 = output.text().0.trim().parse().unwrap();
            assert!(total <= memory_mb && total > memory_mb / 2, "{total}");
            // コマンドは、上限のある cgroup の中で動く
            let output =
                worker.run("cd /sys/fs/cgroup$(cut -d : -f 3 /proc/self/cgroup) && cat pids.max");
            assert_eq!(output.text().0, format!("{processes}\n"));
            worker.close();
        }
    }

    /// 起動した側が閉じ忘れた fd を、ワーカーが自分で閉じる。
    #[test]
    fn the_worker_keeps_only_what_it_needs() {
        let no_close_range = |command: &mut Command| {
            leak_descriptors(command);
            let first = (0, IMAGE_FD as u32 + 1, true);
            deny(command, libc::SYS_close_range, first, libc::ENOSYS);
        };
        // 引き継いだ上限が緩くても、ワーカーが下げる
        let endless_stack = |command: &mut Command| {
            leak_descriptors(command);
            // SAFETY: fork の後で、getrlimit と setrlimit だけを呼ぶ
            unsafe {
                command.pre_exec(|| {
                    let mut limit = std::mem::zeroed::<libc::rlimit>();
                    libc::getrlimit(libc::RLIMIT_STACK, &mut limit);
                    limit.rlim_cur = limit.rlim_max;
                    match libc::setrlimit(libc::RLIMIT_STACK, &limit) {
                        0 => Ok(()),
                        _ => Err(io::Error::last_os_error()),
                    }
                });
            }
        };
        let changes: [fn(&mut Command); 3] = [leak_descriptors, no_close_range, endless_stack];
        for change in changes {
            let mut worker = Worker::opened_with(128, change);
            let pid = worker.child.id();
            let mut found = inspect(pid);
            assert_eq!(found.remove("environ").unwrap(), "");
            assert_eq!(found.remove("cwd").unwrap(), "/");
            for fd in 0..3 {
                assert_eq!(found.remove(&format!("fd/{fd}")).unwrap(), "/dev/null");
            }
            let socket = found.remove(&format!("fd/{WORKER_FD}")).unwrap();
            assert!(socket.starts_with("socket:["), "{socket}");
            let image = found.remove(&format!("fd/{IMAGE_FD}")).unwrap();
            assert_eq!(Path::new(&image), alpine_path().canonicalize().unwrap());
            // 残りは、ワーカーが作った物だけ
            assert!(!found.is_empty());
            for (name, target) in &found {
                assert_eq!(target, "anon_inode:[eventfd]", "{name}: {found:?}");
            }

            // 特権がなければ読めない
            let error = fs::read(format!("/proc/{pid}/environ")).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            for status in worker.threads("status") {
                assert!(status.contains("\nNoNewPrivs:\t1\n"), "{status}");
                // 普通のユーザーでは元から空なので、root で動かしたときに意味がある
                for set in ["CapInh", "CapPrm", "CapEff", "CapAmb"] {
                    assert!(
                        status.contains(&format!("\n{set}:\t0000000000000000\n")),
                        "{status}"
                    );
                }
            }
            for (name, limit) in [
                ("Max core file size", 0),
                ("Max file size", 0),
                ("Max processes", 0),
                ("Max open files", 64),
                ("Max stack size", 8 << 20),
                // open の session_timeout_ms は 10 分。3 スレッド分と余裕
                ("Max cpu time", 3 * 601 + 60),
            ] {
                assert_eq!(worker.limits(name), (limit, limit), "{name}");
            }
            // 名前の後は、状態、親、プロセスグループ、セッション、端末の順
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
            let fields: Vec<_> = stat.rsplit_once(") ").unwrap().1.split(' ').collect();
            let pid = pid.to_string();
            assert_eq!(fields[2..5], [&pid[..], &pid, "0"], "{stat}");

            assert_eq!(worker.run("echo ok").text(), ("ok\n", "", &SUCCESS));
            worker.close();
        }
    }

    #[test]
    fn a_worker_that_cannot_drop_its_privileges_does_not_start() {
        let eperm = libc::EPERM;
        let prctl = |option| (0, option as u32, true);
        type Change<'a> = &'a dyn Fn(&mut Command);
        let setup: [(&str, Change); 4] = [
            ("環境変数", &|command| {
                command.env("DB_PASSWORD", "secret");
            }),
            ("PR_SET_NO_NEW_PRIVS", &|command| {
                let option = prctl(libc::PR_SET_NO_NEW_PRIVS);
                deny(command, libc::SYS_prctl, option, eperm);
            }),
            ("PR_SET_DUMPABLE", &|command| {
                deny(
                    command,
                    libc::SYS_prctl,
                    prctl(libc::PR_SET_DUMPABLE),
                    eperm,
                );
            }),
            // グループのリーダーは、setsid を呼べない
            ("セッション", &|command| {
                command.process_group(0);
            }),
        ];
        for (expected, change) in setup {
            let socket = UnixStream::pair().unwrap().0;
            let mut child = spawn_with(Some(socket.into()), Some(alpine().into()), change);
            let status = child.wait().unwrap();
            assert_eq!(status.code(), Some(exit_status::SETUP), "{expected}");
            let (_, stderr) = output(&mut child);
            assert!(stderr.contains(expected), "{stderr}");
            assert!(!stderr.contains("secret"), "{stderr}");
        }

        // 上限を変える呼び出しだけを断る
        let mut worker = Worker::with_changes(alpine().into(), |command| {
            deny(command, libc::SYS_prlimit64, (2, 0, false), eperm);
        });
        (&worker.socket).write_all(&preamble()).unwrap();
        worker.send(&open(128));
        let message = worker.engine_failure();
        assert!(message.contains("RLIMIT_CORE をかけられない"), "{message}");
        // カーネルは動いていない
        assert!(!message.contains("コンソール"), "{message}");
        worker.expect_exit(exit_status::ENGINE);
    }

    /// 実行できるメモリは、実行ファイルとライブラリの他には、JIT のコード領域だけ。
    #[test]
    fn only_the_jit_has_executable_memory() {
        const CODE: &str = "/memfd:php-linux-jit (deleted)";
        for request in [open(128), open_with_jit(128)] {
            let mut worker = Worker::silent().open(&request);
            assert_eq!(worker.run("echo ok").text(), ("ok\n", "", &SUCCESS));
            let pid = worker.child.id();
            let found = inspect_maps(pid);
            let maps: Vec<_> = found
                .values()
                .map(|value| value.split_once(' ').unwrap())
                .collect();
            assert!(maps.len() > 10, "{maps:?}");
            let mut code = Vec::new();
            for (permissions, name) in maps {
                if name == CODE {
                    code.push(permissions);
                } else if permissions.contains('x') {
                    assert!(!permissions.contains('w'), "{permissions} {name}");
                    let is_file = name.starts_with('/') && !name.ends_with("(deleted)");
                    let is_kernel = ["[vdso]", "[vsyscall]"].contains(&name);
                    assert!(is_file || is_kernel, "{permissions} {name}");
                }
            }
            code.sort_unstable();
            let with_code = matches!(&request, Request::Open(open) if open.jit);
            let expected: &[&str] = if with_code { &["r-xs", "rw-s"] } else { &[] };
            assert_eq!(code, expected);
            // fd は残らない
            assert!(inspect(pid).values().all(|target| target != CODE));
            worker.close();
        }
    }

    /// 黙って JIT なしにはしない。
    #[test]
    fn a_jit_without_executable_memory_is_an_error() {
        type Change = fn(&mut Command);
        // memfd がない、noexec、メモリ不足
        let changes: [(&str, Change); 3] = [
            ("memfd", |command| {
                deny(command, libc::SYS_memfd_create, (1, 0, false), libc::ENOSYS);
            }),
            ("実行用", |command| {
                let shared = (3, libc::MAP_SHARED as u32, true);
                deny(command, libc::SYS_mmap, shared, libc::EPERM);
            }),
            ("実行用", |command| {
                let shared = (3, libc::MAP_SHARED as u32, true);
                deny(command, libc::SYS_mmap, shared, libc::ENOMEM);
            }),
        ];
        for (expected, change) in changes {
            let mut worker = Worker::with_changes(alpine().into(), change);
            (&worker.socket).write_all(&preamble()).unwrap();
            worker.send(&open_with_jit(128));
            let message = worker.engine_failure();
            assert!(
                message.contains(&format!("JIT のコード領域を確保できない ({expected})")),
                "{message}"
            );
            // カーネルは動いていない
            assert!(!message.contains("コンソール"), "{message}");
            worker.expect_exit(exit_status::ENGINE);

            // JIT を使わなければ、確保しようとしない
            let mut worker = Worker::opened_with(128, change);
            assert_eq!(worker.run("echo ok").text(), ("ok\n", "", &SUCCESS));
            worker.close();
        }
    }

    /// 中身は `worker::seccomp` のテストで確かめる。
    #[test]
    fn seccomp_covers_every_thread_before_the_vm_runs() {
        // コンテナなどが先にかけた物も数えられるため、増えたことを見る
        let filters = |worker: &Worker| -> Vec<u32> {
            let count = |status: &String| {
                assert!(!status.contains("\nSeccomp:\t1\n"), "{status}");
                let count = status
                    .lines()
                    .find_map(|l| l.strip_prefix("Seccomp_filters:"));
                count.unwrap().trim().parse().unwrap()
            };
            worker.threads("status").iter().map(count).collect()
        };
        let mut worker = Worker::greeted();
        let before = filters(&worker)[0];
        worker.send(&open(128));
        assert_eq!(worker.reply(), Some(Reply::Done));
        assert_eq!(filters(&worker), [before + 1; 3]);
        worker.close();

        for errno in [libc::ENOSYS, libc::EINVAL, libc::EPERM] {
            let mut worker = Worker::with_changes(alpine().into(), |command| {
                let install = (0, libc::SECCOMP_SET_MODE_FILTER, true);
                deny(command, libc::SYS_seccomp, install, errno);
            });
            (&worker.socket).write_all(&preamble()).unwrap();
            worker.send(&open(128));
            let message = worker.engine_failure();
            assert!(message.contains("seccomp を適用できない"), "{message}");
            // カーネルは動いていない
            assert!(!message.contains("コンソール"), "{message}");
            worker.expect_exit(exit_status::ENGINE);
        }
    }

    /// `mmap(PROT_READ)` で得たメモリまで実行できるようになる、古い互換動作を使わせない。
    #[test]
    fn the_worker_does_not_ask_for_an_executable_stack() {
        let elf = fs::read(env!("CARGO_BIN_EXE_php-linux-worker")).unwrap();
        let number = |at: usize, len: usize| {
            let mut bytes = [0; 8];
            bytes[..len].copy_from_slice(&elf[at..at + len]);
            u64::from_le_bytes(bytes)
        };
        let (table, size, count) = (number(32, 8), number(54, 2), number(56, 2));
        let headers = (0..count).map(|i| (table + i * size) as usize);
        let flags: Vec<_> = headers
            .filter(|at| number(*at, 4) == u64::from(libc::PT_GNU_STACK))
            .map(|at| number(at + 4, 4) as u32)
            .collect();
        assert_eq!(flags, [libc::PF_R | libc::PF_W]);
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
