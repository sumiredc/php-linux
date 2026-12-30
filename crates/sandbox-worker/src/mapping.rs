use std::io;
use std::ops::Range;
use std::ptr::{self, NonNull};

/// アドレス空間の予約。確保した時点ではどこにもアクセスできない。
pub(crate) struct Mapping {
    base: NonNull<u8>,
    len: usize,
}

impl Mapping {
    pub(crate) fn reserve(len: usize) -> io::Result<Self> {
        // SAFETY: 場所を指定しない新しい割り当てなので、既存のメモリに影響しない
        let base = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let base = NonNull::new(base.cast()).expect("mmap は 0 番地を返さない");
        Ok(Self { base, len })
    }

    /// 予約の一部を読み書き可能にする。初めて触れるまで中身は 0。
    pub(crate) fn allow(&self, offset: usize, len: usize) -> io::Result<()> {
        assert!(offset.checked_add(len).is_some_and(|end| end <= self.len));
        // SAFETY: 範囲は上で確かめた通り、自分の予約の中にある
        unsafe { allow(self.base.as_ptr().add(offset), len) }
    }

    /// 全体の中身を捨て、メモリを返す。読み書きできる所は、次に触れると 0 になる。
    pub(crate) fn clear(&self) {
        // SAFETY: reserve で得た範囲そのもの。中身を使う者がいないことは、Drop と同じく呼び出し側が保つ
        let result =
            unsafe { libc::madvise(self.base.as_ptr().cast(), self.len, libc::MADV_DONTNEED) };
        // 失敗するのは mlock した所だけ。残ったまま使い回さない
        assert_eq!(result, 0, "{}", io::Error::last_os_error());
    }

    pub(crate) fn base(&self) -> NonNull<u8> {
        self.base
    }

    pub(crate) fn range(&self) -> Range<usize> {
        let start = self.base.as_ptr() as usize;
        start..start + self.len
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: reserve で得た範囲そのもの。借用は self より長く生きない
        unsafe { libc::munmap(self.base.as_ptr().cast(), self.len) };
    }
}

/// # Safety
///
/// 範囲の全体が、呼び出し側の持つ [`Mapping`] の中にあること。
pub(crate) unsafe fn allow(start: *mut u8, len: usize) -> io::Result<()> {
    // SAFETY: 呼び出し側の条件による。権限を広げるだけで、中身は変わらない
    match unsafe { libc::mprotect(start.cast(), len, libc::PROT_READ | libc::PROT_WRITE) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}
