//! 乗っ取られたカーネルを演じるテストの、共通の部分。
//!
//! `vm/hostile.rs` は全てのホスト関数、`vsock/hostile.rs` は vsock の状態、`jit/hostile.rs` は JIT につなぐ関数を、
//! 入力のバイト列が決める順番と値で呼ぶ。`cargo test` では乱数と種で、`fuzz/` では libFuzzer が選ぶ入力で動かす。
//!
//! 欠陥は、どれもプロセスの異常終了 (panic かアクセス違反) として現れる。ゲストのメモリの外側は、予約の終わりまでと、
//! 手前の [`GUARD`] バイトにアクセスできない。AddressSanitizer はそこを見ないため、代わりになる。

use std::cell::Cell;

use crate::memory::{Memory, RESERVE_BYTES};

/// 入力を先頭から読む。尽きた後は 0 になる。
pub(crate) struct Input<'a>(Cell<&'a [u8]>);

impl<'a> Input<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self(Cell::new(bytes))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.get().is_empty()
    }

    pub(crate) fn take<const N: usize>(&self) -> [u8; N] {
        let mut value = [0; N];
        let bytes = self.0.get();
        let count = bytes.len().min(N);
        value[..count].copy_from_slice(&bytes[..count]);
        self.0.set(&bytes[count..]);
        value
    }

    pub(crate) fn byte(&self) -> u8 {
        self.take::<1>()[0]
    }

    pub(crate) fn u16(&self) -> u16 {
        u16::from_le_bytes(self.take())
    }

    pub(crate) fn u32(&self) -> u32 {
        u32::from_le_bytes(self.take())
    }

    pub(crate) fn u64(&self) -> u64 {
        u64::from_le_bytes(self.take())
    }

    /// 任意の番地。半分は、足すと桁があふれる物にする
    pub(crate) fn address(&self) -> u64 {
        match self.byte() {
            byte @ ..128 => u64::MAX - u64::from(byte),
            _ => self.u64(),
        }
    }

    /// `limit` より小さい値
    pub(crate) fn below(&self, limit: usize) -> usize {
        usize::from(self.u16()) % limit
    }

    pub(crate) fn pick<T: Copy>(&self, values: &[T]) -> T {
        values[usize::from(self.byte()) % values.len()]
    }

    /// `n` 回に 1 回ほど true になる。0 のバイトでは false
    pub(crate) fn one_in(&self, n: u8) -> bool {
        self.byte() % n == n - 1
    }
}

/// 外から見える結果の要約。同じ入力なら、いつも同じになる
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Digest(u64);

impl Digest {
    pub(crate) fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    pub(crate) fn add(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            let word = u64::from_le_bytes(word) ^ chunk.len() as u64;
            self.0 = (self.0 ^ word)
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .rotate_left(29);
        }
    }
}

/// `memory` の手前の、アクセスできない領域
pub(crate) struct Guard(*mut libc::c_void);

const GUARD: usize = 1 << 20;

impl Guard {
    /// 線形メモリを、手前に [`Guard`] を付けて作る。
    ///
    /// 予約の手前は、普段は空いている。後から作るスタックなどが隣に来ると、負の番地へのアクセスが見つからない。
    /// AddressSanitizer や他のスレッドの確保が先に入っていれば、別の場所に取り直す。
    pub(crate) fn memory(pages: u64, max_pages: u64) -> (Memory, Self) {
        let mut occupied = Vec::new();
        for _ in 0..16 {
            let memory = Memory::new(pages, max_pages).unwrap();
            if let Some(guard) = Self::before(&memory) {
                return (memory, guard);
            }
            // すぐに返すと、同じ場所になる
            occupied.push(memory);
        }
        panic!("線形メモリの手前が空かない");
    }

    fn before(memory: &Memory) -> Option<Self> {
        let range = memory.reservation();
        assert_eq!(range.len(), RESERVE_BYTES);
        let at = (range.start - GUARD) as *mut libc::c_void;
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
        // SAFETY: 空いている所にだけ割り当てる
        let guard = unsafe {
            libc::mmap(
                at,
                GUARD,
                libc::PROT_NONE,
                flags | libc::MAP_FIXED_NOREPLACE,
                -1,
                0,
            )
        };
        (guard == at).then_some(Self(guard))
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: before で得た範囲
        unsafe { libc::munmap(self.0, GUARD) };
    }
}

/// `play` を動かし、fd が増えていないことを確かめる。一部の入力は 2 回動かし、前の入力の状態が残っていないことも確かめる。
pub(crate) fn check(data: &[u8], play: impl Fn(&[u8]) -> Digest) {
    let mut key = Digest::new();
    key.add(data);
    #[cfg(feature = "fuzzing")]
    let fds = lowest_free_fd();
    let first = play(data);
    if key.0.is_multiple_of(8) {
        assert_eq!(first, play(data), "同じ入力の結果が、前と違う");
    }
    // テストでは、他のスレッドも fd を作る
    #[cfg(feature = "fuzzing")]
    {
        // AddressSanitizer の別のスレッドが、メモリの量を調べる間だけ fd を 1 つ使う
        let left = || lowest_free_fd() > fds;
        let left_for_long = (0..100).all(|_| {
            left() && {
                std::thread::sleep(std::time::Duration::from_millis(1));
                true
            }
        });
        assert!(!left_for_long, "fd が残っている");
    }
}

/// 今の fd に漏れがあると、次に作る fd の番号が大きくなる。
#[cfg(feature = "fuzzing")]
fn lowest_free_fd() -> i32 {
    // SAFETY: 作った fd を、すぐに閉じるだけ
    unsafe {
        let fd = libc::eventfd(0, 0);
        assert!(fd >= 0);
        libc::close(fd);
        fd
    }
}

/// AddressSanitizer が覚えている、捨てたフレームの変数の境目を消す。残すと、次に使うタスクの正しいアクセスを、
/// 誤りとみなしうる。
#[cfg(feature = "fuzzing")]
pub(crate) fn forget_frames(stack: std::ops::Range<usize>) {
    unsafe extern "C" {
        fn __asan_unpoison_memory_region(start: *const std::ffi::c_void, len: usize);
    }
    // SAFETY: 呼び出し側の持つスタックで、使う者はいない。中身には触れない
    unsafe {
        __asan_unpoison_memory_region(std::ptr::with_exposed_provenance(stack.start), stack.len());
    }
}

/// ワーカーの不具合によるアクセス違反を、libFuzzer に渡す。[`Runtime::new`](crate::Runtime::new) の後に呼ぶ。
///
/// 製品のハンドラーは、不具合なら既定の動作に戻してプロセスを終わらせる。そのままでは、入力が残らない。
#[cfg(feature = "fuzzing")]
pub(crate) fn relay_faults() {
    use std::ffi::{c_int, c_void};
    use std::sync::OnceLock;
    use std::{mem, ptr};

    type Handler = unsafe extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void);

    // SAFETY: どちらも、正しい sigaction を渡すか、受け取るだけ
    unsafe fn get() -> libc::sigaction {
        unsafe {
            let mut action = mem::zeroed();
            libc::sigaction(libc::SIGSEGV, ptr::null(), &mut action);
            action
        }
    }
    unsafe fn set(action: &libc::sigaction) {
        unsafe { libc::sigaction(libc::SIGSEGV, action, ptr::null_mut()) };
    }

    static PRODUCT: OnceLock<usize> = OnceLock::new();

    unsafe extern "C" fn relay(signal: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
        // SAFETY: relay_faults が控えた製品のハンドラーに、受け取った値をそのまま渡す。他は、シグナルの中で使える関数
        unsafe {
            let product: Handler = mem::transmute(*PRODUCT.get().unwrap());
            product(signal, info, context);
            let mut action = get();
            if action.sa_sigaction == libc::SIG_DFL {
                action.sa_sigaction = libfuzzer as *const () as usize;
                action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                set(&action);
            }
        }
    }

    unsafe extern "C" fn libfuzzer(_: c_int, info: *mut libc::siginfo_t, _: *mut c_void) {
        unsafe extern "C" {
            /// 呼び出しの履歴と入力を残して、プロセスを終える
            fn __sanitizer_print_stack_trace();
        }
        // SAFETY: info はカーネルが渡した物。SIGABRT は libFuzzer が受け取り、入力を残す
        unsafe {
            crate::log::log(&format!("アクセス違反: {:p}\n", (*info).si_addr()));
            __sanitizer_print_stack_trace();
            libc::abort()
        }
    }

    // SAFETY: Runtime::new が設定した物を控え、同じ設定のまま関数だけを替える
    unsafe {
        let mut action = get();
        PRODUCT.get_or_init(|| action.sa_sigaction);
        assert_eq!(Some(&action.sa_sigaction), PRODUCT.get());
        action.sa_sigaction = relay as *const () as usize;
        set(&action);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::Path;

    /// 種と、`count` 個の乱数の入力を動かす。`fuzz/` の対象と同じ入口を、ファジングをしない CI でも通す。
    pub(crate) fn smoke(target: &str, count: u64, run: fn(&[u8])) {
        let seeds = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/seeds");
        let mut seeds: Vec<_> = fs::read_dir(seeds.join(target))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert!(!seeds.is_empty(), "{target} の種がない");
        seeds.sort();
        for seed in seeds {
            run(&fs::read(seed).unwrap());
        }
        let mut random = 0x9e37_79b9_7f4a_7c15;
        let mut bytes = [0; 1024];
        // CI は、最適化した物でも動かす。しない物は、桁あふれなどを見るだけにする
        let count = count / if cfg!(debug_assertions) { 20 } else { 1 };
        for _ in 0..count {
            fill_random(&mut random, &mut bytes);
            run(&bytes);
        }
    }

    pub(crate) fn fill_random(state: &mut u64, bytes: &mut [u8]) {
        for chunk in bytes.chunks_mut(8) {
            *state ^= *state << 13;
            *state ^= *state >> 7;
            *state ^= *state << 17;
            chunk.copy_from_slice(&state.to_le_bytes()[..chunk.len()]);
        }
    }
}
