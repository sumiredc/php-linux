//! PHP → ワーカーのフレームの解読。
// libfuzzer: -max_len=4096
#![no_main]

use libfuzzer_sys::fuzz_target;
use php_linux_fuzz::{alloc, frames};
use sandbox_proto::Request;

#[global_allocator]
static ALLOC: alloc::Counting = alloc::Counting;

fuzz_target!(|data: &[u8]| frames::check::<Request>(data));
