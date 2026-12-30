//! カーネルが使う分だけの WASI preview 1。
//!
//! go-linux の `internal/kernel/wasi.go` を手本にした (`LICENSE-go-linux`)。カーネル側は
//! `arch/wasm/kernel/wasi.c`。

use std::cell::{Cell, RefCell};
use std::io;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::handle::Tail;
use crate::host_functions;
use crate::memory::OutOfRange;
use crate::trap::Trap;
use crate::vm::{Event, Host};

/// `proc_exit` に渡る、カーネルパニックを表す値
pub(crate) const EXIT_PANIC: u32 = 253;

/// `argv[0]`。カーネルは読み飛ばす
const PROGRAM: &[u8] = b"vmlinux\0";
const INITRD_NAME: &[u8; 6] = b"initrd";

const STDIN: u32 = 0;
const STDOUT: u32 = 1;
const STDERR: u32 = 2;
/// `initrd` だけがあるディレクトリ
const ROOT: u32 = 3;
const INITRD: u32 = 4;

const CLOCK_REALTIME: u32 = 0;
const CLOCK_MONOTONIC: u32 = 1;
const CLOCK_THREAD_CPUTIME: u32 = 3;

const EVENT_CLOCK: u8 = 0;
const EVENT_FD_READ: u8 = 1;
const ABSTIME: u8 = 1;

const FILETYPE_CHARACTER_DEVICE: u8 = 2;
const FILETYPE_DIRECTORY: u8 = 3;
const FILETYPE_REGULAR_FILE: u8 = 4;

/// プロセス数の上限 (`worker/setup.rs`) を超える fork を断ったときに、カーネルがコンソールに出す文言。
/// 後ろに cgroup の名前と改行が続く
const FORK_REJECTED: &[u8] = b"cgroup: fork rejected by pids controller in ";

const PANIC_TEXT_TAIL: usize = 4096;
/// Linux の IOV_MAX と同じ。カーネルは 1 個ずつしか渡さない
const MAX_IOVECS: u32 = 1024;
/// カーネルは 2 個までしか渡さない
const MAX_SUBSCRIPTIONS: u32 = 16;
/// 一度に写す量。ホスト関数のスタックに収まる大きさにする
const CHUNK: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Errno {
    Again = 6,
    Badf = 8,
    Fault = 21,
    Inval = 28,
    Io = 29,
    Noent = 44,
    Notdir = 54,
}

impl From<OutOfRange> for Errno {
    fn from(_: OutOfRange) -> Self {
        Self::Fault
    }
}

type Result<T, E = Errno> = std::result::Result<T, E>;

/// 戻り値にする。ゲストの誤りは、trap ではなく WASI のエラー番号で返す
fn reply(result: Result<()>) -> Result<u32, Trap> {
    Ok(match result {
        Ok(()) => 0,
        Err(errno) => errno as u32,
    })
}

pub(crate) struct Wasi {
    /// 単調時計の 0
    start: Instant,
    cmdline: Vec<u8>,
    /// カーネルが読み終えて閉じたら、メモリを空ける
    initrd: RefCell<Option<Vec<u8>>>,
    initrd_position: Cell<usize>,
    panic_text: RefCell<Tail>,
    /// コンソールの末尾。[`FORK_REJECTED`] が分けて書かれても見つける
    console_tail: RefCell<Tail>,
    fork_rejected: Cell<bool>,
}

impl Wasi {
    pub(crate) fn new(cmdline: Vec<u8>, initrd: Vec<u8>) -> Self {
        Self {
            start: Instant::now(),
            cmdline,
            initrd: RefCell::new(Some(initrd)),
            initrd_position: Cell::new(0),
            panic_text: RefCell::new(Tail::new(PANIC_TEXT_TAIL)),
            console_tail: RefCell::new(Tail::new(FORK_REJECTED.len() - 1)),
            fork_rejected: Cell::new(false),
        }
    }

    pub(crate) fn panic_text(&self) -> String {
        let text = self.panic_text.borrow().to_vec();
        String::from_utf8_lossy(&text).trim().to_owned()
    }

    /// コンソールに書かれた物から [`FORK_REJECTED`] を探す。
    ///
    /// ゲストの root は同じ文言を書けるが、自分の VM が止まるだけで済む。
    fn watch_console(&self, bytes: &[u8]) {
        let mut tail = self.console_tail.borrow_mut();
        let mut text = tail.to_vec();
        text.extend(bytes);
        tail.push(bytes);
        if text
            .windows(FORK_REJECTED.len())
            .any(|part| part == FORK_REJECTED)
        {
            self.fork_rejected.set(true);
        }
    }

    fn clock(&self, id: u32) -> Result<u64> {
        let time = match id {
            // 1970 年より前なら 0 とする
            CLOCK_REALTIME => SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
            // カーネルのスレッドは 1 つなので、CPU 時間も単調時計で代用する
            CLOCK_MONOTONIC..=CLOCK_THREAD_CPUTIME => self.start.elapsed(),
            _ => return Err(Errno::Inval),
        };
        Ok(time.as_nanos().try_into().unwrap_or(u64::MAX))
    }
}

struct Subscription {
    userdata: [u8; 8],
    tag: u8,
    target: Target,
}

enum Target {
    Clock { id: u32, deadline: u64 },
    Stdin,
    Unsupported,
}

impl Host {
    /// アドレスと長さ
    fn iovec(&self, base: u32, index: u32) -> Result<(u32, u32)> {
        let [a, b, c, d, e, f, g, h] = self.memory.read_array(base, index.into())?;
        Ok((
            u32::from_le_bytes([a, b, c, d]),
            u32::from_le_bytes([e, f, g, h]),
        ))
    }

    fn args_sizes_get(&self, count: u32, size: u32) -> Result<()> {
        let total = PROGRAM.len() + self.wasi.cmdline.len() + 1;
        let total = total.try_into().map_err(|_| Errno::Inval)?;
        self.memory.write_u32(count, 2)?;
        self.memory.write_u32(size, total)?;
        Ok(())
    }

    fn args_get(&self, pointers: u32, buffer: u32) -> Result<()> {
        let cmdline = buffer
            .checked_add(PROGRAM.len() as u32)
            .ok_or(Errno::Fault)?;
        let terminator = u64::from(cmdline) + self.wasi.cmdline.len() as u64;
        self.memory
            .write_array(pointers, 0, &buffer.to_le_bytes())?;
        self.memory
            .write_array(pointers, 1, &cmdline.to_le_bytes())?;
        self.memory.write(buffer, PROGRAM)?;
        self.memory.write(cmdline, &self.wasi.cmdline)?;
        self.memory.write(terminator, &[0])?;
        Ok(())
    }

    /// カーネルは割り込みを調べる直前に必ず時計を読むため、届いた割り込みをここでも渡す。
    /// ゲストが計算を続けている間も、これで届く。
    fn clock_time_get(&self, id: u32, out: u32) -> Result<()> {
        self.deliver_irqs();
        let time = self.wasi.clock(id)?;
        self.memory.write(out, &time.to_le_bytes())?;
        Ok(())
    }

    fn random_get(&self, buffer: u32, len: u32) -> Result<()> {
        let mut chunk = [0; 256];
        let mut done = 0;
        while done < len {
            let count = chunk.len().min((len - done) as usize);
            fill_random(&mut chunk[..count]).map_err(|_| Errno::Io)?;
            let address = u64::from(buffer) + u64::from(done);
            self.memory.write(address, &chunk[..count])?;
            done += count as u32;
        }
        Ok(())
    }

    fn fd_write(&self, fd: u32, iovecs: u32, count: u32, written: u32) -> Result<()> {
        if !matches!(fd, STDOUT | STDERR) {
            return Err(Errno::Badf);
        }
        if count > MAX_IOVECS {
            return Err(Errno::Inval);
        }
        let mut chunk = [0; CHUNK];
        let mut total = 0_u32;
        for index in 0..count {
            let (address, len) = self.iovec(iovecs, index)?;
            total = total.checked_add(len).ok_or(Errno::Inval)?;
            let mut done = 0;
            while done < len {
                let size = chunk.len().min((len - done) as usize);
                let address = u64::from(address) + u64::from(done);
                self.memory.read(address, &mut chunk[..size])?;
                // stderr に出るのはパニックの文言だけで、同じ物がコンソールにも出る
                if fd == STDERR {
                    self.wasi.panic_text.borrow_mut().push(&chunk[..size]);
                } else {
                    self.handle.push_output(&chunk[..size]);
                    self.wasi.watch_console(&chunk[..size]);
                }
                done += size as u32;
            }
        }
        self.memory.write_u32(written, total)?;
        Ok(())
    }

    fn fd_read(&self, fd: u32, iovecs: u32, count: u32, read: u32) -> Result<()> {
        if !matches!(fd, STDIN | INITRD) {
            return Err(Errno::Badf);
        }
        if count > MAX_IOVECS {
            return Err(Errno::Inval);
        }
        let mut total = 0_u32;
        for index in 0..count {
            let (address, len) = self.iovec(iovecs, index)?;
            let size = if fd == STDIN {
                let bytes = self.handle.take_input(len as usize);
                self.memory.write(address, &bytes)?;
                bytes.len()
            } else {
                self.read_initrd(address, len as usize)?
            };
            // size は len 以下なので、u32 に収まる
            total = total.checked_add(size as u32).ok_or(Errno::Inval)?;
            if size < len as usize {
                break;
            }
        }
        if fd == STDIN && total == 0 && count > 0 {
            return Err(Errno::Again);
        }
        self.memory.write_u32(read, total)?;
        Ok(())
    }

    fn read_initrd(&self, address: u32, len: usize) -> Result<usize> {
        let initrd = self.wasi.initrd.borrow();
        let position = self.wasi.initrd_position.get();
        let rest = &initrd.as_ref().ok_or(Errno::Badf)?[position..];
        let size = rest.len().min(len);
        self.memory.write(address, &rest[..size])?;
        self.wasi.initrd_position.set(position + size);
        Ok(size)
    }

    fn fd_close(&self, fd: u32) -> Result<()> {
        if fd != INITRD {
            return Err(Errno::Badf);
        }
        self.wasi.initrd.take().map(drop).ok_or(Errno::Badf)
    }

    fn fd_filestat_get(&self, fd: u32, out: u32) -> Result<()> {
        let (filetype, size) = match fd {
            STDIN | STDOUT | STDERR => (FILETYPE_CHARACTER_DEVICE, 0),
            ROOT => (FILETYPE_DIRECTORY, 0),
            INITRD => {
                let initrd = self.wasi.initrd.borrow();
                let size = initrd.as_ref().ok_or(Errno::Badf)?.len() as u64;
                (FILETYPE_REGULAR_FILE, size)
            }
            _ => return Err(Errno::Badf),
        };
        let mut stat = [0; 64];
        stat[16] = filetype;
        stat[24..32].copy_from_slice(&1_u64.to_le_bytes()); // リンク数
        stat[32..40].copy_from_slice(&size.to_le_bytes());
        self.memory.write(out, &stat)?;
        Ok(())
    }

    fn fd_prestat_get(&self, fd: u32, out: u32) -> Result<()> {
        if fd != ROOT {
            return Err(Errno::Badf);
        }
        // 種類 (0 はディレクトリ) と、名前 "/" の長さ
        self.memory.write(out, &[0, 0, 0, 0, 1, 0, 0, 0])?;
        Ok(())
    }

    fn path_open(&self, directory: u32, path: u32, len: u32, opened: u32) -> Result<()> {
        match directory {
            ROOT => {}
            STDIN | STDOUT | STDERR | INITRD => return Err(Errno::Notdir),
            _ => return Err(Errno::Badf),
        }
        let mut name = [0; INITRD_NAME.len()];
        if len as usize != name.len() {
            return Err(Errno::Noent);
        }
        self.memory.read(path, &mut name)?;
        if &name != INITRD_NAME || self.wasi.initrd.borrow().is_none() {
            return Err(Errno::Noent);
        }
        self.memory.write_u32(opened, INITRD)?;
        self.wasi.initrd_position.set(0);
        Ok(())
    }

    /// カーネルの待機。何か起きるまで CPU を使わずに待つ。割り込みで起きたときは、
    /// イベントが 0 個のまま戻る。
    fn poll_oneoff(&self, input: u32, output: u32, count: u32, events: u32) -> Result<()> {
        if count == 0 || count > MAX_SUBSCRIPTIONS {
            return Err(Errno::Inval);
        }
        let subscriptions = (0..count)
            .map(|index| self.subscription(input, index))
            .collect::<Result<Vec<_>>>()?;

        let irqs_pending = self.deliver_irqs();
        let mut ready = self.write_events(&subscriptions, output)?;
        if ready == 0 && !irqs_pending {
            let mut timeout: Option<u64> = None;
            for subscription in &subscriptions {
                if let Target::Clock { id, deadline } = subscription.target {
                    let rest = deadline.saturating_sub(self.wasi.clock(id)?);
                    timeout = Some(timeout.map_or(rest, |timeout| timeout.min(rest)));
                }
            }
            self.handle.wait(timeout.map(Duration::from_nanos));
            self.deliver_irqs();
            ready = self.write_events(&subscriptions, output)?;
        }
        self.memory.write_u32(events, ready)?;
        Ok(())
    }

    fn subscription(&self, base: u32, index: u32) -> Result<Subscription> {
        let raw: [u8; 48] = self.memory.read_array(base, index.into())?;
        let u32_at = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
        let u64_at = |at: usize| u64::from_le_bytes(raw[at..at + 8].try_into().unwrap());
        let tag = raw[8];
        let target = match tag {
            EVENT_CLOCK => {
                let id = u32_at(16);
                let now = self.wasi.clock(id)?;
                let timeout = u64_at(24);
                let deadline = if raw[40] & ABSTIME != 0 {
                    timeout
                } else {
                    now.saturating_add(timeout)
                };
                Target::Clock { id, deadline }
            }
            EVENT_FD_READ if u32_at(16) == STDIN => Target::Stdin,
            _ => Target::Unsupported,
        };
        Ok(Subscription {
            userdata: raw[..8].try_into().unwrap(),
            tag,
            target,
        })
    }

    /// 今起きているイベントを書き、その数を返す。
    fn write_events(&self, subscriptions: &[Subscription], output: u32) -> Result<u32> {
        let mut count = 0;
        for subscription in subscriptions {
            let mut event = [0; 32];
            event[..8].copy_from_slice(&subscription.userdata);
            event[10] = subscription.tag;
            match subscription.target {
                Target::Clock { id, deadline } if self.wasi.clock(id)? < deadline => continue,
                Target::Clock { .. } => {}
                Target::Stdin => match self.handle.queued_input() {
                    0 => continue,
                    queued => event[16..24].copy_from_slice(&(queued as u64).to_le_bytes()),
                },
                Target::Unsupported => event[8] = Errno::Badf as u8,
            }
            self.memory.write_array(output, count.into(), &event)?;
            count += 1;
        }
        Ok(count)
    }
}

fn fill_random(mut buffer: &mut [u8]) -> io::Result<()> {
    while !buffer.is_empty() {
        // SAFETY: 書き込む範囲は buffer の中
        let count = unsafe { libc::getrandom(buffer.as_mut_ptr().cast(), buffer.len(), 0) };
        match usize::try_from(count) {
            Ok(count) => buffer = &mut buffer[count..],
            Err(_) => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

host_functions! {
    fn w2c_wasi__snapshot__preview1_args_sizes_get(host: &Host, count: u32, size: u32) -> u32 {
        reply(host.args_sizes_get(count, size))
    }

    fn w2c_wasi__snapshot__preview1_args_get(host: &Host, pointers: u32, buffer: u32) -> u32 {
        reply(host.args_get(pointers, buffer))
    }

    fn w2c_wasi__snapshot__preview1_clock_time_get(
        host: &Host,
        id: u32,
        _precision: u64,
        out: u32,
    ) -> u32 {
        reply(host.clock_time_get(id, out))
    }

    fn w2c_wasi__snapshot__preview1_random_get(host: &Host, buffer: u32, len: u32) -> u32 {
        reply(host.random_get(buffer, len))
    }

    fn w2c_wasi__snapshot__preview1_fd_write(
        host: &Host,
        fd: u32,
        iovecs: u32,
        count: u32,
        written: u32,
    ) -> u32 {
        let result = host.fd_write(fd, iovecs, count, written);
        if host.wasi.fork_rejected.get() {
            host.suspend(Event::ForkRejected);
            unreachable!("上限を超えたカーネルは再開されない")
        }
        reply(result)
    }

    fn w2c_wasi__snapshot__preview1_fd_read(
        host: &Host,
        fd: u32,
        iovecs: u32,
        count: u32,
        read: u32,
    ) -> u32 {
        reply(host.fd_read(fd, iovecs, count, read))
    }

    fn w2c_wasi__snapshot__preview1_fd_close(host: &Host, fd: u32) -> u32 {
        reply(host.fd_close(fd))
    }

    fn w2c_wasi__snapshot__preview1_fd_filestat_get(host: &Host, fd: u32, out: u32) -> u32 {
        reply(host.fd_filestat_get(fd, out))
    }

    fn w2c_wasi__snapshot__preview1_fd_prestat_get(host: &Host, fd: u32, out: u32) -> u32 {
        reply(host.fd_prestat_get(fd, out))
    }

    /// `initrd` を読み取り専用で開くだけなので、フラグと権限は見ない
    fn w2c_wasi__snapshot__preview1_path_open(
        host: &Host,
        directory: u32,
        _lookup_flags: u32,
        path: u32,
        len: u32,
        _open_flags: u32,
        _rights: u64,
        _inheriting_rights: u64,
        _fd_flags: u32,
        opened: u32,
    ) -> u32 {
        reply(host.path_open(directory, path, len, opened))
    }

    fn w2c_wasi__snapshot__preview1_poll_oneoff(
        host: &Host,
        input: u32,
        output: u32,
        count: u32,
        events: u32,
    ) -> u32 {
        reply(host.poll_oneoff(input, output, count, events))
    }

    /// ゲストが忙しいときに、約 20 ミリ秒ごとに呼ばれる。別のスレッドは勝手に動くため、
    /// 割り込みを渡すだけでよい
    fn w2c_wasi__snapshot__preview1_sched_yield(host: &Host) -> u32 {
        host.deliver_irqs();
        Ok(0)
    }

    fn w2c_wasi__snapshot__preview1_proc_exit(host: &Host, code: u32) {
        host.suspend(Event::Exit(code));
        unreachable!("終了したカーネルは再開されない")
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;
    use crate::handle::{Handle, Irq};
    use crate::memory::Memory;

    const SIZE: u32 = 65536;

    fn host() -> Host {
        Host::new(
            Memory::new(1, 1).unwrap(),
            Handle::new().unwrap(),
            Wasi::new(b"console=hvc0".to_vec(), b"0123456789".to_vec()),
        )
    }

    fn put(host: &Host, address: u32, words: &[u32]) {
        for (index, word) in (0..).zip(words) {
            host.memory
                .write_array(address, index, &word.to_le_bytes())
                .unwrap();
        }
    }

    fn bytes(host: &Host, address: u32, len: usize) -> Vec<u8> {
        let mut bytes = vec![0; len];
        host.memory.read(address, &mut bytes).unwrap();
        bytes
    }

    #[test]
    fn passes_the_arguments() {
        let host = host();
        host.args_sizes_get(0, 4).unwrap();
        assert_eq!(host.memory.read_u32(0_u32), Ok(2));
        assert_eq!(host.memory.read_u32(4_u32), Ok(21));
        host.args_get(0, 100).unwrap();
        assert_eq!(host.memory.read_u32(0_u32), Ok(100));
        assert_eq!(host.memory.read_u32(4_u32), Ok(108));
        assert_eq!(bytes(&host, 100, 21), b"vmlinux\0console=hvc0\0");
    }

    #[test]
    fn reads_the_initrd_once() {
        let host = host();
        host.memory.write(0_u32, b"initrd!").unwrap();
        assert_eq!(host.path_open(3, 0, 7, 16), Err(Errno::Noent));
        assert_eq!(host.path_open(3, 1, 6, 16), Err(Errno::Noent));
        assert_eq!(host.path_open(1, 0, 6, 16), Err(Errno::Notdir));
        assert_eq!(host.path_open(5, 0, 6, 16), Err(Errno::Badf));
        host.path_open(3, 0, 6, 16).unwrap();
        assert_eq!(host.memory.read_u32(16_u32), Ok(INITRD));

        host.fd_filestat_get(INITRD, 32).unwrap();
        let stat = bytes(&host, 32, 64);
        assert_eq!(
            (stat[16], stat[24], stat[32]),
            (FILETYPE_REGULAR_FILE, 1, 10)
        );

        put(&host, 0, &[100, 4, 104, 100]);
        host.fd_read(INITRD, 0, 2, 16).unwrap();
        assert_eq!(host.memory.read_u32(16_u32), Ok(10));
        assert_eq!(bytes(&host, 100, 10), b"0123456789");
        host.fd_read(INITRD, 0, 1, 16).unwrap();
        assert_eq!(host.memory.read_u32(16_u32), Ok(0));

        // 失敗したら、読む位置も戻さない
        host.memory.write(200_u32, b"initrd").unwrap();
        assert_eq!(host.path_open(3, 200, 6, u32::MAX), Err(Errno::Fault));
        host.fd_read(INITRD, 0, 1, 16).unwrap();
        assert_eq!(host.memory.read_u32(16_u32), Ok(0));
        host.path_open(3, 200, 6, 16).unwrap();
        host.fd_read(INITRD, 0, 1, 16).unwrap();
        assert_eq!(host.memory.read_u32(16_u32), Ok(4));

        host.fd_close(INITRD).unwrap();
        assert_eq!(host.fd_close(INITRD), Err(Errno::Badf));
        assert_eq!(host.fd_read(INITRD, 0, 1, 16), Err(Errno::Badf));
        assert_eq!(host.fd_filestat_get(INITRD, 32), Err(Errno::Badf));
    }

    #[test]
    fn console_goes_through_the_handle() {
        let host = host();
        host.memory.write(100_u32, b"hello").unwrap();
        put(&host, 0, &[100, 2, 102, 3]);
        host.fd_write(STDOUT, 0, 2, 16).unwrap();
        assert_eq!(host.memory.read_u32(16_u32), Ok(5));
        host.fd_write(STDERR, 0, 1, 16).unwrap();
        assert_eq!(host.handle.console_tail(), b"hello");
        assert_eq!(host.wasi.panic_text(), "he");
        assert_eq!(host.fd_write(STDIN, 0, 1, 16), Err(Errno::Badf));

        put(&host, 0, &[200, 3]);
        assert_eq!(host.fd_read(STDIN, 0, 1, 16), Err(Errno::Again));
        host.handle.console_input(b"abcd");
        host.fd_read(STDIN, 0, 1, 16).unwrap();
        assert_eq!(bytes(&host, 200, 4), b"abc\0");
        host.fd_read(STDIN, 0, 1, 16).unwrap();
        assert_eq!(host.memory.read_u32(16_u32), Ok(1));
    }

    #[test]
    fn a_rejected_fork_is_found_in_the_console() {
        let write = |host: &Host, text: &[u8]| {
            host.memory.write(100_u32, text).unwrap();
            put(host, 0, &[100, text.len() as u32]);
            host.fd_write(STDOUT, 0, 1, 16).unwrap();
            host.wasi.fork_rejected.take()
        };
        let line = b"[    1.0] cgroup: fork rejected by pids controller in /commands\n";
        let end = b"[    1.0] ".len() + FORK_REJECTED.len();
        for split in 0..line.len() {
            let host = host();
            assert_eq!(write(&host, &line[..split]), split >= end, "{split}");
            assert_eq!(write(&host, &line[split..]), split < end, "{split}");
            assert!(!write(&host, b"next\n"));
        }
        // 1 バイトずつ書かれても、1 度だけ見つける
        let host = host();
        let found = line.iter().filter(|byte| write(&host, &[**byte])).count();
        assert_eq!(found, 1);
        assert!(!write(&host, b"cgroup: fork rejected by nobody in /\n"));
    }

    #[test]
    fn random_fills_only_the_range() {
        let host = host();
        host.random_get(8, 1000).unwrap();
        let data = bytes(&host, 0, 1024);
        assert_eq!(data[..8], [0; 8]);
        assert_eq!(data[1008..], [0; 16]);
        assert!(
            data[8..1008]
                .chunks(100)
                .all(|chunk| chunk.iter().any(|byte| *byte != 0))
        );
    }

    #[test]
    fn clocks_advance() {
        let host = host();
        host.clock_time_get(1, 0).unwrap();
        host.clock_time_get(1, 8).unwrap();
        host.clock_time_get(CLOCK_REALTIME, 16).unwrap();
        let time = |index| u64::from_le_bytes(host.memory.read_array(0_u32, index).unwrap());
        assert!(time(0) <= time(1));
        assert!(time(2) > 1_700_000_000_000_000_000);
        assert_eq!(host.clock_time_get(4, 0), Err(Errno::Inval));
    }

    /// 標準入力と、`timeout` ナノ秒後の時計を待つ。起きたイベントの userdata を返す
    fn poll(host: &Host, timeout: u64) -> Vec<u8> {
        let mut subscriptions = [0; 96];
        subscriptions[0] = 1;
        subscriptions[8] = EVENT_FD_READ;
        subscriptions[48] = 2;
        subscriptions[48 + 16] = 1;
        subscriptions[48 + 24..][..8].copy_from_slice(&timeout.to_le_bytes());
        host.memory.write(0_u32, &subscriptions).unwrap();
        host.poll_oneoff(0, 200, 2, 400).unwrap();
        let count = host.memory.read_u32(400_u32).unwrap();
        (0..count)
            .map(|index| bytes(host, 200 + 32 * index, 1)[0])
            .collect()
    }

    #[test]
    fn poll_waits_for_the_clock_or_input() {
        const FOREVER: u64 = u64::MAX;
        let host = host();
        assert_eq!(poll(&host, 0), [2]);
        let start = Instant::now();
        assert_eq!(poll(&host, 20_000_000), [2]);
        assert!(start.elapsed() >= Duration::from_millis(20));

        let handle = host.handle.clone();
        let thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            handle.console_input(b"xyz");
        });
        // 入力と知らせは別々に届くため、イベントがないまま起きてもよい
        while poll(&host, FOREVER) != [1] {}
        assert_eq!(bytes(&host, 216, 1), [3]);
        thread.join().unwrap();
    }

    #[test]
    fn irq_reaches_the_kernel_word() {
        const WORD: u32 = 1000;
        let host = host();
        // 起動の前に届いた物は、起動してから渡す
        host.handle.raise_irq(Irq::Console);
        host.clock_time_get(1, 0).unwrap();
        host.set_irq_word(WORD.into());
        put(&host, WORD, &[1 << 6]);
        assert!(poll(&host, u64::MAX).is_empty());
        assert_eq!(host.memory.read_u32(WORD), Ok(1 << 6 | 1 << 1));

        // カーネルが処理していない割り込みがあれば待たない
        put(&host, WORD, &[1 << 6]);
        assert!(poll(&host, u64::MAX).is_empty());

        // 計算中のゲストには、時計を読むときに届く
        put(&host, WORD, &[0]);
        host.handle.raise_irq(Irq::Console);
        host.clock_time_get(1, 0).unwrap();
        assert_eq!(host.memory.read_u32(WORD), Ok(1 << 1));
    }

    #[test]
    fn invalid_values_are_errors() {
        const NEAR_END: u32 = SIZE - 2;
        let fault = Err(Errno::Fault);
        let host = host();
        host.memory.write(0_u32, INITRD_NAME).unwrap();
        for bad in [NEAR_END, SIZE, u32::MAX] {
            assert_eq!(host.args_sizes_get(bad, 0), fault);
            assert_eq!(host.args_sizes_get(8, bad), fault);
            assert_eq!(host.args_get(bad, 8), fault);
            assert_eq!(host.args_get(8, bad), fault);
            assert_eq!(host.clock_time_get(0, bad), fault);
            assert_eq!(host.random_get(bad, 8), fault);
            assert_eq!(host.fd_write(1, bad, 1, 8), fault);
            assert_eq!(host.fd_read(4, bad, 1, 8), fault);
            assert_eq!(host.fd_filestat_get(0, bad), fault);
            assert_eq!(host.fd_prestat_get(3, bad), fault);
            assert_eq!(host.path_open(3, bad, 6, 8), fault);
            assert_eq!(host.path_open(3, 0, 6, bad), fault);
            assert_eq!(host.poll_oneoff(bad, 200, 1, 400), fault);
            // 時計が 0 の subscription は、すぐにイベントになる
            assert_eq!(host.poll_oneoff(1000, bad, 1, 400), fault);
            assert_eq!(host.poll_oneoff(1000, 200, 1, bad), fault);

            // 中身のアドレスが悪い iovec
            put(&host, 500, &[bad, 8]);
            assert_eq!(host.fd_write(1, 500, 1, 8), fault);
            assert_eq!(host.fd_read(4, 500, 1, 8), fault);
        }
        assert_eq!(host.random_get(0, u32::MAX), fault);
        put(&host, 500, &[0, u32::MAX]);
        assert_eq!(host.fd_write(1, 500, 1, 8), fault);

        for count in [0, MAX_SUBSCRIPTIONS + 1, u32::MAX] {
            assert_eq!(host.poll_oneoff(0, 200, count, 400), Err(Errno::Inval));
        }
        assert_eq!(host.fd_write(1, 0, u32::MAX, 8), Err(Errno::Inval));
        assert_eq!(host.fd_read(0, 0, u32::MAX, 8), Err(Errno::Inval));
        for fd in [5, u32::MAX] {
            assert_eq!(host.fd_read(fd, 0, 1, 8), Err(Errno::Badf));
            assert_eq!(host.fd_write(fd, 0, 1, 8), Err(Errno::Badf));
            assert_eq!(host.fd_close(fd), Err(Errno::Badf));
            assert_eq!(host.fd_filestat_get(fd, 8), Err(Errno::Badf));
            assert_eq!(host.fd_prestat_get(fd, 8), Err(Errno::Badf));
        }
    }
}
