//! wasm2c で変換したカーネルを動かすホスト。
//!
//! ```no_run
//! use sandbox_worker::{Config, Exit, Halt, Handle, Vm};
//!
//! let handle = Handle::new()?;
//! let shared = handle.clone();
//! let config = Config {
//!     memory_mb: 128,
//!     cmdline: std::fs::read("kernel/out/cmdline")?,
//!     initrd: std::fs::read("kernel/out/initrd")?,
//!     image: None,
//!     jit: None,
//! };
//! // メモリの確保と実行は、同じスレッドで行う
//! let vm = std::thread::spawn(move || Vm::new(config, shared)?.run());
//! handle.console_input(b"uname -a; poweroff -f\n");
//! assert_eq!(vm.join().unwrap()?, Exit::Halt(Halt::PowerOff));
//! # Ok::<(), std::io::Error>(())
//! ```
//!
//! 実行ファイル `php-linux-worker` の中身は [`worker`] にある。
//!
//! ゲストのプログラムとは [`Handle::connect`] の vsock で通信し、コマンドは [`session`] で実行する。
//!
//! 下の層は、`kernel/include/wasm-rt.h` が求めるランタイム (線形メモリ、関数テーブル、trap) と、
//! 変換後の C を動かすガードページ付きのスタック ([`Task`])。カーネルのタスク 1 つを
//! [`Task`] 1 つで動かし、タスクの切り替えでは必ず [`Vm::run`] のループに戻る。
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

mod block;
mod devices;
mod event;
mod handle;
mod host;
#[cfg(any(all(test, kernel_linked), feature = "fuzzing"))]
mod hostile;
mod jit;
mod log;
mod mapping;
mod memory;
pub mod session;
mod table;
mod task;
mod trap;
mod vm;
mod vsock;
mod wasi;
pub mod worker;

/// `fuzz/` の対象が呼ぶ入口。製品のビルドにはない (実行ファイルは、この機能ではビルドできない)。
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing {
    pub use crate::jit::hostile::run as host_jit;
    pub use crate::vm::hostile::run as host_calls;
    pub use crate::vsock::hostile::run as vsock;
}

pub use block::{Image, ImageError};
pub use handle::{Handle, Irq};
#[doc(hidden)]
pub use host::{call_c, host_call};
#[cfg(target_arch = "aarch64")]
#[doc(hidden)]
pub use jit::host_extensions;
pub use jit::{JitCalls, JitFeatures, JitSettings, JitStats};
pub use memory::{Memory, OutOfRange, RawMemory, WASM_PAGE_SIZE};
pub use table::{RawFuncRef, RawFuncRefTable};
pub use task::{Stack, Step, Suspender, Task};
pub use trap::{Runtime, Trap};
pub use vm::{Config, Exit, Halt, Vm};
pub use vsock::VsockStream;
