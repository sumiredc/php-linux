//! カーネルが kwemu (ゲスト CPU の模倣) を呼ぶ 4 つの関数を差し替えて、JIT につなぐ (PRD §5.4)。
//!
//! 変換後の C の定義は `kernel/hook.sh` が `kwemu_*` に改名し、呼び出しは元の名前のまま、ここへ届く。
//! JIT を使わない VM でも通り、元の関数をそのまま呼ぶ。
//!
//! 排他モニタ (LDXR と STXR) は、カーネルが例外からの復帰として `kw_run` の前に閉じる。JIT は kwemu と同じモニタを使う
//! ため、ここでは何もしない。

use std::cell::Cell;
use std::io;

#[cfg(target_arch = "aarch64")]
pub use sandbox_jit::host_extensions;
pub use sandbox_jit::{Features as JitFeatures, Settings as JitSettings, Stats as JitStats};
use sandbox_jit::{Flush, Guest, contract};

use crate::host::call_c;
use crate::memory::Memory;
use crate::vm::{Event, Host, RawKernel};
use crate::{Trap, host_functions};

unsafe extern "C" {
    fn w2c_kernel_kw_abi_version(kernel: *mut RawKernel) -> u32;
    fn kwemu_kw_run(kernel: *mut RawKernel, cpu: u64, regs: u64) -> u32;
    // 次の 2 つは、変換前の最適化で cpu の引数が消えている
    fn kwemu_kw_set_pgd(kernel: *mut RawKernel, pgd: u64);
    fn kwemu_kw_flush_tlb_all(kernel: *mut RawKernel);
    fn kwemu_kw_flush_tlb_range(kernel: *mut RawKernel, cpu: u64, start: u64, end: u64);
}

/// JIT を使う VM の状態
pub(crate) struct Jit {
    jit: sandbox_jit::Jit,
    /// カーネルが最後に `kw_set_pgd` に渡した値
    pgd: Cell<Option<u64>>,
    /// [`Contract`] の照合が済んだ
    checked: Cell<bool>,
    /// ゲストで有効な拡張を調べ終えた。それまでは、全て kwemu に任せる
    prepared: Cell<bool>,
}

impl Jit {
    /// 実行できるメモリもここで確保する。
    pub(crate) fn new(settings: JitSettings) -> io::Result<Self> {
        Ok(Self {
            jit: sandbox_jit::Jit::new(settings)?,
            pgd: Cell::default(),
            checked: Cell::default(),
            prepared: Cell::default(),
        })
    }
}

/// 差し替えた関数を、JIT を使う VM が通った回数
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JitCalls {
    pub run: u64,
    pub set_pgd: u64,
    pub flush_all: u64,
    pub flush_range: u64,
}

/// kwemu の版を確かめる。カーネルを起動する前に呼ぶ。
///
/// # Safety
///
/// `kernel` は、instantiate の済んだ物であること。
pub(crate) unsafe fn check_version(kernel: *mut RawKernel) -> Result<(), &'static str> {
    // SAFETY: 呼び出し側の条件による
    match unsafe { w2c_kernel_kw_abi_version(kernel) } {
        contract::ABI_VERSION => Ok(()),
        _ => Err("KW_ABI_VERSION が想定と違う"),
    }
}

/// `kw_run` の前後で、`struct kw_cpu` と `struct kw_regs` の配置が想定どおりかを確かめる。
///
/// 配置は変換後の C に定数として埋め込まれていて、直接は読めない。別の方法で分かる値と比べる。
struct Contract<'a> {
    memory: &'a Memory,
    cpu: u64,
    regs: u64,
    budget: u64,
    icount: u64,
}

impl<'a> Contract<'a> {
    fn before(
        memory: &'a Memory,
        irq_word: Option<u64>,
        pgd: Option<u64>,
        cpu: u64,
        regs: u64,
    ) -> Result<Self, &'static str> {
        use contract::*;
        let fits = |address: u64, size, align| {
            address.is_multiple_of(align) && memory.check(address, size).is_ok()
        };
        if !fits(cpu, CPU_SIZE, CPU_ALIGN) || !fits(regs, REGS_SIZE, REGS_ALIGN) {
            return Err("kw_cpu か kw_regs の場所が不正");
        }
        let mut contract = Self {
            memory,
            cpu,
            regs,
            budget: 0,
            icount: 0,
        };
        if irq_word.is_none() || Some(contract.word(cpu + IRQ_PENDING)) != irq_word {
            return Err("kw_cpu の irq_pending が想定と違う");
        }
        let root = contract.word(cpu + PGD);
        let table = contract.word(cpu + PHYS_BASE).checked_add(root);
        if pgd != Some(root) || !table.is_some_and(|table| fits(table, 4096, 4096)) {
            return Err("kw_cpu の phys_base か pgd が想定と違う");
        }
        contract.budget = contract.word(cpu + BUDGET);
        contract.icount = contract.word(cpu + ICOUNT);
        Ok(contract)
    }

    /// `kind` は `kw_run` の戻り値。命令が 1 つも進まず、まだ確かめ切れていなければ false を返す。
    fn after(&self, kind: u32) -> Result<bool, &'static str> {
        use contract::*;
        let half = |offset| self.memory.read_u32(self.cpu + offset).unwrap();
        if kind > KIND_LAST || half(EVENT_KIND) != kind {
            return Err("kw_cpu の ev が想定と違う");
        }
        // 命令を読めなかったときの ev.addr は、pc と同じページを指す
        if kind == KIND_FAULT && half(EVENT_ACCESS) == ACCESS_EXEC {
            let page = |address| self.word(address) >> 12;
            if page(self.cpu + EVENT_ADDRESS) != page(self.regs + PC) {
                return Err("kw_cpu の ev か kw_regs の pc が想定と違う");
            }
        }
        let used = self.budget.wrapping_sub(self.word(self.cpu + BUDGET));
        let retired = self.word(self.cpu + ICOUNT).wrapping_sub(self.icount);
        if used != retired || used > self.budget {
            return Err("kw_cpu の budget か icount が想定と違う");
        }
        Ok(retired > 0)
    }

    /// 範囲は `before` で確かめてある。
    fn word(&self, address: u64) -> u64 {
        u64::from_le_bytes(self.memory.read_array(address, 0).unwrap())
    }
}

/// 契約が違うまま JIT を使うと、ゲストの状態を壊す。VM を止める。
fn violated(host: &Host, text: &'static str) -> Trap {
    host.suspend(Event::Violation(text)); // 二度と再開されない
    Trap::Unreachable
}

/// # Safety
///
/// カーネルから呼ばれた関数に渡された `kernel` であること。
unsafe fn host<'a>(kernel: *mut RawKernel) -> &'a Host {
    // SAFETY: instantiate で渡した Host で、カーネルより長く生きている
    unsafe { &*(*kernel).unkernel.cast::<Host>() }
}

// どれも、元の関数を呼ぶ間は、ロックと借用を持たない (call_c の条件)。
//
// 機械語は、call_c ではなくホスト関数の本体で動かす。検証器が確かめたアクセスは違反にならないため、機械語の中の
// アクセス違反は、ゲストのメモリの範囲で起きても trap にせず、ワーカーの不具合としてプロセスごと終わる

host_functions! {
    fn w2c_kernel_kw_run(kernel: *mut RawKernel, cpu: u64, regs: u64) -> u32 {
        // SAFETY: カーネルが渡した引数を、そのまま使う
        let (host, kwemu) = unsafe {
            (host(kernel), || call_c(|| kwemu_kw_run(kernel, cpu, regs)))
        };
        let Some(Jit { jit, pgd, checked, prepared }) = &host.jit else {
            return Ok(kwemu());
        };
        host.handle.count_jit(|calls| &calls.run);
        // SAFETY: 線形メモリは host と同じだけ生き、動く間は大きさが変わらない。触るのは、このスレッドだけ。
        // cpu と regs は確かめられていないが、Guest が範囲を調べる
        let guest = unsafe {
            let memory = &*host.memory.as_ptr();
            Guest::new(memory.data, memory.size, cpu, regs)
        };
        if checked.get() && !prepared.get() {
            // SAFETY: 契約は確かめた。他は jit.run と同じ
            let ready = unsafe {
                jit.prepare(&guest, kwemu, || call_c(|| kwemu_kw_flush_tlb_all(kernel)))
            };
            prepared.set(ready.map_err(|text| violated(host, text))?);
        }
        #[cfg(all(test, kernel_linked))]
        if prepared.get()
            && let Some(test) = differential::TEST.take()
        {
            test(&differential::Lab::new(kernel, host, cpu));
        }
        let result = if prepared.get() {
            let icount = || {
                let address = cpu.wrapping_add(contract::ICOUNT);
                host.memory.read_array(address, 0).map_or(0, u64::from_le_bytes)
            };
            let before = (icount(), jit.stats());
            // SAFETY: kwemu と同じメモリ。他は上のとおり
            let kind = unsafe { jit.run(&guest, kwemu) };
            let counted = |stats: JitStats| stats.translated.wrapping_add(stats.kwemu);
            debug_assert_eq!(
                counted(jit.stats()).wrapping_sub(counted(before.1)),
                icount().wrapping_sub(before.0),
                "JIT の統計が、カーネルに見せた命令の数と違う"
            );
            Ok(kind)
        } else if checked.get() {
            Ok(jit.pass(&guest, kwemu))
        } else {
            // 契約を確かめ終えるまでは、kw_cpu と kw_regs に触らない
            Contract::before(&host.memory, host.irq_word(), pgd.get(), cpu, regs)
                .and_then(|contract| {
                    let kind = jit.pass(&guest, kwemu);
                    checked.set(contract.after(kind)?);
                    Ok(kind)
                })
        };
        host.handle.set_jit_stats(jit.stats());
        result.map_err(|text| violated(host, text))
    }

    fn w2c_kernel_kw_set_pgd(kernel: *mut RawKernel, pgd: u64) {
        // SAFETY: カーネルが渡した引数を、そのまま使う
        let host = unsafe {
            call_c(|| kwemu_kw_set_pgd(kernel, pgd));
            host(kernel)
        };
        if let Some(jit) = &host.jit {
            host.handle.count_jit(|calls| &calls.set_pgd);
            jit.pgd.set(Some(pgd));
            jit.jit.flush(Flush::AddressSpace(pgd));
        }
        Ok(())
    }

    fn w2c_kernel_kw_flush_tlb_all(kernel: *mut RawKernel) {
        // SAFETY: カーネルが渡した引数を、そのまま使う
        let host = unsafe {
            call_c(|| kwemu_kw_flush_tlb_all(kernel));
            host(kernel)
        };
        if let Some(jit) = &host.jit {
            host.handle.count_jit(|calls| &calls.flush_all);
            jit.jit.flush(Flush::All);
        }
        Ok(())
    }

    fn w2c_kernel_kw_flush_tlb_range(kernel: *mut RawKernel, cpu: u64, start: u64, end: u64) {
        // SAFETY: カーネルが渡した引数を、そのまま使う
        let host = unsafe {
            call_c(|| kwemu_kw_flush_tlb_range(kernel, cpu, start, end));
            host(kernel)
        };
        if let Some(jit) = &host.jit {
            host.handle.count_jit(|calls| &calls.flush_range);
            jit.jit.flush(Flush::Range { start, end });
        }
        Ok(())
    }
}

#[cfg(all(test, kernel_linked))]
mod differential;
#[cfg(any(all(test, kernel_linked), feature = "fuzzing"))]
pub(crate) mod hostile;

#[cfg(all(test, kernel_linked))]
mod tests {
    use super::contract::*;
    use super::*;
    use crate::handle::Handle;
    use crate::vm::tests::{halt, run_entry};
    use crate::vm::{Exit, Halt};

    const CPU: u64 = 1 << 20;
    const REGS: u64 = CPU + CPU_SIZE;
    const IRQ_WORD: u64 = 64;
    const ROOT: u64 = 8192;

    fn put(memory: &Memory, address: u64, value: u64) {
        memory
            .write_array(address, 0, &value.to_le_bytes())
            .unwrap();
    }

    /// 命令を 10 個実行できる状態
    fn prepared() -> Memory {
        let memory = Memory::new(256, 256).unwrap();
        for (offset, value) in [
            (PHYS_BASE, 4096),
            (PGD, ROOT),
            (IRQ_PENDING, IRQ_WORD),
            (BUDGET, 10),
            (ICOUNT, 100),
        ] {
            put(&memory, CPU + offset, value);
        }
        memory
    }

    fn before(memory: &Memory) -> Result<Contract<'_>, &'static str> {
        Contract::before(memory, Some(IRQ_WORD), Some(ROOT), CPU, REGS)
    }

    #[test]
    fn a_different_layout_is_found_before_running() {
        assert!(before(&prepared()).is_ok());
        for (offset, value) in [
            (PHYS_BASE, 1),
            (PHYS_BASE, u64::MAX),
            (PGD, 0),
            (IRQ_PENDING, 0),
        ] {
            let memory = prepared();
            put(&memory, CPU + offset, value);
            assert!(before(&memory).is_err(), "{offset} {value}");
        }
        let memory = prepared();
        for (irq_word, pgd, cpu, regs) in [
            (None, Some(ROOT), CPU, REGS),
            (Some(IRQ_WORD), None, CPU, REGS),
            (Some(IRQ_WORD), Some(ROOT), CPU + 4, REGS),
            (Some(IRQ_WORD), Some(ROOT), memory.size() - 8, REGS),
            (Some(IRQ_WORD), Some(ROOT), CPU, REGS + 8),
            (Some(IRQ_WORD), Some(ROOT), CPU, u64::MAX - 15),
        ] {
            assert!(Contract::before(&memory, irq_word, pgd, cpu, regs).is_err());
        }
    }

    #[test]
    fn a_different_layout_is_found_after_running() {
        // (kind, ev.kind と ev.access, ev.addr, pc, 残りの budget, icount)
        let after = |kind, event: [u32; 2], address, pc, budget, icount| {
            let memory = prepared();
            let contract = before(&memory).unwrap();
            let event = u64::from(event[0]) | u64::from(event[1]) << 32;
            put(&memory, CPU + EVENT_KIND, event);
            put(&memory, CPU + EVENT_ADDRESS, address);
            put(&memory, REGS + PC, pc);
            put(&memory, CPU + BUDGET, budget);
            put(&memory, CPU + ICOUNT, icount);
            contract.after(kind)
        };
        assert_eq!(after(1, [1, 0], 0, 0x5000, 7, 103), Ok(true));
        // 1 つも進んでいなければ、次も確かめる
        assert_eq!(after(2, [2, 2], 0x5fff, 0x5000, 10, 100), Ok(false));
        assert_eq!(after(2, [2, 1], 0x9000, 0x5000, 9, 101), Ok(true));

        assert!(after(1, [2, 0], 0, 0, 7, 103).is_err());
        assert!(after(7, [7, 0], 0, 0, 7, 103).is_err());
        assert!(after(2, [2, 2], 0x6000, 0x5000, 10, 100).is_err());
        assert!(after(1, [1, 0], 0, 0, 7, 100).is_err());
        assert!(after(1, [1, 0], 0, 0, 11, 99).is_err());
    }

    /// どこも指さないアドレス
    const OUTSIDE: u64 = 0xfff0_0000;

    #[test]
    fn a_trap_in_kwemu_ends_the_vm() {
        unsafe extern "C" fn run(kernel: *mut RawKernel) {
            // SAFETY: タスクの中で呼ばれる。範囲外アクセスは trap になる
            unsafe {
                if let Some(jit) = &host(kernel).jit {
                    jit.checked.set(true); // 照合ではなく、kwemu で止める
                }
                w2c_kernel_kw_run(kernel, OUTSIDE, OUTSIDE);
            }
        }
        unsafe extern "C" fn flush(kernel: *mut RawKernel) {
            // SAFETY: 同上
            unsafe { w2c_kernel_kw_flush_tlb_range(kernel, OUTSIDE, 0, 4096) };
        }
        for jit in [false, true] {
            for entry in [run, flush] {
                let handle = Handle::new().unwrap();
                let exit = run_entry(jit, handle, entry);
                assert_eq!(exit, Exit::Trap(Trap::OutOfBounds), "jit: {jit}");
            }
        }
    }

    #[test]
    fn a_broken_contract_ends_the_vm() {
        unsafe extern "C" fn run(kernel: *mut RawKernel) {
            // SAFETY: タスクの中で呼ばれる
            unsafe { w2c_kernel_kw_run(kernel, OUTSIDE, OUTSIDE) };
        }
        let exit = run_entry(true, Handle::new().unwrap(), run);
        assert!(matches!(exit, Exit::Violation(_)), "{exit:?}");
    }

    /// スタックが足りない所から呼ばれても、異常終了しない。
    #[test]
    fn a_stack_overflow_ends_the_vm() {
        #[allow(unconditional_recursion, reason = "スタックを使い切る")]
        unsafe extern "C" fn recurse(kernel: *mut RawKernel) {
            // SAFETY: タスクの中で呼ばれる。範囲が空なので、cpu は使われない
            unsafe {
                w2c_kernel_kw_flush_tlb_range(kernel, OUTSIDE, 0, 0);
                recurse(std::hint::black_box(kernel));
            }
            std::hint::black_box(kernel); // 末尾呼び出しにさせない
        }
        for jit in [false, true] {
            let exit = run_entry(jit, Handle::new().unwrap(), recurse);
            assert_eq!(exit, Exit::Trap(Trap::StackExhausted), "jit: {jit}");
        }
    }

    #[test]
    fn every_flush_reaches_kwemu_and_the_jit() {
        unsafe extern "C" fn flush(kernel: *mut RawKernel) {
            // SAFETY: タスクの中で呼ばれる
            unsafe {
                w2c_kernel_kw_set_pgd(kernel, 0x1234_5000);
                w2c_kernel_kw_flush_tlb_all(kernel);
                w2c_kernel_kw_flush_tlb_range(kernel, OUTSIDE, 0, 0);
                halt(kernel);
            }
        }
        for jit in [false, true] {
            let handle = Handle::new().unwrap();
            let exit = run_entry(jit, handle.clone(), flush);
            assert_eq!(exit, Exit::Halt(Halt::Halt));
            let expected = JitCalls {
                run: 0,
                set_pgd: 1,
                flush_all: 1,
                flush_range: 1,
            };
            let expected = if jit { expected } else { JitCalls::default() };
            assert_eq!(handle.jit_calls(), expected);
        }
    }

    mod code {
        use std::os::unix::process::ExitStatusExt;
        use std::time::Duration;

        use super::*;
        use crate::vm::{Config, Vm};
        use crate::worker::isolation::{MemoryBudget, limit_resources};
        use crate::worker::seccomp::tests::{alone, confined};

        /// ワーカーと同じ順に準備した VM
        fn prepare() -> Vm {
            let config = Config {
                memory_mb: 64,
                cmdline: Vec::new(),
                initrd: Vec::new(),
                image: None,
                jit: Some(JitSettings::default()),
            };
            let budget = MemoryBudget::new(config.memory_mb, true);
            let vm = Vm::new(config, Handle::new().unwrap()).unwrap();
            limit_resources(&budget, Duration::from_secs(600)).unwrap();
            vm
        }

        host_functions! {
            /// ホスト関数の中で、割り込みのワードを `address` として機械語を動かす。kw_run と同じ入り方になる
            fn test_run_code(kernel: *mut RawKernel, address: *const u32, pc: u64) -> u32 {
                // SAFETY: タスクの中で呼ばれる。address は、テストがわざと不正にする他は読める
                Ok(unsafe {
                    let jit = &host(kernel).jit.as_ref().unwrap().jit;
                    u32::from(jit.probe(address, pc))
                })
            }
        }

        /// rlimit と seccomp の下で、タスクのスタックから機械語に入って戻れる。同じ番地に書き直しても動く。
        #[test]
        fn code_runs_inside_the_sandbox() {
            unsafe extern "C" fn entry(kernel: *mut RawKernel) {
                // SAFETY: タスクの中で呼ばれる
                unsafe {
                    for pc in 0..1000 {
                        assert_eq!(test_run_code(kernel, &0, pc), 1);
                    }
                    halt(kernel);
                }
            }
            if alone("jit::tests::code::code_runs_inside_the_sandbox") {
                let status = confined(prepare, |vm| {
                    assert_eq!(vm.run_from(entry).unwrap(), Exit::Halt(Halt::Halt));
                });
                assert_eq!(status.code(), Some(0), "{status}");
            }
        }

        /// ゲストのメモリの範囲でも、trap ではなくワーカーの不具合になる。
        #[test]
        fn a_fault_in_code_ends_the_process() {
            unsafe extern "C" fn entry(kernel: *mut RawKernel) {
                // SAFETY: タスクの中で呼ばれる。予約の中の、アクセスできない番地を読ませる
                unsafe {
                    let start = (*host(kernel).memory.as_ptr()).data;
                    test_run_code(kernel, start.add(OUTSIDE as usize).cast(), 0);
                }
            }
            if alone("jit::tests::code::a_fault_in_code_ends_the_process") {
                let status = confined(prepare, |vm| {
                    let _ = vm.run_from(entry);
                });
                assert_eq!(status.signal(), Some(libc::SIGSEGV), "{status}");
            }
        }
    }
}
