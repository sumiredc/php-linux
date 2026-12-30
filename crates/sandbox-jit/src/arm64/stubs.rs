//! 全てのブロックで使う共通コード ([`Stub`]) と、Rust からの出入口、機械語を書いた後の同期。
//!
//! go-linux の `internal/translate` の `stubs_unix_arm64.go`、`enter_arm64.s`、`arena_unix_arm64.go` を手本にした
//! (`LICENSE-go-linux`)。
//!
//! # 機械語の決まり
//!
//! | レジスタ | 中身 |
//! | --- | --- |
//! | [`STATE`] (X25) | 基準 ([`crate::state::BASE`])。書かない |
//! | [`BUDGET`] (X26) | 命令数の残り (符号付き)。入るときは 0 以上 |
//! | [`registers::home`] のレジスタ | ゲストのレジスタ |
//! | NZCV | ゲストの NZCV |
//! | [`SCRATCH`] (X16、X17、X24、X27) | 作業用。ブロックの始まりでは不定と見なす |
//! | V0〜V7 | 1 命令の間だけの作業用。ブロックの始まりでは不定と見なす ([`super::registers::VECTORS`]) |
//! | FPCR | ゲストの値。機械語は書かない |
//! | FPSR | 入ってから起きた例外と飽和 |
//! | X18、SP | 触らない (共通コードは、戻り番地だけを SP から読み書きする) |
//!
//! ホストのレジスタにあるゲストの値は、入るときに [`crate::state::State`] から読み、[`Stub::Exit`] で書く。どこで戻っても
//! [`Stub::Exit`] を通るため、実行ループが見るときの `State` は、いつも正しい。
//!
//! ブロックは、[`Stub`] に飛ぶ前に、渡す値を [`ARGUMENT`] に入れる。[`Stub::Exit`] だけは、理由も [`REASON`] に
//! 入れる。共通コードは、作業用のレジスタを壊すが、フラグは変えない。
//!
//! # Rust との出入り
//!
//! [`enter`] で入り、[`Stub::Exit`] の RET だけで戻る。
//!
//! - 呼び出し規約が保存を求めるレジスタは、[`enter`] が全て守る。V8〜V15 には触らない。
//! - ホストの FPCR と FPSR も [`enter`] が守る。機械語が動く間だけ、[`state::FP_HOST`] の値を FPCR に入れ、FPSR を 0 に
//!   する。出たときの FPSR は、同じ欄に書く。機械語から戻る道はどれも [`enter`] に戻るため、残ることはない。FPCR への
//!   書き込みは遅い CPU があるため、値が同じなら書かない。
//! - スタックは [`enter`] の 128 バイトだけを使う。
//! - 機械語から関数は呼ばない。kwemu もタスクの切り替えも、戻った後に Rust から行う。そのため、タスクが中断や
//!   trap で捨てられるときに、スタックに機械語のフレームが残っていることはない。
//! - 機械語の中のアクセス違反と例外は、変換器か検証器の不具合で、ゲストの正しい動作では起きない。ワーカーは
//!   これを trap にせず、プロセスごと終わる (`sandbox-worker` のホスト関数の中と同じ扱い)。

use std::mem::offset_of;

use super::asm::{Assembler, aimed, link_words, shifted};
use super::registers::{ARGUMENT, BUDGET, REASON, SCRATCH, STATE, home};
use super::*;
use crate::block::{ExitReason, Stub, StubRef, Translation};
use crate::insn::{
    AccessOp, BitfieldOp, Data, DataRegisters, LogicOp, Operand, Shift, SystemRegister, SystemValue,
};
use crate::state::{self, JumpEntry, LinkSlot};

#[cfg(all(test, target_arch = "aarch64"))]
mod tests;

const FLAGS: SystemRegister = SystemRegister::Flags;

/// ブロックの間を埋める BRK #0
pub const FILLER: [u8; 4] = 0xd420_0000_u32.to_le_bytes();

/// 共通コードの機械語。位置によらず、どこに置いても動く
pub struct Common {
    pub code: Vec<u8>,
    /// [`enter`] に渡す入口の位置
    pub entry: usize,
    /// [`Stub`] の値の順
    offsets: [usize; 7],
}

impl Common {
    pub fn offset(&self, stub: Stub) -> usize {
        self.offsets[stub as usize]
    }
}

/// 組で読み書きする、[`registers::home`] のレジスタ
const PAIRS: [(Reg, Reg); 12] = [
    (Reg::X(0), Reg::X(1)),
    (Reg::X(2), Reg::X(3)),
    (Reg::X(4), Reg::X(5)),
    (Reg::X(6), Reg::X(7)),
    (Reg::X(8), Reg::X(9)),
    (Reg::X(10), Reg::X(11)),
    (Reg::X(12), Reg::X(13)),
    (Reg::X(14), Reg::X(15)),
    (Reg::X(19), Reg::X(20)),
    (Reg::X(21), Reg::X(22)),
    (Reg::X(29), Reg::X(30)),
    // 欄が離れているので、1 つずつ読み書きする
    (Reg::X(23), Reg::Sp),
];

impl Assembler {
    /// ゲストのレジスタを、状態との間で全て移す。
    fn move_guest(&mut self, op: AccessOp) {
        for (first, second) in PAIRS {
            let [at, next] = [first, second].map(|reg| state::register(reg).expect("XZR ではない"));
            let [first, second] = [first, second].map(|reg| home(reg).expect("置く所がある"));
            if next == at + 8 {
                let pair = DataRegisters::GeneralPair(first, second);
                self.access(op, 3, pair, STATE, at);
            } else {
                self.access(op, 3, DataRegisters::General(first), STATE, at);
                self.access(op, 3, DataRegisters::General(second), STATE, next);
            }
        }
    }

    /// `rd` を、`rn` へ分岐したときに届く番地にする。ビット 55 が 0 なら、上位 8 ビットを外す
    fn untag(&mut self, rd: Reg, rn: Reg) {
        let other = SCRATCH[3];
        self.extract(BitfieldOp::Signed, other, rn, 0, 56);
        self.logic(LogicOp::And, rd, rn, other);
    }
}

/// 共通コードを作る。
pub fn common() -> Common {
    let mut asm = Assembler::default();
    let mut offsets = [usize::MAX; 7];

    // 入口。REASON のブロックへ飛ぶ。X30 はゲストのレジスタにも使うため、戻り番地は `enter` の空けた所に置く
    let entry = asm.position();
    asm.store(Reg::X(30), Reg::Sp, 0);
    asm.move_guest(AccessOp::Load);
    asm.load(ARGUMENT, STATE, state::FLAGS);
    asm.emit(Insn::WriteSystem {
        rt: ARGUMENT,
        register: FLAGS,
    });
    asm.set(ARGUMENT, 0);
    asm.jump_register(REASON);

    let exit = asm.position();
    offsets[Stub::Exit as usize] = exit;
    asm.store(REASON, STATE, state::EXIT_REASON);
    asm.store(ARGUMENT, STATE, state::EXIT_PC);
    asm.emit(Insn::ReadSystem {
        rt: REASON,
        value: SystemValue::Register(FLAGS),
    });
    asm.store(REASON, STATE, state::FLAGS);
    asm.move_guest(AccessOp::Store);
    asm.load(Reg::X(30), Reg::Sp, 0);
    asm.ret();

    for (stub, reason) in [
        (Stub::Budget, ExitReason::Budget),
        (Stub::LoopInterrupt, ExitReason::LoopInterrupt),
        (Stub::Miss, ExitReason::Miss),
        (Stub::Step, ExitReason::Step),
    ] {
        offsets[stub as usize] = asm.position();
        leave(&mut asm, reason, exit);
    }

    offsets[Stub::Dispatch as usize] = asm.position();
    dispatch(&mut asm, exit, false);

    offsets[Stub::Unlinked as usize] = asm.position();
    let slot = SCRATCH[2];
    asm.add_sub(false, slot, STATE, shifted(ARGUMENT, Shift::Left, 3));
    asm.store(slot, STATE, state::LINK_SLOT);
    asm.load(ARGUMENT, slot, offset_of!(LinkSlot, pc) as i32);
    dispatch(&mut asm, exit, true);

    Common {
        code: asm.finish(),
        entry,
        offsets,
    }
}

/// `reason` で戻る。
fn leave(asm: &mut Assembler, reason: ExitReason, exit: usize) {
    asm.set(REASON, reason as u64);
    let at = asm.jump();
    asm.patch(at, exit);
}

/// [`Stub::Dispatch`]。`link` なら、見つけた機械語を [`state::LINK_SLOT`] の指す所につなぐ。
fn dispatch(asm: &mut Assembler, exit: usize, link: bool) {
    const PAGE_BITS: u32 = 12;
    let [first, _, tag, other] = SCRATCH;
    // 1. 割り込み
    asm.read_interrupt(first);
    let interrupted = asm.jump_if_set(false, first);

    // 2. tag = タグ (`state::jump_tag`)
    let lookup = asm.position();
    asm.extract(BitfieldOp::Unsigned, first, ARGUMENT, 48, 16);
    let high = asm.jump_if_set(true, first);
    let epoch_bits = state::EPOCH_ENTRIES.ilog2();
    asm.extract(BitfieldOp::Unsigned, tag, ARGUMENT, PAGE_BITS, epoch_bits);
    asm.add_sub(
        false,
        tag,
        tag,
        Operand::Immediate(state::EPOCHS as u64 / 8),
    );
    asm.indexed(AccessOp::Load, 3, tag, (STATE, tag), 3);
    asm.logic(LogicOp::Xor, tag, tag, ARGUMENT);

    // first = 項目の番地 (`state::jump_entry`)。組の 1 つ目と 2 つ目を順に見る
    let entry_bits = state::JUMP_ENTRIES.ilog2();
    let mut missed = 0;
    for second in [false, true] {
        asm.data(Data::Logic {
            sf: true,
            op: LogicOp::Xor,
            invert: false,
            set_flags: false,
            rd: first,
            rn: ARGUMENT,
            operand: shifted(ARGUMENT, Shift::LogicalRight, entry_bits),
        });
        asm.extract(BitfieldOp::Unsigned, first, first, 2, entry_bits);
        if second {
            asm.data(Data::Logic {
                sf: true,
                op: LogicOp::Xor,
                invert: false,
                set_flags: false,
                rd: first,
                rn: first,
                operand: Operand::Immediate(state::JUMP_SECOND_WAY as u64),
            });
        }
        let scale = size_of::<JumpEntry>().ilog2();
        asm.add_sub(false, first, STATE, shifted(first, Shift::Left, scale));
        // 近い部分は LDP の距離に、残りは足し算に入れる
        let near = state::JUMP_CACHE & 0xfff;
        let far = Operand::Immediate((state::JUMP_CACHE - near) as u64);
        asm.add_sub(false, first, first, far);
        const { assert!(offset_of!(JumpEntry, tag) == 0 && offset_of!(JumpEntry, code) == 8) };
        let entry = DataRegisters::GeneralPair(other, first);
        asm.access(AccessOp::Load, 3, entry, first, near);
        asm.logic(LogicOp::Xor, other, other, tag);
        missed = asm.jump_if_set(true, other);
        if link {
            note_link(asm, first);
        }
        asm.jump_register(first);
        if !second {
            asm.patch_here(missed);
        }
    }

    // 3. 上位 8 ビットを外す。外した値は 2^48 未満か、これ以上変わらないため、やり直すのは 1 度だけ
    asm.patch_here(high);
    asm.untag(first, ARGUMENT);
    asm.logic(LogicOp::Xor, tag, first, ARGUMENT);
    asm.copy(ARGUMENT, first);
    let again = asm.jump_if_set(true, tag);
    asm.patch(again, lookup);

    asm.patch_here(missed);
    leave(asm, ExitReason::Lookup, exit);

    asm.patch_here(interrupted);
    asm.untag(ARGUMENT, ARGUMENT);
    leave(asm, ExitReason::Interrupt, exit);
}

/// `code` を [`state::LINK_SLOT`] の指す所につなぎ、控える。[`SCRATCH`] の `code` の他を壊す。
///
/// 連結の表はデータで、機械語は書き換えない。書くのも、後で読んで飛ぶのも、機械語を動かすこのスレッドなので、命令
/// キャッシュの同期もバリアも要らない
fn note_link(asm: &mut Assembler, code: Reg) {
    let [_, slot, count, place] = SCRATCH;
    asm.load(slot, STATE, state::LINK_SLOT);
    asm.store(code, slot, offset_of!(LinkSlot, code) as i32);
    asm.load(count, STATE, state::LINKED_COUNT);
    // 数は LINKED_ENTRIES で止まるため、そのビットが立っていれば一杯
    const { assert!(state::LINKED_ENTRIES.is_power_of_two()) };
    let full = asm.open(Insn::TestBranch {
        nonzero: true,
        rt: count,
        bit: state::LINKED_ENTRIES.ilog2() as u8,
        offset: 0,
    });
    asm.add_sub(false, place, STATE, shifted(count, Shift::Left, 3));
    let near = state::LINKED & 0xfff;
    let far = Operand::Immediate((state::LINKED - near) as u64);
    asm.add_sub(false, place, place, far);
    asm.store(slot, place, near);
    asm.add_sub(false, count, count, Operand::Immediate(1));
    asm.store(count, STATE, state::LINKED_COUNT);
    asm.patch_here(full);
}

/// `pc` へ [`Stub::Dispatch`] で飛ぶだけの、1 命令のブロック。共通コードが動くことを確かめるのに使う。
/// 他のブロックと同じく検証器を通る
pub fn jump_to(pc: u64) -> Translation {
    let mut asm = Assembler::default();
    asm.add_sub(true, BUDGET, BUDGET, Operand::Immediate(1));
    let short = asm.jump_if_exhausted();
    asm.set(ARGUMENT, pc);
    let dispatch = asm.jump();
    asm.patch_here(short);
    let start = asm.code_address(ARGUMENT);
    asm.patch(start, 0);
    let budget = asm.jump();
    let stub = |at, stub| StubRef { at, stub };
    Translation {
        code: asm.finish(),
        insns: 1,
        stubs: vec![stub(dispatch, Stub::Dispatch), stub(budget, Stub::Budget)],
        ..Translation::default()
    }
}

impl Assembler {
    /// 命令数の残りが負なら分岐する。
    pub(super) fn jump_if_exhausted(&mut self) -> usize {
        self.open(Insn::TestBranch {
            nonzero: true,
            rt: BUDGET,
            bit: 63,
            offset: 0,
        })
    }
}

/// `code` の `at` の、[`StubRef`] の分岐の飛び先を書く。`offset` は、`at` から共通コードまでの距離。
/// 範囲の外なら、何もせずに false を返す
pub fn aim_stub(code: &mut [u8], at: usize, offset: i64) -> bool {
    let place = code.get_mut(at..).and_then(|rest| rest.first_chunk_mut());
    // 領域は 128 MiB より小さく、必ず届く
    place
        .map(|place| *place = aimed(u32::from_le_bytes(*place), offset).to_le_bytes())
        .is_some()
}

/// `code` の `at` にある、連結の番号を [`ARGUMENT`] に入れる 2 語 ([`Assembler::link_number`]) を、番号 `index` の物に
/// する。範囲の外なら、何もせずに false を返す。置く前の写しに書くため、命令キャッシュには関わらない
pub fn number_link(code: &mut [u8], at: usize, index: u32) -> bool {
    let place = code
        .get_mut(at..)
        .and_then(|rest| rest.first_chunk_mut::<8>());
    let [low, high] = link_words(ARGUMENT, index).map(u32::to_le_bytes);
    place
        .map(|place| {
            place[..4].copy_from_slice(&low);
            place[4..].copy_from_slice(&high);
        })
        .is_some()
}

/// 機械語に入り、[`Stub::Exit`] で戻るまで動かす。命令数の残りを返す。
///
/// 機械語が使う汎用レジスタを全て消すのは、Rust が残した値 (書き込み用の写しの番地など) を機械語に渡さないため。
/// ゲストのレジスタは入口で読み込むが、CPU が分岐を予測して先にブロックを動かしても、Rust の値をゲストの値として
/// 使わせない。X17 には、入口の番地だけが残り、入口が消す。X18 と V レジスタは消さないが、検証器は、X18 を使う
/// 命令も、ブロックの中で書く前の V レジスタを読む命令も通さない。
///
/// # Safety
///
/// - `entry` は、実行できる所に置いた [`Common::entry`]、`block` は、同じ領域に置いた正しいブロックであること。
/// - `base` は、[`crate::state::State`] の基準の番地で、機械語が触る欄と表が全て正しいこと。
/// - 書いた範囲の [`publish`] と、その後の [`synchronize`] が済んでいること。
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
pub unsafe extern "C" fn enter(entry: u64, block: u64, base: u64, budget: i64) -> i64 {
    std::arch::naked_asm!(
        // [SP] は、入口が戻り番地を置く所
        "sub sp, sp, #128",
        "stp x29, x30, [sp, #16]",
        "stp x19, x20, [sp, #32]",
        "stp x21, x22, [sp, #48]",
        "stp x23, x24, [sp, #64]",
        "stp x25, x26, [sp, #80]",
        "stp x27, x28, [sp, #96]",
        // ホストの FPCR と FPSR
        "mrs x4, fpcr",
        "mrs x5, fpsr",
        "stp x4, x5, [sp, #112]",
        "ldr x6, [x2, #{fp_host}]",
        "cmp x4, x6",
        "b.eq 2f",
        "msr fpcr, x6",
        "2:",
        "cbz x5, 3f",
        "msr fpsr, xzr",
        "3:",
        "mov x17, x0",
        "mov x16, x1",
        "mov x25, x2",
        "mov x26, x3",
        "mov x0, xzr",
        "mov x1, xzr",
        "mov x2, xzr",
        "mov x3, xzr",
        "mov x4, xzr",
        "mov x5, xzr",
        "mov x6, xzr",
        "mov x7, xzr",
        "mov x8, xzr",
        "mov x9, xzr",
        "mov x10, xzr",
        "mov x11, xzr",
        "mov x12, xzr",
        "mov x13, xzr",
        "mov x14, xzr",
        "mov x15, xzr",
        "mov x19, xzr",
        "mov x20, xzr",
        "mov x21, xzr",
        "mov x22, xzr",
        "mov x23, xzr",
        "mov x24, xzr",
        "mov x27, xzr",
        "mov x28, xzr",
        "mov x29, xzr",
        "blr x17",
        // X25 は、機械語が書かない
        "mrs x6, fpsr",
        "ldr x7, [x25, #{fp_host}]",
        "str x6, [x25, #{fp_host}]",
        "ldp x4, x5, [sp, #112]",
        "cmp x4, x7",
        "b.eq 4f",
        "msr fpcr, x4",
        "4:",
        "cmp x5, x6",
        "b.eq 5f",
        "msr fpsr, x5",
        "5:",
        "mov x0, x26",
        "ldp x27, x28, [sp, #96]",
        "ldp x25, x26, [sp, #80]",
        "ldp x23, x24, [sp, #64]",
        "ldp x21, x22, [sp, #48]",
        "ldp x19, x20, [sp, #32]",
        "ldp x29, x30, [sp, #16]",
        "add sp, sp, #128",
        "ret",
        fp_host = const state::FP_HOST,
    )
}

/// `writable` に書いた `len` バイトを、別の番地 `executable` からの命令の読み込みに見えるようにする。
///
/// aarch64 では、命令キャッシュはデータキャッシュに追従しない。seccomp の後は `membarrier` を使えないため、ユーザー空間の
/// 命令だけで、Arm ARM (DDI 0487) の "Synchronization and coherency issues between data and instruction accesses" の順に行う。
///
/// 1. DC CVAU で、書いた値を、命令とデータのキャッシュが合流する所 (PoU) まで出す。データキャッシュの保守は、同じ物理
///    メモリのどの番地で行っても、全ての写しに効くため、書いた番地を使う。`CTR_EL0.IDC` が 1 なら要らない
/// 2. DSB ISH で、1 (か、書き込み自体) の完了を待つ
/// 3. IC IVAU で、古い命令を捨てる。命令キャッシュが仮想番地で引かれる CPU では、使った番地の写しにしか効かないため、
///    必ず**実行する**番地を使う。`CTR_EL0.DIC` が 1 なら要らない
/// 4. DSB ISH で、3 が全ての CPU で終わるのを待つ
/// 5. 動かすスレッドの ISB ([`synchronize`])
///
/// `CTR_EL0` は、カーネルが EL0 からの読み取りを許すか、代わりに答える。CPU ごとに違うときや、CPU の不具合を避けるときは、
/// 安全な側の値になる。`DC CVAU` と `IC IVAU` も EL0 で使え、どちらの番地も読めるため、フォールトしない。
///
/// # Safety
///
/// どちらも、`len` バイトを読めること。
#[cfg(target_arch = "aarch64")]
pub unsafe fn publish(writable: *const u8, executable: *const u8, len: usize) {
    let cache: u64;
    // SAFETY: 読むだけ
    unsafe {
        std::arch::asm!("mrs {}, ctr_el0", out(reg) cache, options(nomem, nostack, preserves_flags))
    };
    #[cfg(test)]
    let cache = cache & !tests::IGNORED_COHERENCE.get();
    // SAFETY: この関数と同じ
    unsafe { publish_with(cache, writable, executable, len) };
}

/// `CTR_EL0` が `cache` の CPU としての [`publish`]。IDC と DIC を 0 にしても、余分な保守をするだけで正しい。
///
/// # Safety
///
/// [`publish`] と同じ。行の大きさは、この CPU の物であること。
#[cfg(target_arch = "aarch64")]
unsafe fn publish_with(cache: u64, writable: *const u8, executable: *const u8, len: usize) {
    use std::arch::asm;
    let (data_is_coherent, instructions_are) = (cache >> 28 & 1 == 1, cache >> 29 & 1 == 1);
    if !data_is_coherent {
        for at in lines(writable, len, cache >> 16) {
            // SAFETY: 読める行の、値を変えない保守
            unsafe { asm!("dc cvau, {}", in(reg) at, options(nostack, preserves_flags)) };
        }
    }
    // SAFETY: 待つだけ
    unsafe { asm!("dsb ish", options(nostack, preserves_flags)) };
    if !instructions_are {
        for at in lines(executable, len, cache) {
            // SAFETY: 読める行の、値を変えない保守
            unsafe { asm!("ic ivau, {}", in(reg) at, options(nostack, preserves_flags)) };
        }
    }
    // SAFETY: 待つだけ
    unsafe { asm!("dsb ish", options(nostack, preserves_flags)) };
}

/// `start` から `len` バイトに掛かる、キャッシュの行の番地。`log2_words` の下位 4 ビットは、`CTR_EL0` の行の大きさ
#[cfg(target_arch = "aarch64")]
fn lines(start: *const u8, len: usize, log2_words: u64) -> impl Iterator<Item = usize> {
    let line = 4_usize << (log2_words & 0xf);
    let start = start as usize;
    (start & !(line - 1)..start + len).step_by(line)
}

/// [`publish`] の前に、このスレッドの CPU が先に読み込んだ古い命令を捨てる。書いた後、機械語に入る前に、動かすスレッドで呼ぶ。
///
/// この後に別の CPU へ移されても、カーネルから戻る例外の復帰が、移った先で ISB と同じ働きをする。
#[cfg(target_arch = "aarch64")]
pub fn synchronize() {
    // SAFETY: 命令を読み込み直すだけ
    unsafe { std::arch::asm!("isb", options(nostack, preserves_flags)) };
}
