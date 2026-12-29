//! 共通コードを、手書きの短いブロックで動かす。
#![cfg(target_arch = "x86_64")]

use std::ptr;

use super::*;
use crate::block::LinkRef;
use crate::code::{CodeArea, LINKS};
use crate::insn::Reg;
use crate::state::{EPOCH_ENTRIES, LINKED_ENTRIES};

const BUDGET_GIVEN: i64 = 1000;

/// 割り込みのワードを持つ領域
struct Machine {
    area: CodeArea,
    interrupt: Box<u32>,
}

/// 戻った理由と、`exit_pc`
type End = (u64, u64);

fn end(reason: ExitReason, pc: u64) -> End {
    (reason as u64, pc)
}

impl Machine {
    fn new() -> Self {
        let mut machine = Self {
            area: CodeArea::new().unwrap(),
            interrupt: Box::new(0),
        };
        machine.area.state().interrupt_word = &raw const *machine.interrupt as u64;
        machine
    }

    fn place(&mut self, block: Block) -> u64 {
        // SAFETY: 検証器の代わりに、このファイルで正しく書く
        unsafe { self.area.place_unverified(0, &block.finish()) }
            .unwrap()
            .code
    }

    fn run(&mut self, code: u64) -> End {
        // SAFETY: 渡すのは、捨てていないブロックだけ
        assert_eq!(unsafe { self.area.run(code, BUDGET_GIVEN) }, BUDGET_GIVEN);
        let state = self.area.state();
        (state.exit_reason, state.exit_pc)
    }

    /// `pc` の機械語を、ジャンプキャッシュに入れる。
    fn cache(&mut self, pc: u64, code: u64, second: bool) {
        let state = self.area.state();
        let page = state::epoch_entry(pc >> 12);
        state.epochs[page] = state::epoch(7);
        let way = if second { state::JUMP_SECOND_WAY } else { 0 };
        state.jump_cache[state::jump_entry(pc) ^ way] = JumpEntry {
            tag: state::jump_tag(pc, state::epoch(7)).unwrap(),
            code,
        };
    }

    fn dispatch(&mut self, pc: u64) -> End {
        let mut block = Block::default();
        block.asm.set(ARGUMENT, pc);
        block.jump(Stub::Dispatch);
        let code = self.place(block);
        self.run(code)
    }
}

/// 手書きのブロック
#[derive(Default)]
struct Block {
    asm: Assembler,
    stubs: Vec<StubRef>,
    links: Vec<LinkRef>,
}

impl Block {
    fn jump(&mut self, stub: Stub) {
        let at = self.asm.jump();
        self.stubs.push(StubRef { at, stub });
    }

    /// 変換器が作る連結と同じ形: MOV ECX, 番号; JMP [R15 + RCX * 8]
    fn link(&mut self, pc: u64) {
        self.asm.set(ARGUMENT, u64::from(u32::MAX));
        let at = self.asm.position() - 4;
        self.links.push(LinkRef { at, pc });
        self.asm.jump_indirect(Inst::JumpMemory {
            mem: indexed(ARGUMENT, Scale::Eight, 0),
        });
    }

    fn exit(reason: ExitReason, pc: u64) -> Self {
        let mut block = Self::default();
        block.leave(reason, pc);
        block
    }

    fn leave(&mut self, reason: ExitReason, pc: u64) {
        self.asm.set(REASON, reason as u64);
        self.asm.set(ARGUMENT, pc);
        self.jump(Stub::Exit);
    }

    fn finish(self) -> Translation {
        Translation {
            code: self.asm.finish(),
            stubs: self.stubs,
            links: self.links,
            ..Translation::default()
        }
    }
}

const TARGET: u64 = 0x40_1238;
/// 飛び先に着いた印
const ARRIVED: u64 = 0xabcd;

fn arrived() -> End {
    end(ExitReason::Syscall, ARRIVED)
}

/// 無条件の分岐と RET の直後は INT3。
#[test]
fn speculation_stops_after_jumps() {
    use crate::x86::decode::{Flow, decode};
    let code = common().code;
    let (mut at, mut left) = (0, 0);
    while at < code.len() {
        let decoded = decode(&code, at).unwrap();
        at = decoded.end;
        if matches!(decoded.flow(), Flow::Jump(_) | Flow::Indirect) {
            left += 1;
            assert_eq!(decode(&code, at).unwrap().inst, Inst::Breakpoint, "{at}");
        }
    }
    assert!(left > 10, "{left}");
}

#[test]
fn exit_reports_the_reason_and_the_pc() {
    let mut machine = Machine::new();
    let pc = 0x7f12_3456_789a_bcde;
    let code = machine.place(Block::exit(ExitReason::Syscall, pc));
    assert_eq!(machine.run(code), end(ExitReason::Syscall, pc));
}

#[test]
fn the_budget_is_returned() {
    let mut machine = Machine::new();
    let mut block = Block::default();
    block.asm.alu_immediate(AluOp::Sub, BUDGET, 3);
    block.leave(ExitReason::Syscall, 0);
    let code = machine.place(block);
    for (given, left) in [(10, 7), (1, -2), (i64::MAX, i64::MAX - 3)] {
        // SAFETY: 置いたばかりのブロック
        assert_eq!(unsafe { machine.area.run(code, given) }, left);
    }
}

#[test]
fn simple_stubs_pass_on_their_argument() {
    let mut machine = Machine::new();
    for (stub, reason) in [
        (Stub::Budget, ExitReason::Budget),
        (Stub::LoopInterrupt, ExitReason::LoopInterrupt),
        (Stub::Miss, ExitReason::Miss),
        (Stub::Step, ExitReason::Step),
    ] {
        let mut block = Block::default();
        let at = block.asm.code_address(ARGUMENT);
        block.asm.patch(at, 0);
        block.jump(stub);
        let code = machine.place(block);
        assert_eq!(machine.run(code), end(reason, code), "{stub:?}");
    }
}

/// ブロックの始まりでは、ゲストのレジスタが読み込んであり、Rust の値は残っていない。
#[test]
fn a_block_starts_with_known_registers() {
    use Gpr::*;
    let mut machine = Machine::new();
    let guest = |index: usize| 0x1111_0000_0000 + index as u64;
    machine.area.state().registers = std::array::from_fn(guest);
    let all = [
        Rax, Rcx, Rdx, Rbx, Rsi, Rdi, R8, R9, R10, R11, R12, R13, R14, R15,
    ];
    let mut block = Block::default();
    for (index, reg) in all.into_iter().enumerate() {
        let at = state::register(Reg::X(index as u8 + 8)).unwrap();
        block.asm.store(field(at), reg);
    }
    block.leave(ExitReason::Syscall, 0);
    let code = machine.place(block);
    machine.run(code);
    let state = machine.area.state();
    let base = ptr::from_ref(state) as u64 + state::BASE as u64;
    for (index, reg) in all.into_iter().enumerate() {
        let pinned = PINS.iter().find(|(_, host)| *host == reg);
        let expected = match (reg, pinned) {
            (_, Some((Reg::X(n), _))) => guest(usize::from(*n)),
            (_, Some(_)) => guest(31),
            (Rax, _) => code,
            (BUDGET, _) => BUDGET_GIVEN as u64,
            (STATE, _) => base,
            _ => 0,
        };
        assert_eq!(state.registers[index + 8], expected, "{reg:?}");
    }
}

/// 呼び出し側がどのレジスタに何を残していても、ブロックには渡らない。
#[test]
fn the_callers_values_do_not_reach_a_block() {
    /// 引数の他の汎用レジスタに、同じ値を入れて `enter` を呼ぶ。
    #[unsafe(naked)]
    unsafe extern "sysv64" fn dirty(entry: u64, block: u64, base: u64, budget: i64) -> i64 {
        std::arch::naked_asm!(
            "push rbx", "push rbp", "push r12", "push r13", "push r14", "push r15",
            "sub rsp, 8",
            "mov rax, 0x5ec2e75ec2e7",
            "mov rbx, rax", "mov r8, rax", "mov r9, rax", "mov r10, rax", "mov r11, rax",
            "mov r12, rax", "mov r13, rax", "mov r14, rax", "mov r15, rax",
            "call {enter}",
            "add rsp, 8",
            "pop r15", "pop r14", "pop r13", "pop r12", "pop rbp", "pop rbx",
            "ret",
            enter = sym enter,
        )
    }
    use Gpr::*;
    let mut machine = Machine::new();
    let scratch = [Rcx, Rdx, Rsi, Rdi, R8, R9];
    let mut block = Block::default();
    for (index, reg) in scratch.into_iter().enumerate() {
        let at = state::register(Reg::X(index as u8 + 8)).unwrap();
        block.asm.store(field(at), reg);
    }
    block.leave(ExitReason::Syscall, 0);
    let code = machine.place(block);
    machine.run(code); // 同期も済ませる
    machine.area.state().registers.fill(u64::MAX);
    let entry = machine.area.entry();
    let base = ptr::from_mut(machine.area.state()) as u64 + state::BASE as u64;
    // SAFETY: run と同じ引数
    unsafe { dirty(entry, code, base, BUDGET_GIVEN) };
    let state = machine.area.state();
    for (index, reg) in scratch.into_iter().enumerate() {
        assert_eq!(state.registers[index + 8], 0, "{reg:?}");
    }
}

/// [`PINS`] は入口が上書きするため、消したことは実行しても見えない。投機実行への備えなので、命令の並びで固定する。
#[test]
fn registers_are_cleared_right_before_the_call() {
    // PUSH が 6 つ (10 バイト)、MXCSR の保存と読み込み (4 + 4 バイト) と、MOV が 4 つ (12 バイト) の後
    // SAFETY: enter は、これより長い
    let code = unsafe { std::slice::from_raw_parts((enter as *const u8).add(30), 28) };
    let expected: [&[u8]; 11] = [
        &[0x31, 0xdb],       // XOR EBX, EBX
        &[0x31, 0xc9],       // ECX
        &[0x31, 0xf6],       // ESI
        &[0x31, 0xff],       // EDI
        &[0x45, 0x31, 0xc0], // R8D
        &[0x45, 0x31, 0xc9], // R9D
        &[0x45, 0x31, 0xd2], // R10D
        &[0x45, 0x31, 0xdb], // R11D
        &[0x45, 0x31, 0xe4], // R12D
        &[0x45, 0x31, 0xed], // R13D
        &[0xff, 0xd2],       // CALL RDX
    ];
    assert_eq!(code, expected.concat());
}

/// どの理由で戻っても、呼び出し側の MXCSR は元のままで、機械語が動く間の値は状態に残る。
#[test]
fn the_callers_mxcsr_is_restored() {
    use Xmm::{Xmm0, Xmm1};
    use std::arch::asm;
    fn mxcsr() -> u32 {
        let mut value = 0_u32;
        // SAFETY: 4 バイトを書くだけ
        unsafe { asm!("stmxcsr [{}]", in(reg) &raw mut value, options(nostack)) };
        value
    }
    let set = |value: u32| {
        // SAFETY: 例外は全て止めたまま。Rust の計算をする前に元に戻す
        unsafe { asm!("ldmxcsr [{}]", in(reg) &raw const value, options(nostack)) };
    };
    // 1 ÷ 3 を上に丸め、不正確の印を立ててから、`stub` へ進む
    let third = |stub: Stub| {
        let mut block = Block::default();
        for (dst, value) in [(Xmm0, 1.0_f64), (Xmm1, 3.0)] {
            block.asm.set(Gpr::Rdx, value.to_bits());
            let width = Width::W64;
            let src = Gpr::Rdx;
            block.asm.emit(Inst::GprToXmm { width, dst, src });
        }
        block.asm.emit(Inst::Float {
            precision: Precision::Double,
            op: FloatOp::Div,
            dst: Xmm0,
            src: Xmm1,
        });
        block.asm.emit(Inst::XmmToGpr {
            width: Width::W64,
            dst: Gpr::Rdx,
            src: Xmm0,
        });
        let result = field(state::register(Reg::X(9)).unwrap());
        block.asm.store(result, Gpr::Rdx);
        block.asm.set(REASON, ExitReason::Syscall as u64);
        block.asm.set(ARGUMENT, TARGET);
        block.jump(stub);
        block
    };
    const UP: u32 = 0x5f80;
    const INEXACT: u32 = 1 << 5;
    let before = mxcsr();
    let mut machine = Machine::new();
    for stub in [
        Stub::Exit,
        Stub::Dispatch,
        Stub::Budget,
        Stub::LoopInterrupt,
        Stub::Miss,
        Stub::Step,
    ] {
        let code = machine.place(third(stub));
        // 呼び出し側の値も、既定の物とは限らない
        for callers in [state::MXCSR_DEFAULT, 0x7f80 | 1] {
            machine.area.state().mxcsr = UP.into();
            set(callers);
            machine.run(code);
            let after = mxcsr();
            set(before);
            assert_eq!(after, callers, "{stub:?}");
            let state = machine.area.state();
            assert_eq!(state.mxcsr, u64::from(UP | INEXACT), "{stub:?}");
            // 一番近い値は 0x3fd5555555555555
            assert_eq!(state.registers[9], 0x3fd5_5555_5555_5556, "{stub:?}");
        }
    }
}

/// 機械語が全ての作業用のレジスタを壊しても、呼び出し側が守られると期待する物は元のまま。
#[test]
fn the_callers_registers_are_preserved() {
    /// 保存されるはずのレジスタに値を入れて `enter` を呼び、変わったビットを集めて返す。
    #[unsafe(naked)]
    unsafe extern "sysv64" fn check(entry: u64, block: u64, base: u64, budget: i64) -> u64 {
        std::arch::naked_asm!(
            "push rbx", "push rbp", "push r12", "push r13", "push r14", "push r15",
            "sub rsp, 8",
            "mov ebx, 0x101", "mov ebp, 0x102", "mov r12d, 0x103",
            "mov r13d, 0x104", "mov r14d, 0x105", "mov r15d, 0x106",
            "call {enter}",
            "xor rbx, 0x101", "xor rbp, 0x102", "xor r12, 0x103",
            "xor r13, 0x104", "xor r14, 0x105", "xor r15, 0x106",
            "mov rax, rbx", "or rax, rbp", "or rax, r12",
            "or rax, r13", "or rax, r14", "or rax, r15",
            "add rsp, 8",
            "pop r15", "pop r14", "pop r13", "pop r12", "pop rbp", "pop rbx",
            "ret",
            enter = sym enter,
        )
    }
    use Gpr::*;
    let mut machine = Machine::new();
    let mut block = Block::default();
    for reg in [Rbx, Rdx, Rsi, Rdi, R8, R9, R10, R11, R12, R13, R14] {
        block.asm.set(reg, 0xdead_beef_dead_beef);
    }
    block.leave(ExitReason::Syscall, 0);
    let code = machine.place(block);
    // SAFETY: 置いたばかりのブロック。同期も済ませる
    unsafe { machine.area.run(code, 0) };
    let entry = machine.area.entry();
    let base = ptr::from_mut(machine.area.state()) as u64 + state::BASE as u64;
    // SAFETY: run と同じ引数
    assert_eq!(unsafe { check(entry, code, base, 0) }, 0);
}

#[test]
fn dispatch_finds_the_code_in_both_ways() {
    let mut machine = Machine::new();
    let target = machine.place(Block::exit(ExitReason::Syscall, ARRIVED));
    let missing = end(ExitReason::Lookup, TARGET);
    assert_eq!(machine.dispatch(TARGET), missing);
    for second in [false, true] {
        for pc in [TARGET, 0, (1 << 48) - 4, 0x7fff_1234_5678] {
            machine.area.state().clear_jump_cache();
            machine.cache(pc, target, second);
            assert_eq!(machine.dispatch(pc), arrived(), "{pc:#x} {second}");
        }
    }
    // 同じ場所を使う別の pc
    machine.cache(TARGET, target, false);
    let other = TARGET ^ 1 << 40;
    assert_eq!(state::jump_entry(other), state::jump_entry(TARGET));
    assert_eq!(machine.dispatch(other), end(ExitReason::Lookup, other));
    // ページの版が変われば、一致しない
    let page = state::epoch_entry(TARGET >> 12);
    for epoch in [0, state::epoch(8)] {
        machine.area.state().epochs[page] = epoch;
        assert_eq!(machine.dispatch(TARGET), missing);
    }
}

#[test]
fn dispatch_removes_the_top_byte() {
    let mut machine = Machine::new();
    let target = machine.place(Block::exit(ExitReason::Syscall, ARRIVED));
    machine.cache(TARGET, target, false);
    let tagged = 0x5a << 56 | TARGET;
    assert_eq!(machine.dispatch(tagged), arrived());
    let missing = TARGET + 4;
    assert_eq!(
        machine.dispatch(0xff << 56 | missing),
        end(ExitReason::Lookup, missing)
    );
    // (渡す pc, 戻る pc)。引いてはならない番地は、空きや版と混ざる物でも見つからない
    let cases = [
        (u64::MAX, u64::MAX),
        (1 << 48 | TARGET, 1 << 48 | TARGET),
        (7 << 48 | TARGET, 7 << 48 | TARGET),
        (0x12 << 56 | 1 << 48, 1 << 48),
        (0x12 << 56 | 1 << 55, 0x12 << 56 | 1 << 55),
    ];
    for (pc, expected) in cases {
        assert_eq!(machine.dispatch(pc), end(ExitReason::Lookup, expected));
    }
    *machine.interrupt = 1;
    for (pc, expected) in cases.into_iter().chain([(tagged, TARGET)]) {
        assert_eq!(machine.dispatch(pc), end(ExitReason::Interrupt, expected));
    }
}

/// 2^48 以上の pc は、版と混ざってタグが一致しても、引かない。
#[test]
fn a_high_pc_does_not_match_another_version() {
    let mut machine = Machine::new();
    let target = machine.place(Block::exit(ExitReason::Syscall, ARRIVED));
    machine.cache(TARGET, target, false); // 版は 7
    for version in [6, 8] {
        let epoch = state::epoch(version);
        machine.area.state().epochs[state::epoch_entry(TARGET >> 12)] = epoch;
        let pc = u64::from(7 ^ version) << 48 | TARGET;
        assert_eq!(
            pc ^ epoch,
            state::jump_tag(TARGET, state::epoch(7)).unwrap()
        );
        assert_eq!(state::jump_entry(pc), state::jump_entry(TARGET));
        assert_eq!(machine.dispatch(pc), end(ExitReason::Lookup, pc));
    }
}

/// 全て捨てた後は、前のブロックへ飛ばず、連結の控えも残らない。
#[test]
fn clearing_forgets_the_blocks() {
    let mut machine = Machine::new();
    let target = machine.place(Block::exit(ExitReason::Syscall, ARRIVED));
    for second in [false, true] {
        machine.cache(TARGET, target, second);
    }
    assert_eq!(machine.dispatch(TARGET), arrived());
    machine.area.state().linked_count = 3;
    machine.area.clear();
    assert_eq!(machine.area.state().linked_count, 0);
    // 古い番地へ飛んでも壊れず、理由の違いで分かるように、同じ物を置く
    machine.place(Block::exit(ExitReason::Syscall, ARRIVED));
    assert_eq!(machine.dispatch(TARGET), end(ExitReason::Lookup, TARGET));
}

#[test]
fn an_interrupt_comes_before_the_lookup() {
    let mut machine = Machine::new();
    let target = machine.place(Block::exit(ExitReason::Syscall, ARRIVED));
    machine.cache(TARGET, target, false);
    for word in [1, 1 << 31] {
        *machine.interrupt = word;
        assert_eq!(machine.dispatch(TARGET), end(ExitReason::Interrupt, TARGET));
    }
    *machine.interrupt = 0;
    assert_eq!(machine.dispatch(TARGET), arrived());
}

#[test]
fn a_link_is_made_once_and_noted() {
    let mut machine = Machine::new();
    let target = machine.place(Block::exit(ExitReason::Syscall, ARRIVED));
    let mut block = Block::default();
    block.link(TARGET);
    // SAFETY: 正しいブロック
    let placed = unsafe { machine.area.place_unverified(0, &block.finish()) }.unwrap();
    let slot = machine.area.link_address(placed.links.start as usize);

    // 見つからない間はつながない
    let missing = end(ExitReason::Lookup, TARGET);
    assert_eq!(machine.run(placed.code), missing);
    *machine.interrupt = 1;
    machine.cache(TARGET, target, true);
    let interrupted = end(ExitReason::Interrupt, TARGET);
    assert_eq!(machine.run(placed.code), interrupted);
    assert_eq!(machine.area.state().linked_count, 0);
    *machine.interrupt = 0;

    assert_eq!(machine.run(placed.code), arrived());
    let state = machine.area.state();
    assert_eq!((state.linked_count, state.linked[0]), (1, slot));
    // 次からは、ジャンプキャッシュも割り込みのワードも見ずに飛ぶ
    state.clear_jump_cache();
    *machine.interrupt = 1;
    assert_eq!(machine.run(placed.code), arrived());
    assert_eq!(machine.area.state().linked_count, 1);
}

#[test]
fn the_notes_of_links_do_not_overflow() {
    let mut machine = Machine::new();
    let target = machine.place(Block::exit(ExitReason::Syscall, ARRIVED));
    machine.cache(TARGET, target, false);
    for (before, after) in [
        (LINKED_ENTRIES - 1, LINKED_ENTRIES),
        (LINKED_ENTRIES, LINKED_ENTRIES),
    ] {
        let state = machine.area.state();
        state.linked.fill(0);
        state.linked_count = before as u64;
        let mut block = Block::default();
        block.link(TARGET);
        let code = machine.place(block);
        assert_eq!(machine.run(code), arrived());
        let state = machine.area.state();
        assert_eq!(state.linked_count, after as u64);
        let noted = state.linked.iter().filter(|slot| **slot != 0).count();
        assert_eq!(noted, after - before);
        // つなぐことはできている
        state.clear_jump_cache();
        assert_eq!(machine.run(code), arrived());
        machine.cache(TARGET, target, false);
    }
    let zero = |epochs: &[u64; EPOCH_ENTRIES]| epochs.iter().filter(|e| **e != 0).count();
    assert_eq!(zero(&machine.area.state().epochs), 1);
}

/// 表の最後の連結にも、番号で届く。
#[test]
fn the_last_link_is_reachable() {
    let mut machine = Machine::new();
    let target = machine.place(Block::exit(ExitReason::Syscall, ARRIVED));
    machine.cache(TARGET, target, false);
    machine.area.skip_links(LINKS - 1);
    let mut block = Block::default();
    block.link(TARGET);
    let code = machine.place(block);
    assert_eq!(machine.run(code), arrived());
    let last = machine.area.link_address(LINKS - 1);
    assert_eq!(machine.area.state().linked[0], last);
}

/// 同じ番地に書き直し、次の実行で新しい方が動く。
///
/// 同期を忘れても、CPU によっては正しく動き、結果からは分からない。同期が要る状態の移り変わりも確かめる。
#[test]
fn rewritten_code_runs_at_once() {
    let mut machine = Machine::new();
    let mut previous = None;
    assert!(!machine.area.is_fresh());
    for round in 0..300 {
        machine.area.clear();
        let code = machine.place(Block::exit(ExitReason::Syscall, round));
        assert_eq!(*previous.get_or_insert(code), code);
        assert!(machine.area.is_fresh());
        for _ in 0..3 {
            assert_eq!(machine.run(code), end(ExitReason::Syscall, round));
            assert!(!machine.area.is_fresh());
        }
    }
}

/// 固定した MXCSR と x87 の設定は、出入りで変わらない。
#[test]
fn floating_point_settings_are_kept() {
    fn settings() -> (u32, u16) {
        let (mut mxcsr, mut control) = (0_u32, 0_u16);
        // SAFETY: 2 つの変数に書くだけ
        unsafe {
            std::arch::asm!(
                "stmxcsr [{}]", "fnstcw [{}]",
                in(reg) &raw mut mxcsr, in(reg) &raw mut control,
            );
        }
        (mxcsr & !0x3f, control)
    }
    let mut machine = Machine::new();
    let before = settings();
    machine.dispatch(TARGET);
    assert_eq!(settings(), before);
}
