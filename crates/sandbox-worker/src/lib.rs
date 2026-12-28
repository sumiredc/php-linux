//! wasm2c で変換したカーネルを動かすための土台。
//!
//! `kernel/include/wasm-rt.h` が求めるランタイム (線形メモリ、関数テーブル、trap) と、
//! 変換後の C を動かすガードページ付きのスタックを持つ。
//!
//! ```no_run
//! use sandbox_worker::{Memory, Runtime, Stack, Step, Task};
//!
//! let runtime = Runtime::new()?;
//! let memory = Memory::new(2048, 2048)?;
//! // SAFETY: 途中で捨てられて困る値をスタックに置かない
//! let mut task = unsafe {
//!     Task::<u32>::new(Stack::new(512 * 1024)?, |suspender| {
//!         // ここから変換後の C を呼ぶ
//!         suspender.suspend(1);
//!     })
//! };
//! while let Step::Yield(_) = runtime.resume(&mut task, &memory) {}
//! # Ok::<(), std::io::Error>(())
//! ```
//!
//! trap は、スタックの中身をデストラクターを動かさずに捨てる。そのため、trap しうる所では、
//! ロックを持たず、malloc などの libc の処理の途中でもないこと。C から呼ばれる関数を
//! [`host_functions!`] で定義すれば、その本体では trap が起きない。

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    target_endian = "little"
)))]
compile_error!("sandbox-worker は x86_64 と aarch64 の Linux だけに対応する");

mod host;
mod mapping;
mod memory;
mod table;
mod task;
mod trap;

#[doc(hidden)]
pub use host::host_call;
pub use memory::{Memory, RawMemory, WASM_PAGE_SIZE};
pub use table::{RawFuncRef, RawFuncRefTable};
pub use task::{Stack, Step, Suspender, Task};
pub use trap::{Runtime, Trap};
