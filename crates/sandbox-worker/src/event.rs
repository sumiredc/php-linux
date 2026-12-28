use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd};
use std::ptr;
use std::time::Duration;

/// 立てるか下ろすかだけの eventfd。立っている間は読み取り可能になり、`poll` で待てる。
pub(crate) struct Event(File);

impl Event {
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: 引数に条件はない
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: 今作った fd で、他に持つ者はいない
        Ok(Self(unsafe { File::from_raw_fd(fd) }))
    }

    pub(crate) fn set(&self) {
        // 失敗するのは、書いた回数が上限に達していて、既に立っているときだけ
        let _ = (&self.0).write(&1_u64.to_ne_bytes());
    }

    pub(crate) fn clear(&self) {
        // 失敗するのは、立っていないときだけ
        let _ = (&self.0).read(&mut [0; 8]);
    }

    /// 立つか、`timeout` が経つまで待ち、立っているかを返す。`None` なら期限はない。
    /// シグナルが届くと、どちらでもないのに戻ることがある。
    pub(crate) fn wait(&self, timeout: Option<Duration>) -> bool {
        let timeout = timeout.map(|timeout| libc::timespec {
            tv_sec: timeout.as_secs().try_into().unwrap_or(libc::time_t::MAX),
            tv_nsec: timeout.subsec_nanos().into(),
        });
        let mut fd = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout = timeout.as_ref().map_or(ptr::null(), ptr::from_ref);
        // SAFETY: どのポインタも、呼び出しの間は有効。シグナルマスクは変えない
        if unsafe { libc::ppoll(&mut fd, 1, timeout, ptr::null()) } < 0 {
            let error = io::Error::last_os_error();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted, "ppoll: {error}");
            return false;
        }
        fd.revents != 0
    }
}

impl AsFd for Event {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
