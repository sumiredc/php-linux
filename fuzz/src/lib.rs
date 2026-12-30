//! 対象が共有する物。対象は `src/bin/` に 1 つずつ置く。

pub mod alloc;
pub mod frames;
pub mod jit;
pub mod usage;
pub mod verifier;

/// カーネルとリンクする対象の、AddressSanitizer の指定。
///
/// ワーカーはタスクのスタックを自分で切り替え、アクセス違反も自分で trap にする。既定のままだと、AddressSanitizer が
/// どちらも先に処理してしまう。
#[macro_export]
macro_rules! kernel_asan_options {
    () => {
        #[unsafe(no_mangle)]
        extern "C" fn __asan_default_options() -> *const std::ffi::c_char {
            c"detect_stack_use_after_return=0:handle_segv=0".as_ptr()
        }
    };
}
