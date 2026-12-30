//! 共通コードと出入口を、手書きの短いブロックで動かす。

use std::cell::Cell;
use std::io::{self, Write};
use std::mem::offset_of;
use std::ptr;

use super::*;
use crate::block::LinkRef;
use crate::code::{CodeArea, LINKS};
use crate::state::{EPOCH_ENTRIES, LINKED_ENTRIES, State};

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

    /// 変換器が作る連結と同じ形: MOVZ と MOVK X17, 番号; LDR X16, [X25, X17, LSL #3]; BR X16
    fn link(&mut self, pc: u64) {
        let at = self.asm.link_number(ARGUMENT, u32::MAX);
        self.links.push(LinkRef { at, pc });
        self.asm
            .indexed(AccessOp::Load, 3, REASON, (STATE, ARGUMENT), 3);
        self.asm.jump_register(REASON);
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

fn field(guest: u8) -> i32 {
    state::register(Reg::X(guest)).unwrap()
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
    let three = Operand::Immediate(3);
    block.asm.add_sub(true, BUDGET, BUDGET, three);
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

/// ゲストのレジスタとフラグは、同じ場所に読み込まれ、書いた値が戻る。ホストのレジスタにない物は、触らない。
#[test]
fn guest_registers_go_in_and_out() {
    let mut machine = Machine::new();
    let guest = |index: usize| 0x1111_0000_0000 + index as u64;
    let before: [u64; 32] = std::array::from_fn(guest);
    let one = Operand::Immediate(1);
    for change in [false, true] {
        machine.area.state().registers = before;
        machine.area.state().flags = 0x9000_0000;
        let mut block = Block::default();
        // 作業用のレジスタを通して、入ったときのフラグを TPIDR に残す
        block.asm.emit(Insn::ReadSystem {
            rt: SCRATCH[2],
            value: SystemValue::Register(FLAGS),
        });
        let tpidr = state::THREAD_POINTER;
        block.asm.store(SCRATCH[2], STATE, tpidr);
        if change {
            for reg in (0..31).map(Reg::X).chain([Reg::Sp]) {
                if let Some(reg) = registers::home(reg) {
                    block.asm.add_sub(false, reg, reg, one);
                }
            }
            block.asm.emit(Insn::WriteSystem {
                rt: Reg::Zr,
                register: FLAGS,
            });
        }
        block.leave(ExitReason::Syscall, 0);
        let code = machine.place(block);
        machine.run(code);
        let state = machine.area.state();
        assert_eq!(state.thread_pointer, 0x9000_0000);
        assert_eq!(state.flags, if change { 0 } else { 0x9000_0000 });
        for (index, value) in state.registers.iter().enumerate() {
            let reg = [Reg::X(index as u8), Reg::Sp][index / 31];
            let changed = change && registers::home(reg).is_some();
            assert_eq!(*value, guest(index) + u64::from(changed), "X{index}");
        }
    }
}

/// 呼び出し側がどのレジスタに何を残していても、ブロックには渡らない。
#[test]
fn the_callers_values_do_not_reach_a_block() {
    /// 引数の他の汎用レジスタに、同じ値を入れて `enter` を呼ぶ。
    #[unsafe(naked)]
    unsafe extern "C" fn dirty(entry: u64, block: u64, base: u64, budget: i64) -> i64 {
        std::arch::naked_asm!(
            "sub sp, sp, #96",
            "stp x29, x30, [sp]",
            "stp x19, x20, [sp, #16]",
            "stp x21, x22, [sp, #32]",
            "stp x23, x24, [sp, #48]",
            "stp x25, x26, [sp, #64]",
            "stp x27, x28, [sp, #80]",
            "mov x4, #0x5ec2",
            "mov x16, x4", "mov x17, x4", "mov x24, x4", "mov x25, x4",
            "mov x26, x4", "mov x27, x4", "mov x28, x4", "mov x29, x4",
            "bl {enter}",
            "ldp x27, x28, [sp, #80]",
            "ldp x25, x26, [sp, #64]",
            "ldp x23, x24, [sp, #48]",
            "ldp x21, x22, [sp, #32]",
            "ldp x19, x20, [sp, #16]",
            "ldp x29, x30, [sp]",
            "add sp, sp, #96",
            "ret",
            enter = sym enter,
        )
    }
    let mut machine = Machine::new();
    let mut block = Block::default();
    // X16 はブロックの番地。X25 と X26 は決まった値
    let seen = [16, 17, 24, 25, 26, 27];
    for (index, reg) in seen.into_iter().enumerate() {
        block.asm.store(Reg::X(reg), STATE, 128 + 8 * index as i32);
    }
    block.leave(ExitReason::Syscall, 0);
    let code = machine.place(block);
    machine.run(code); // 同期も済ませる
    let entry = machine.area.entry();
    let base = ptr::from_mut(machine.area.state()) as u64 + state::BASE as u64;
    // SAFETY: run と同じ引数
    assert_eq!(
        unsafe { dirty(entry, code, base, BUDGET_GIVEN) },
        BUDGET_GIVEN
    );
    // 欄は reserved の中
    let start = (state::BASE + 128 - offset_of!(State, reserved)) / 8;
    let state = machine.area.state();
    let expected = [code, 0, 0, base, BUDGET_GIVEN as u64, 0];
    assert_eq!(state.reserved[start..start + seen.len()], expected);
    state.reserved.fill(0);
}

/// ゲストのレジスタは入口が上書きするため、消したことは実行しても見えない。投機実行への備えなので、命令の並びで固定する。
#[test]
fn registers_are_cleared_right_before_the_call() {
    // SAFETY: enter は、これより長い
    let code = unsafe { std::slice::from_raw_parts((enter as *const u32).add(20), 26) };
    let cleared = (0..16).chain(19..25).chain(27..30);
    // MOV Xn, XZR と BLR X17
    let expected: Vec<_> = cleared
        .map(|n| 0xaa1f_03e0 | n)
        .chain([0xd63f_0220])
        .collect();
    assert_eq!(code, expected);
}

/// 機械語が使える全てのレジスタを壊しても、呼び出し側が守られると期待する物は元のまま。
#[test]
fn the_callers_registers_are_preserved() {
    /// 保存されるはずのレジスタに値を入れて `enter` を呼び、変わったビットを集めて返す。
    #[unsafe(naked)]
    unsafe extern "C" fn check(entry: u64, block: u64, base: u64, budget: i64) -> u64 {
        std::arch::naked_asm!(
            "sub sp, sp, #112",
            "stp x29, x30, [sp]",
            "stp x19, x20, [sp, #16]",
            "stp x21, x22, [sp, #32]",
            "stp x23, x24, [sp, #48]",
            "stp x25, x26, [sp, #64]",
            "stp x27, x28, [sp, #80]",
            "str d8, [sp, #96]",
            "str d15, [sp, #104]",
            "mov x19, #0x101", "mov x20, #0x102", "mov x21, #0x103", "mov x22, #0x104",
            "mov x23, #0x105", "mov x24, #0x106", "mov x25, #0x107", "mov x26, #0x108",
            "mov x27, #0x109", "mov x28, #0x10a", "mov x29, #0x10b",
            "fmov d8, x19", "fmov d15, x20",
            "bl {enter}",
            "fmov x1, d8", "fmov x2, d15",
            "eor x1, x1, #1", "eor x2, x2, #2",
            "eor x1, x1, #0x100", "eor x2, x2, #0x100",
            "orr x0, x1, x2",
            "sub x19, x19, #0x101", "sub x20, x20, #0x102", "sub x21, x21, #0x103",
            "sub x22, x22, #0x104", "sub x23, x23, #0x105", "sub x24, x24, #0x106",
            "sub x25, x25, #0x107", "sub x26, x26, #0x108", "sub x27, x27, #0x109",
            "sub x28, x28, #0x10a", "sub x29, x29, #0x10b",
            "orr x0, x0, x19", "orr x0, x0, x20", "orr x0, x0, x21", "orr x0, x0, x22",
            "orr x0, x0, x23", "orr x0, x0, x24", "orr x0, x0, x25", "orr x0, x0, x26",
            "orr x0, x0, x27", "orr x0, x0, x28", "orr x0, x0, x29",
            "ldr d15, [sp, #104]",
            "ldr d8, [sp, #96]",
            "ldp x27, x28, [sp, #80]",
            "ldp x25, x26, [sp, #64]",
            "ldp x23, x24, [sp, #48]",
            "ldp x21, x22, [sp, #32]",
            "ldp x19, x20, [sp, #16]",
            "ldp x29, x30, [sp]",
            "add sp, sp, #112",
            "ret",
            enter = sym enter,
        )
    }
    let mut machine = Machine::new();
    let mut block = Block::default();
    let used = (0..31)
        .map(Reg::X)
        .filter(|reg| registers::holds_guest(*reg));
    for reg in used.chain(SCRATCH) {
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

/// どの pc でも、Rust の側の決めた場所を引く。
#[test]
fn dispatch_agrees_with_the_layout() {
    use crate::arm64::translate::tests::Rng;
    let mut machine = Machine::new();
    let target = machine.place(Block::exit(ExitReason::Syscall, ARRIVED));
    let mut rng = Rng(62);
    for round in 0..500 {
        let pc = rng.next() >> 16 >> rng.below(30);
        machine.cache(pc, target, round % 2 == 0);
        assert_eq!(machine.dispatch(pc), arrived(), "{pc:#x}");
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
        assert_eq!(state::jump_entry(pc), state::jump_entry(TARGET));
        assert_eq!(machine.dispatch(pc), end(ExitReason::Lookup, pc));
    }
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

/// 共通コードは、ゲストのフラグを変えない。
#[test]
fn flags_survive_the_stubs() {
    let mut machine = Machine::new();
    let target = machine.place(Block::exit(ExitReason::Syscall, ARRIVED));
    machine.cache(TARGET, target, true);
    for flags in 0..16 {
        for pc in [TARGET, TARGET + 4, 0x5a << 56 | TARGET, u64::MAX] {
            machine.area.state().flags = flags << 28;
            machine.dispatch(pc);
            assert_eq!(machine.area.state().flags, flags << 28);
        }
        // 控えて、つなぐとき
        let mut block = Block::default();
        block.link(TARGET);
        let code = machine.place(block);
        machine.area.state().flags = flags << 28;
        assert_eq!(machine.run(code), arrived());
        assert_eq!(machine.area.state().flags, flags << 28);
    }
}

/// 同じ番地に書き直し、次の実行で新しい方が動く。
///
/// 命令キャッシュが追従する CPU では、同期を忘れても正しく動く。同期が要る状態の移り変わりも確かめる。
#[test]
fn rewritten_code_runs_at_once() {
    let cache: u64;
    // SAFETY: 値を読むだけ。`synchronize` も読む
    unsafe { std::arch::asm!("mrs {}, ctr_el0", out(reg) cache) };
    // CI の CPU が、どちらの同期を省けるかを、いつも記録に残す
    let (idc, dic) = (cache >> 28 & 1, cache >> 29 & 1);
    let line = format!("CTR_EL0 {cache:#x}: IDC {idc}、DIC {dic}\n");
    io::stderr().write_all(line.as_bytes()).unwrap();
    rewrite();
}

thread_local! {
    /// `CTR_EL0` のうち、0 と見なすビット
    pub(super) static IGNORED_COHERENCE: Cell<u64> = const { Cell::new(0) };
}

/// IDC と DIC が 0 の CPU と見なし、DC CVAU と IC IVAU の道を必ず動かす。CI の CPU はどちらも 1 なので、これがないと動かない。
///
/// ただし、キャッシュが追従する CPU では、保守を忘れても失敗しない。行の範囲は [`every_line_is_maintained`] で確かめる
#[test]
fn rewritten_code_runs_with_cache_maintenance() {
    IGNORED_COHERENCE.set(3 << 28);
    rewrite();
}

#[test]
fn every_line_is_maintained() {
    let found = |start: usize, len| lines(start as *const u8, len, 4).collect::<Vec<_>>();
    assert_eq!(found(0x1000, 64), [0x1000]);
    assert_eq!(found(0x1000, 65), [0x1000, 0x1040]);
    assert_eq!(found(0x103c, 8), [0x1000, 0x1040]);
    assert_eq!(found(0x103c, 4), [0x1000]);
    assert!(found(0x1000, 0).is_empty());
}

/// 同じ番地に、違うブロックを繰り返し置いて動かす。
fn rewrite() {
    let mut machine = Machine::new();
    let mut previous = None;
    assert!(!machine.area.is_fresh());
    for round in 0..3000 {
        machine.area.clear();
        // 行の境目がずれるように、前に置く物の長さを変える
        let mut block = Block::default();
        for _ in 0..round % 40 {
            block.asm.copy(Reg::X(0), Reg::X(0));
        }
        block.leave(ExitReason::Syscall, round);
        let code = machine.place(block);
        assert_eq!(*previous.get_or_insert(code), code);
        assert!(machine.area.is_fresh());
        for _ in 0..3 {
            assert_eq!(machine.run(code), end(ExitReason::Syscall, round));
            assert!(!machine.area.is_fresh());
        }
    }
}

/// 呼び出し側の、FPCR、FPSR、V8〜V15 の下位
type Floats = [u64; 10];

/// `floats` の値を置いて [`enter`] を呼び、戻った後の値を `floats` に書く。元の値は戻す。
#[unsafe(naked)]
unsafe extern "C" fn enter_with(
    entry: u64,
    block: u64,
    base: u64,
    budget: i64,
    floats: *mut Floats,
) -> i64 {
    std::arch::naked_asm!(
        "sub sp, sp, #112",
        "stp x29, x30, [sp]",
        "stp x19, x20, [sp, #16]",
        "stp d8, d9, [sp, #32]",
        "stp d10, d11, [sp, #48]",
        "stp d12, d13, [sp, #64]",
        "stp d14, d15, [sp, #80]",
        "mrs x5, fpcr",
        "mrs x6, fpsr",
        "stp x5, x6, [sp, #96]",
        "mov x19, x4",
        "ldp x5, x6, [x19]",
        "msr fpcr, x5",
        "msr fpsr, x6",
        "ldp d8, d9, [x19, #16]",
        "ldp d10, d11, [x19, #32]",
        "ldp d12, d13, [x19, #48]",
        "ldp d14, d15, [x19, #64]",
        "bl {enter}",
        "mrs x5, fpcr",
        "mrs x6, fpsr",
        "stp x5, x6, [x19]",
        "stp d8, d9, [x19, #16]",
        "stp d10, d11, [x19, #32]",
        "stp d12, d13, [x19, #48]",
        "stp d14, d15, [x19, #64]",
        "ldp x5, x6, [sp, #96]",
        "msr fpcr, x5",
        "msr fpsr, x6",
        "ldp d14, d15, [sp, #80]",
        "ldp d12, d13, [sp, #64]",
        "ldp d10, d11, [sp, #48]",
        "ldp d8, d9, [sp, #32]",
        "ldp x19, x20, [sp, #16]",
        "ldp x29, x30, [sp]",
        "add sp, sp, #112",
        "ret",
        enter = sym enter,
    )
}

const TOWARD_ZERO: u64 = 3 << 22;
const FLUSH_TO_ZERO: u64 = 1 << 24;
const INEXACT: u64 = 1 << 4;

/// どの道で戻っても、呼び出し側の FPCR、FPSR、V8〜V15 は元のままで、ゲストの例外は [`state::FP_HOST`] に残る。
#[test]
fn the_callers_floats_are_preserved_on_every_way_out() {
    let mut machine = Machine::new();
    // V0〜V7 を壊し、1 / 3 の丸めの結果を X1 に、入ったときの FPSR を X3 に入れる
    let work = |block: &mut Block| {
        for word in [
            0xd53b_4423_u32, // mrs x3, fpsr
            0xd280_0024,     // mov x4, #1
            0xd280_0065,     // mov x5, #3
            0x9e62_0080,     // scvtf d0, x4
            0x9e62_00a7,     // scvtf d7, x5
            0x1e67_1801,     // fdiv d1, d0, d7
            0x9e66_0021,     // fmov x1, d1
        ] {
            block
                .asm
                .emit(crate::decode::decode(word, Features::NONE).unwrap());
        }
    };
    let pc = |block: &mut Block, pc| {
        block.asm.set(ARGUMENT, pc);
    };
    /// 戻り方の名前、割り込みがあるか、理由
    type Way<'a> = (&'a str, bool, ExitReason, &'a dyn Fn(&mut Block));
    let plain = |reason| move |block: &mut Block| block.leave(reason, 0);
    let (syscall, control, status) = (
        plain(ExitReason::Syscall),
        plain(ExitReason::Control),
        plain(ExitReason::Status),
    );
    let through = |stub| {
        move |block: &mut Block| {
            pc(block, TARGET);
            block.jump(stub);
        }
    };
    let (budget, looped, miss, step, dispatch) = (
        through(Stub::Budget),
        through(Stub::LoopInterrupt),
        through(Stub::Miss),
        through(Stub::Step),
        through(Stub::Dispatch),
    );
    let link = |block: &mut Block| block.link(TARGET);
    let ways: [Way; 11] = [
        ("SVC", false, ExitReason::Syscall, &syscall),
        ("FPCR への書き込み", false, ExitReason::Control, &control),
        ("FPSR への書き込み", false, ExitReason::Status, &status),
        ("命令数", false, ExitReason::Budget, &budget),
        ("輪の割り込み", false, ExitReason::LoopInterrupt, &looped),
        ("TLB の外れ", false, ExitReason::Miss, &miss),
        ("1 命令", false, ExitReason::Step, &step),
        ("表にない pc", false, ExitReason::Lookup, &dispatch),
        ("割り込み", true, ExitReason::Interrupt, &dispatch),
        ("連結の先がない", false, ExitReason::Lookup, &link),
        ("連結の先の割り込み", true, ExitReason::Interrupt, &link),
    ];
    let third = 1.0_f64 / 3.0;
    for (name, interrupted, reason, leave) in ways {
        let mut block = Block::default();
        work(&mut block);
        leave(&mut block);
        let code = machine.place(block);
        crate::arm64::stubs::synchronize();
        let entry = machine.area.entry();
        let base = ptr::from_mut(machine.area.state()) as u64 + state::BASE as u64;
        for guest in [0, TOWARD_ZERO, 2 << 22, FLUSH_TO_ZERO] {
            for host in [
                [0, 0],
                [TOWARD_ZERO, 0x1f],
                [0, INEXACT],
                [FLUSH_TO_ZERO, 1],
            ] {
                *machine.interrupt = u32::from(interrupted);
                machine.area.state().fp_host = guest;
                let before: Floats = std::array::from_fn(|at| match at {
                    0 | 1 => host[at],
                    _ => 0x0123_4567_89ab_cd00 + at as u64,
                });
                let mut after = before;
                // SAFETY: run と同じ引数で、同期も済んでいる
                unsafe { enter_with(entry, code, base, 9, &raw mut after) };
                assert_eq!(after, before, "{name} {guest:#x} {host:x?}");
                let state = machine.area.state();
                assert_eq!(state.exit_reason, reason as u64, "{name}");
                assert_eq!(state.fp_host, INEXACT, "{name} {guest:#x} {host:x?}");
                let expected = third.to_bits();
                assert_eq!(state.registers[1], expected, "{name} {guest:#x}");
                assert_eq!(state.registers[3], 0, "{name}");
            }
        }
        *machine.interrupt = 0;
    }
}

/// ゲストの FPCR の、丸め方と FZ がホストで効く。例外で止まるビットなどは入れない。
#[test]
fn the_guests_control_is_used() {
    use crate::arm64::translate::{collect_float_flags, set_rounding};
    let mut machine = Machine::new();
    let mut block = Block::default();
    for word in [
        0x9e67_0020_u32, // fmov d0, x1
        0x9e67_0041,     // fmov d1, x2
        0x1e61_2800,     // fadd d0, d0, d1
        0x9e66_0003,     // fmov x3, d0
    ] {
        block
            .asm
            .emit(crate::decode::decode(word, Features::NONE).unwrap());
    }
    block.leave(ExitReason::Syscall, 0);
    let code = machine.place(block);
    let one = 1.0_f64.to_bits();
    // 丸めの分かれる小さい数と、非正規化数
    let (tiny, denormal) = (1e-30_f64.to_bits(), 1_u64);
    let cases = [
        (0, one, tiny, one, INEXACT),
        (1 << 22, one, tiny, one + 1, INEXACT),
        (2 << 22, one, tiny, one, INEXACT),
        (TOWARD_ZERO, one, tiny, one, INEXACT),
        (1 << 22, denormal, denormal, 2, 0),
        (FLUSH_TO_ZERO, denormal, denormal, 0, 1 << 7),
        // 全てのビット。上向きでも下向きでもない 0 への丸めと FZ
        (u64::MAX, denormal, denormal, 0, 1 << 7),
    ];
    for (control, x1, x2, result, flags) in cases {
        let state = machine.area.state();
        state.registers[1] = x1;
        state.registers[2] = x2;
        state.fp_control = control;
        state.fp_status = 1;
        set_rounding(state);
        assert_eq!(state.fp_host & !u64::from(crate::insn::FPCR_MASK), 0);
        machine.run(code);
        let state = machine.area.state();
        collect_float_flags(state);
        assert_eq!(state.registers[3], result, "{control:#x}");
        assert_eq!(state.fp_status, flags | 1, "{control:#x}");
    }
}
