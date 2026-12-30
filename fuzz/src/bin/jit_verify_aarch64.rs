//! 変えた aarch64 の機械語と任意のバイト列 → 検証器 → 通れば解釈器。どちらの CPU でも動く。
// libfuzzer: -max_len=6000
// 省く理由は jit_translate_aarch64.rs と同じ
// cargo-fuzz: --sanitizer none --no-trace-compares
#![no_main]

use libfuzzer_sys::{fuzz_mutator, fuzz_target, fuzzer_mutate};
use php_linux_fuzz::verifier;
use sandbox_jit::fuzzing::Cpu;

const CPU: Cpu = Cpu::Aarch64;

fuzz_target!(init: verifier::set_up(), |data: &[u8]| verifier::check(CPU, data));

fuzz_mutator!(|data: &mut [u8], size: usize, max_size: usize, seed: u32| {
    verifier::mutate(CPU, data, size, max_size, seed, fuzzer_mutate)
});
