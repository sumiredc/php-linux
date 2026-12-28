use std::io;
use std::os::fd::AsRawFd;

/// stderr に短い文を書く。読まれないパイプなどで、すぐに書けなければ諦める。
pub(crate) fn log(text: &str) {
    let mut fd = libc::pollfd {
        fd: io::stderr().as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: fd と text は、呼び出しの間は有効。書ける状態のパイプは、PIPE_BUF (4096) 以下の
    // 書き込みを待たせない
    unsafe {
        if libc::poll(&mut fd, 1, 0) == 1 && fd.revents & libc::POLLOUT != 0 {
            libc::write(fd.fd, text.as_ptr().cast(), text.len().min(libc::PIPE_BUF));
        }
    }
}
