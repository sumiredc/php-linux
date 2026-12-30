//! ゲストの命令から aarch64 の機械語への変換と、検証。どちらの CPU でも動く。
// libfuzzer: -max_len=400
// JIT のうち unsafe なコードは通らず、比較の値も、命令を作る変異には要らない。省くと 10 倍以上速い
// cargo-fuzz: --sanitizer none --no-trace-compares
#![no_main]

use libfuzzer_sys::{fuzz_mutator, fuzz_target, fuzzer_mutate};
use php_linux_fuzz::{alloc, jit};
use sandbox_jit::fuzzing::Cpu;

#[global_allocator]
static ALLOC: alloc::Counting = alloc::Counting;

fuzz_target!(init: jit::set_up(), |data: &[u8]| jit::check(Cpu::Aarch64, data));

fuzz_mutator!(|data: &mut [u8], size: usize, max_size: usize, seed: u32| {
    jit::mutate(data, size, max_size, seed, fuzzer_mutate)
});
