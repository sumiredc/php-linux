//! `kw_emu.h` (ABI 7) のうち、JIT とカーネルのつなぎに使う値。構造体の中の位置は、バイト単位。

pub const ABI_VERSION: u32 = 7;

/// `struct kw_cpu`
pub const CPU_SIZE: u64 = 9 << 20;
pub const CPU_ALIGN: u64 = 8;
pub const PHYS_BASE: u64 = 0;
pub const PGD: u64 = 8;
pub const IRQ_PENDING: u64 = 16;
pub const BUDGET: u64 = 24;
pub const ICOUNT: u64 = 32;
pub const EVENT_KIND: u64 = 40;
pub const EVENT_ACCESS: u64 = 44;
pub const EVENT_ADDRESS: u64 = 48;
pub const EVENT_INSN: u64 = 56;

/// 排他モニタの番地 (8 バイト)。閉じていれば 2^64 - 1。大きさ (4 バイト) は、閉じても残る。
///
/// `kw_emu.h` にはない、kwemu の中だけの値。版ごとに変わりうるため、使う前に [`crate::probe`] で確かめる
pub const MONITOR_ADDRESS: u64 = 72;
pub const MONITOR_SIZE: u64 = 9_427_944;

/// `struct kw_regs`。先頭に X0〜X30 と SP が並ぶ
pub const REGS_SIZE: u64 = 800;
pub const REGS_ALIGN: u64 = 16;
pub const PC: u64 = 256;
pub const NZCV: u64 = 264;
pub const FPCR: u64 = 268;
pub const FPSR: u64 = 272;
pub const THREAD_POINTER: u64 = 280;
pub const VECTORS: u64 = 288;

/// `enum kw_event_kind`
pub const KIND_BUDGET: u32 = 0;
pub const KIND_SYSCALL: u32 = 1;
pub const KIND_FAULT: u32 = 2;
pub const KIND_INTERRUPTED: u32 = 6;
pub const KIND_LAST: u32 = 6;
/// `enum kw_access`
pub const ACCESS_EXEC: u32 = 2;

/// ページテーブルの項目
pub const PTE_VALID: u64 = 1;
pub const PTE_READ: u64 = 1 << 1;
pub const PTE_WRITE: u64 = 1 << 2;
pub const PTE_EXECUTE: u64 = 1 << 3;
pub const PTE_USER: u64 = 1 << 4;
pub const PTE_ACCESSED: u64 = 1 << 6;
pub const PTE_DIRTY: u64 = 1 << 7;
