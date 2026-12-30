//! 1 命令だけの機械語を、テストを動かしている CPU で実際に動かす。検証器が通した命令のうち、メモリを使わない計算だけに使う。

use sandbox_jit::fuzzing::Rng;

/// 境目と、浮動小数点の特別な値を多くした値
pub fn value(rng: &mut Rng) -> u64 {
    let edges = [
        0,
        1,
        u64::MAX,
        0x7f,
        0x80,
        1 << 31,
        1 << 63,
        i64::MAX as u64,
        u32::MAX.into(),
        0x7ff0_0000_0000_0000,
        0x7ff8_0000_7fc0_0000,
        0x3ff0_0000_3f80_0000,
    ];
    let random = rng.next();
    match rng.below(4) {
        0 => rng.pick(&edges),
        1 => random >> rng.below(64),
        _ => random,
    }
}

/// 書いてから実行できるようにした領域
pub struct Code(*mut u8);

const LEN: usize = 4096;

impl Code {
    pub fn new() -> Self {
        let (prot, flags) = (
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
        );
        // SAFETY: 新しい領域を作るだけ
        let at = unsafe { libc::mmap(std::ptr::null_mut(), LEN, prot, flags, -1, 0) };
        assert_ne!(at, libc::MAP_FAILED);
        Self(at.cast())
    }

    /// # Safety
    ///
    /// `code` は、`registers` の指す物だけを読み書きし、C の呼び出しの約束を守って戻る
    pub unsafe fn run<T>(&self, code: &[u8], registers: &mut T) {
        assert!(code.len() <= LEN);
        let protect = |prot| {
            // SAFETY: new で作った領域
            assert_eq!(unsafe { libc::mprotect(self.0.cast(), LEN, prot) }, 0);
        };
        protect(libc::PROT_READ | libc::PROT_WRITE);
        // SAFETY: 書ける領域に収まる
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), self.0, code.len()) };
        #[cfg(target_arch = "aarch64")]
        {
            unsafe extern "C" {
                fn __clear_cache(start: *mut u8, end: *mut u8);
            }
            // SAFETY: 書いた範囲
            unsafe { __clear_cache(self.0, self.0.add(code.len())) };
        }
        protect(libc::PROT_READ | libc::PROT_EXEC);
        // SAFETY: 呼び出し側の約束
        unsafe {
            let run: extern "C" fn(*mut T) = std::mem::transmute(self.0);
            run(registers);
        }
    }
}

impl Drop for Code {
    fn drop(&mut self) {
        // SAFETY: new で作った領域
        unsafe { libc::munmap(self.0.cast(), LEN) };
    }
}
