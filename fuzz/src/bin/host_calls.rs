//! 乗っ取られたカーネルからの、全てのホスト関数の呼び出しの列。
// libfuzzer: -max_len=2048 -malloc_limit_mb=4
#![no_main]

use libfuzzer_sys::fuzz_target;
use php_linux_fuzz::alloc;

#[global_allocator]
static ALLOC: alloc::Counting = alloc::Counting;

php_linux_fuzz::kernel_asan_options!();

fuzz_target!(|data: &[u8]| {
    let ((), peak) = alloc::peak_during(|| sandbox_worker::fuzzing::host_calls(data));
    assert!(peak <= 16 << 20, "{peak} バイトを確保した");
});
