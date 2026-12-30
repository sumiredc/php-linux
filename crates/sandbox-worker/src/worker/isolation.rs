//! ワーカー自身の権限を絞る。どれかに失敗したら、ワーカーは VM を動かさずに終わる。
//!
//! 2 回に分ける。[`detach`] は、スレッドを作る前の起動直後に呼び、`.so` から引き継いだ物を手放す。
//! [`limit_resources`] は、メモリを確保した後に呼ぶ ([`run_vm`](super::run_vm))。
//!
//! # 使わない物
//!
//! - `PR_SET_PDEATHSIG`: 親プロセスではなく、起動した*スレッド*が終わると届く。ZTS や FrankenPHP では、
//!   セッションが残っていてもスレッドが入れ替わりうる。PHP の終了は、通信路の切断で分かる。
//! - `RLIMIT_MEMLOCK`、`RLIMIT_MSGQUEUE` など: 使わない機能なので、量を絞らず、seccomp で呼び出しごと
//!   断る。
//! - umask: ファイルを作らない。`RLIMIT_FSIZE` が 0 なので、作れても書けない。

use std::ffi::{c_char, c_int, c_uint};
use std::os::fd::{AsRawFd, RawFd};
use std::time::Duration;
use std::{env, fs, io};

use crate::memory::RESERVE_BYTES;
use crate::vm::{TASK_BYTES, max_tasks};

const MIB: u64 = 1024 * 1024;

/// 標準入出力 3、通信路、イメージ、`Event` 2 つ、vsock の接続ごとに 1 つ (最大 16) で 23。残りは余裕
const OPEN_FILES: u64 = 64;

/// メインスレッドのスタック。タスクは別のスタックで動くため、少しで足りる。Linux の既定値と同じ
const STACK_BYTES: u64 = 8 * MIB;

/// VM、control、deadline
const THREADS: u64 = 3;

/// `keep` より大きい番号の fd を全て閉じ、起動した側との他の繋がりも切る。
///
/// `no_new_privs` はスレッドごとの設定で、作ったスレッドに引き継がれる。そのため、他のスレッドを
/// 作る前に呼ぶ。
pub(super) fn detach(keep: RawFd) -> io::Result<()> {
    close_above(keep).map_err(failed("引き継いだ fd を閉じられない"))?;
    // 中身は /proc/<pid>/environ に残り、消せない。`.so` は何も渡さない
    if has_environment() {
        return Err(io::Error::other("環境変数が渡された"));
    }
    // setuid などの実行ファイルで権限を増やせなくする。seccomp を適用する条件でもある
    set_process(libc::PR_SET_NO_NEW_PRIVS, 1)
        .map_err(failed("PR_SET_NO_NEW_PRIVS を設定できない"))?;
    // root で動く PHP から起動されても、下げた上限を戻すなどの特権を残さない
    drop_capabilities().map_err(failed("ケーパビリティを捨てられない"))?;
    // 同じユーザーの他のプロセスから、メモリと fd を読めなくする。コアダンプも作られない
    set_process(libc::PR_SET_DUMPABLE, 0).map_err(failed("PR_SET_DUMPABLE を設定できない"))?;
    leave_session().map_err(failed("セッションを分けられない"))?;
    // PHP の作業ディレクトリを使用中にせず、相対パスでも触れなくする
    env::set_current_dir("/").map_err(failed("/ に移れない"))
}

/// 標準入出力を `/dev/null` にする。端末やログを、起動した側から引き継がない。
///
/// 以後は、異常終了の場所も stderr に出ない。
pub(super) fn discard_standard_streams() -> io::Result<()> {
    let failed = || failed("標準入出力を /dev/null にできない");
    let null = fs::File::options()
        .read(true)
        .write(true)
        .open("/dev/null")
        .map_err(failed())?;
    for fd in 0..3 {
        // SAFETY: null は開いている。標準入出力は、番号でだけ使う
        check(unsafe { libc::dup2(null.as_raw_fd(), fd) }).map_err(failed())?;
    }
    Ok(())
}

/// rlimit をかける。後から緩められないように、ハードリミットも下げる。
///
/// `memory` は、このワーカーが使ってよい量、`session` はセッション全体の期限。以後は、スレッドを増やせず、
/// ファイルにも書けない。
pub(crate) fn limit_resources(memory: &MemoryBudget, session: Duration) -> io::Result<()> {
    let limits = [
        // 予備。PR_SET_DUMPABLE でも止まる
        ("CORE", libc::RLIMIT_CORE, 0),
        // ホストのディスクを使わせない。通信路と eventfd には影響しない。memfd の大きさも変えられなくなる
        ("FSIZE", libc::RLIMIT_FSIZE, 0),
        ("NOFILE", libc::RLIMIT_NOFILE, OPEN_FILES),
        // 数はユーザーごとに、PHP なども含めて数えるため、このワーカーだけの上限にはならない。0 なら、
        // 他に何があっても、プロセスとスレッドを増やせなくなる。確かめるのは増やすときだけで、PHP など
        // には影響しない。root には効かないため、seccomp でも断る
        ("NPROC", libc::RLIMIT_NPROC, 0),
        // 書き込める非共有メモリの量。予約しただけの領域は数えない
        ("DATA", libc::RLIMIT_DATA, memory.data()),
        // DATA に入らない共有メモリなども含む、アドレス空間の全体
        ("AS", libc::RLIMIT_AS, memory.address_space()),
        // メインスレッドのスタックは DATA に入らない。`ulimit -s unlimited` を引き継ぐと、AS まで伸ばせてしまう
        ("STACK", libc::RLIMIT_STACK, STACK_BYTES),
        // 期限はワーカー自身が守るため、乗っ取られると働かない。PHP も終わっていれば、止める者がいなくなるので、
        // CPU を使い続けることだけはカーネルに止めさせる。眠ったまま残る物には効かない
        ("CPU", libc::RLIMIT_CPU, cpu_seconds(session)),
    ];
    for (name, resource, value) in limits {
        limit(resource, value).map_err(failed(&format!("RLIMIT_{name} をかけられない")))?;
    }
    Ok(())
}

/// 期限どおりに終わるワーカーが、使い切ることのない CPU 時間 (秒)
fn cpu_seconds(session: Duration) -> u64 {
    const MARGIN: u64 = 60;
    THREADS * (session.as_secs() + 1) + MARGIN
}

/// ワーカーが使うメモリの内訳 (バイト)。PRD §5.3 の「ゲスト RAM + タスクのスタック + JIT のコード領域 +
/// 固定分」。
pub(crate) struct MemoryBudget {
    /// ゲストの RAM
    guest: u64,
    /// タスクのスタック。上限の数まで作った場合
    stacks: u64,
    /// アクセスできないまま予約したアドレス空間。ゲストの RAM もこの中にある
    reserved: u64,
    /// JIT のコード領域、表、ブロックの記録
    jit: u64,
    /// `jit` のうち、非共有で書き込める分
    jit_data: u64,
}

impl MemoryBudget {
    /// ワーカー自身のデータ、ヒープ、スレッドのスタック、実行ファイル。測定では、データが 20 MiB、
    /// アドレス空間が 105 MiB (大半は malloc の予約) だった
    const FIXED: u64 = 256 * MIB;

    pub(crate) fn new(memory_mb: u32, jit: bool) -> Self {
        let jit = |bytes: usize| if jit { bytes as u64 } else { 0 };
        Self {
            guest: u64::from(memory_mb) * MIB,
            stacks: (max_tasks(memory_mb) * TASK_BYTES) as u64,
            reserved: RESERVE_BYTES as u64,
            jit: jit(sandbox_jit::MEMORY_BYTES),
            jit_data: jit(sandbox_jit::DATA_BYTES),
        }
    }

    fn data(&self) -> u64 {
        self.guest + self.stacks + self.jit_data + Self::FIXED
    }

    fn address_space(&self) -> u64 {
        self.reserved + self.stacks + self.jit + Self::FIXED
    }
}

/// 引き継いだ上限の方が厳しければ、それを保つ。
fn limit(resource: libc::__rlimit_resource_t, value: u64) -> io::Result<()> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: limit は読み書きできる
    unsafe {
        check(libc::getrlimit(resource, &mut limit))?;
        limit.rlim_max = limit.rlim_max.min(value);
        limit.rlim_cur = limit.rlim_cur.min(value);
        check(libc::setrlimit(resource, &limit))
    }
}

/// 端末と、PHP のプロセスグループから離れる。
///
/// 同じグループにいると、端末の Ctrl-C がワーカーにも届き、PHP がシグナルを処理して続ける場合でも VM を
/// 失う。PHP が終われば、通信路の切断で終わる。グループだけでなくセッションも分けるのは、制御端末を
/// 開けなくするため。
fn leave_session() -> io::Result<()> {
    // SAFETY: 引数に条件はない
    unsafe {
        // `.so` は、新しいセッションで起動する。その場合の setsid は失敗する
        if libc::getsid(0) == libc::getpid() {
            return Ok(());
        }
        check(libc::setsid())
    }
}

/// `env::vars_os` は `=` のない文字列を飛ばすため、使わない。
fn has_environment() -> bool {
    unsafe extern "C" {
        static environ: *const *const c_char;
    }
    // SAFETY: 起動直後で、書き換える者はいない。NULL でなければ、NULL で終わる配列を指す
    unsafe { !environ.is_null() && !(*environ).is_null() }
}

/// このスレッドのケーパビリティを全て捨てる。後から作るスレッドにも引き継がれない。
fn drop_capabilities() -> io::Result<()> {
    const VERSION_3: u32 = 0x2008_0522;
    let header = [VERSION_3, 0]; // 版と、対象の PID (0 は自分)
    let none = [0u32; 6]; // effective、permitted、inheritable を 32 ビットずつ、2 組
    // SAFETY: header と none は、版 3 の構造体と同じ大きさと並び。none には書き込まれない
    let result = unsafe { libc::syscall(libc::SYS_capset, header.as_ptr(), none.as_ptr()) };
    check(result as c_int)
}

fn close_above(keep: RawFd) -> io::Result<()> {
    let first = c_uint::try_from(keep + 1).expect("fd は 0 以上");
    // SAFETY: 起動直後で、keep より大きい番号の fd を使う者はまだいない
    if unsafe { libc::syscall(libc::SYS_close_range, first, c_uint::MAX, 0) } == 0 {
        return Ok(());
    }
    // Linux 5.8 以前か、コンテナの seccomp が知らない
    close_listed_above(keep)
}

fn close_listed_above(keep: RawFd) -> io::Result<()> {
    // 読みながら閉じると、見落としうる
    let mut fds = Vec::new();
    for entry in fs::read_dir("/proc/self/fd")? {
        let name = entry?.file_name();
        let fd: RawFd = name
            .to_str()
            .and_then(|name| name.parse().ok())
            .ok_or_else(|| io::Error::other("/proc/self/fd の中身が不正"))?;
        fds.push(fd);
    }
    for fd in fds.into_iter().filter(|fd| *fd > keep) {
        // SAFETY: close_above と同じ。一覧を読むのに使った fd は、もう閉じてあり、失敗するだけ
        unsafe { libc::close(fd) };
    }
    Ok(())
}

fn set_process(option: c_int, value: libc::c_ulong) -> io::Result<()> {
    let zero: libc::c_ulong = 0;
    // SAFETY: どちらの設定も、ポインタを受け取らない
    check(unsafe { libc::prctl(option, value, zero, zero, zero) })
}

fn check(result: c_int) -> io::Result<()> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn failed(what: &str) -> impl FnOnce(io::Error) -> io::Error {
    move |error| io::Error::new(error.kind(), format!("{what}: {error}"))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::process::Command;
    use std::{ptr, thread};

    use super::*;
    use crate::handle::Handle;
    use crate::mapping::Mapping;

    const CHILD: &str = "PHP_LINUX_TEST_LIMITS_CHILD";

    /// 上限はプロセス全体にかかるため、自分をもう一度起動して確かめる。
    #[test]
    fn limits_take_effect() {
        if env::var_os(CHILD).is_some() {
            return check_limits();
        }
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("worker::isolation::tests::limits_take_effect")
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    /// ソフトリミットとハードリミット
    fn limits(resource: libc::__rlimit_resource_t) -> (u64, u64) {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: limit は書き込める
        assert_eq!(unsafe { libc::getrlimit(resource, &mut limit) }, 0);
        (limit.rlim_cur, limit.rlim_max)
    }

    fn check_limits() {
        let path = env::temp_dir().join(format!("php-linux-limits-{}", std::process::id()));
        let mut file = fs::File::create_new(&path).unwrap();
        fs::remove_file(path).unwrap();
        // SAFETY: 既定ではプロセスが終わるシグナルを無視し、エラーで確かめる
        unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
        let budget = MemoryBudget {
            guest: 64 * MIB,
            stacks: 80 * MIB,
            reserved: 1024 * MIB,
            jit: 0,
            jit_data: 0,
        };
        limit_resources(&budget, Duration::from_millis(2500)).unwrap();
        // 3 スレッドの 3 秒ずつと、余裕の 60 秒
        assert_eq!(limits(libc::RLIMIT_CPU), (69, 69));
        // 引き継いだ上限より緩めない
        limit(libc::RLIMIT_NOFILE, OPEN_FILES + 1).unwrap();
        assert_eq!(limits(libc::RLIMIT_NOFILE), (OPEN_FILES, OPEN_FILES));

        // vsock の接続は、fd ではなく接続数の上限まで作れる
        let handle = Handle::new().unwrap();
        let streams: Vec<_> = (0..16).map(|_| handle.connect(1).unwrap()).collect();
        let error = handle.connect(1).err().unwrap();
        assert!(error.to_string().contains("多すぎる"), "{error}");
        drop(streams);

        let error = file.write(b"x").unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EFBIG));
        // SAFETY: 引数に条件はない
        if unsafe { libc::geteuid() } != 0 {
            let error = thread::Builder::new().spawn(|| ()).err().unwrap();
            assert_eq!(error.raw_os_error(), Some(libc::EAGAIN));
        }

        // 予約は DATA に入らず、使える量だけが入る
        let len = budget.data() as usize;
        let mapping = Mapping::reserve(len).unwrap();
        mapping.allow(0, len / 2).unwrap();
        let error = mapping.allow(0, len).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ENOMEM));
        drop(mapping);
        // SAFETY: 場所を指定しない新しい割り当てで、触れない
        let shared = unsafe {
            libc::mmap(
                ptr::null_mut(),
                budget.address_space() as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        assert_eq!(shared, libc::MAP_FAILED);
    }
}
