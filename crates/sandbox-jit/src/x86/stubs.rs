//! 全てのブロックで使う共通コード ([`Stub`]) と、Rust からの出入口。
//!
//! go-linux の `internal/translate` の `x86stubs.go` と `enter_amd64.s` を手本にした (`LICENSE-go-linux`)。
//!
//! # 機械語の決まり
//!
//! | レジスタ | 中身 |
//! | --- | --- |
//! | [`STATE`] (R15) | 基準 ([`crate::state::BASE`])。書かない |
//! | [`BUDGET`] (R14) | 命令数の残り (符号付き)。入るときは 0 以上 |
//! | [`PINS`] のレジスタ | ゲストのレジスタの写し。ブロックの始まりと終わりでは、必ず正しい |
//! | RSP、RBP | Rust の物。触らない |
//! | 他 | 作業用。ブロックの始まりでは不定と見なす |
//!
//! ゲストのレジスタを書くときは、[`crate::state::State`] にも必ず書く。そのため、どこで戻っても `State` は正しく、
//! 戻るときに写す物はない。
//!
//! ブロックは、[`Stub`] に飛ぶ前に、渡す値を [`ARGUMENT`] に入れる。[`Stub::Exit`] だけは、理由も [`REASON`] に
//! 入れる。共通コードは、作業用のレジスタとフラグを壊す。
//!
//! 無条件の分岐の後には、ブロックと同じく INT3 を置き、直後への投機実行を止める。
//!
//! # Rust との出入り
//!
//! [`enter`] で入り、[`Stub::Exit`] の RET だけで戻る。
//!
//! - 呼び出し規約が保存を求めるレジスタは、[`enter`] が全て守る。
//! - スタックは [`enter`] の 64 バイトだけを使う。機械語は、入口の戻り番地を RET で読む他は、スタックに触らない。
//! - MXCSR は、[`enter`] が [`state::MXCSR`] の値に替え、戻る前に、その時の値を同じ欄に書いて、元に戻す。機械語は
//!   書き換えない。どの理由で戻るときも [`enter`] を通るので、Rust と C のコードには、ゲストの丸めもフラグも見えない。
//!   x87 の設定と DF は変えない。算術のフラグと XMM は、戻った後は不定になる (呼び出し規約どおり)。
//! - 機械語から関数は呼ばない。kwemu もタスクの切り替えも、戻った後に Rust から行う。そのため、タスクが中断や
//!   trap で捨てられるときに、スタックに機械語のフレームが残っていることはない。
//! - 機械語の中のアクセス違反と例外は、変換器か検証器の不具合で、ゲストの正しい動作では起きない。ワーカーは
//!   これを trap にせず、プロセスごと終わる (`sandbox-worker` のホスト関数の中と同じ扱い)。

use std::mem::offset_of;

use super::asm::Assembler;
use super::registers::{ARGUMENT, BUDGET, PINS, REASON, STATE};
use super::*;
use crate::block::{ExitReason, Stub, StubRef, Translation};
use crate::state::{self, JumpEntry, LinkSlot};

#[cfg(test)]
mod tests;

/// ブロックの間を埋める INT3
pub const FILLER: [u8; 1] = [0xcc];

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

/// 基準のレジスタからの距離にある欄
pub(super) const fn field(displacement: i32) -> Mem {
    Mem {
        base: STATE,
        index: None,
        displacement,
    }
}

pub(super) const fn indexed(index: Gpr, scale: Scale, displacement: i32) -> Mem {
    Mem {
        base: STATE,
        index: Some((index, scale)),
        displacement,
    }
}

pub(super) const fn pointed(base: Gpr, displacement: i32) -> Mem {
    Mem {
        base,
        index: None,
        displacement,
    }
}

impl Assembler {
    pub(super) fn load(&mut self, dst: Gpr, mem: Mem) {
        self.emit(Inst::Load {
            size: Size::B8,
            extend: Extend::Zero,
            dst,
            mem,
        });
    }

    pub(super) fn store(&mut self, mem: Mem, src: Gpr) {
        self.emit(Inst::Store {
            size: Size::B8,
            mem,
            src,
        });
    }

    pub(super) fn copy(&mut self, dst: Gpr, src: Gpr) {
        self.emit(Inst::Move {
            width: Width::W64,
            dst,
            src,
        });
    }

    pub(super) fn set(&mut self, dst: Gpr, value: u64) {
        self.emit(Inst::MoveImmediate { dst, value });
    }

    pub(super) fn alu(&mut self, op: AluOp, dst: Gpr, src: Gpr) {
        self.emit(Inst::Alu {
            width: Width::W64,
            op,
            dst,
            src,
        });
    }

    pub(super) fn alu_immediate(&mut self, op: AluOp, dst: Gpr, imm: usize) {
        self.emit(Inst::AluImmediate {
            width: Width::W64,
            op,
            dst,
            imm: i32::try_from(imm).expect("表の大きさは 31 ビットに収まる"),
        });
    }

    pub(super) fn alu_immediate_32(&mut self, op: AluOp, dst: Gpr, imm: i32) {
        self.emit(Inst::AluImmediate {
            width: Width::W32,
            op,
            dst,
            imm,
        });
    }

    fn shift(&mut self, op: ShiftOp, dst: Gpr, count: u32) {
        self.emit(Inst::Shift {
            width: Width::W64,
            op,
            dst,
            count: count as u8,
        });
    }

    pub(super) fn patch_here(&mut self, at: usize) {
        self.patch(at, self.position());
    }

    /// `dst` を、`src` へ分岐したときに届く番地にする。ビット 55 が 0 なら、上位 8 ビットを外す
    fn untag(&mut self, dst: Gpr, src: Gpr) {
        self.copy(dst, src);
        self.shift(ShiftOp::Left, dst, 8);
        self.shift(ShiftOp::ArithmeticRight, dst, 8);
        self.alu(AluOp::And, dst, src);
    }
}

/// 共通コードを作る。
pub fn common() -> Common {
    use Gpr::{Rax, Rdx};
    let mut asm = Assembler::default();
    let mut offsets = [usize::MAX; 7];

    // 入口。RAX のブロックへ飛ぶ
    let entry = asm.position();
    for (guest, host) in PINS {
        let at = state::register(guest).expect("XZR は置かない");
        asm.load(host, field(at));
    }
    asm.set(Rdx, 0);
    asm.jump_indirect(Inst::JumpRegister { reg: Rax });

    let exit = asm.position();
    offsets[Stub::Exit as usize] = exit;
    asm.store(field(state::EXIT_REASON), REASON);
    asm.store(field(state::EXIT_PC), ARGUMENT);
    asm.jump_indirect(Inst::Return);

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
    asm.emit(Inst::Address {
        dst: Rdx,
        mem: indexed(ARGUMENT, Scale::Eight, 0),
    });
    asm.store(field(state::LINK_SLOT), Rdx);
    asm.load(ARGUMENT, pointed(Rdx, offset_of!(LinkSlot, pc) as i32));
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
    use Gpr::{Rax, Rdx, Rsi};
    // 1. 割り込み
    asm.load(Rax, field(state::INTERRUPT_WORD));
    asm.emit(Inst::Load {
        size: Size::B4,
        extend: Extend::Zero,
        dst: Rax,
        mem: pointed(Rax, 0),
    });
    asm.emit(Inst::Test {
        width: Width::W32,
        a: Rax,
        b: Rax,
    });
    let interrupted = asm.jump_if(Cond::NotEqual);

    // 2. RDX = タグ (`state::jump_tag`)、RSI = 組の中の位置 (`state::jump_entry` × 16)
    let lookup = asm.position();
    asm.copy(Rax, ARGUMENT);
    asm.shift(ShiftOp::LogicalRight, Rax, 48);
    let high = asm.jump_if(Cond::NotEqual);
    asm.copy(Rdx, ARGUMENT);
    asm.shift(ShiftOp::LogicalRight, Rdx, 12);
    asm.alu_immediate(AluOp::And, Rdx, state::EPOCH_ENTRIES - 1);
    asm.load(Rdx, indexed(Rdx, Scale::Eight, state::EPOCHS));
    asm.alu(AluOp::Xor, Rdx, ARGUMENT);
    asm.copy(Rsi, ARGUMENT);
    asm.shift(ShiftOp::LogicalRight, Rsi, state::JUMP_ENTRIES.ilog2());
    asm.alu(AluOp::Xor, Rsi, ARGUMENT);
    asm.shift(ShiftOp::LogicalRight, Rsi, 2);
    asm.alu_immediate(AluOp::And, Rsi, state::JUMP_ENTRIES - 1);
    asm.shift(ShiftOp::Left, Rsi, size_of::<JumpEntry>().ilog2());
    let compare = |asm: &mut Assembler| {
        let tag = state::JUMP_CACHE + offset_of!(JumpEntry, tag) as i32;
        asm.emit(Inst::CompareMemory {
            reg: Rdx,
            mem: indexed(Rsi, Scale::One, tag),
        });
        asm.jump_if(Cond::Equal)
    };
    let first = compare(asm);
    let second_way = state::JUMP_SECOND_WAY * size_of::<JumpEntry>();
    asm.alu_immediate(AluOp::Xor, Rsi, second_way);
    let second = compare(asm);
    let missed = asm.jump();

    asm.patch_here(first);
    asm.patch_here(second);
    let code = state::JUMP_CACHE + offset_of!(JumpEntry, code) as i32;
    asm.load(Rax, indexed(Rsi, Scale::One, code));
    if link {
        asm.load(Rdx, field(state::LINK_SLOT));
        asm.store(pointed(Rdx, offset_of!(LinkSlot, code) as i32), Rax);
        asm.load(Rsi, field(state::LINKED_COUNT));
        asm.alu_immediate(AluOp::Cmp, Rsi, state::LINKED_ENTRIES);
        let full = asm.jump_if(Cond::AboveOrEqual);
        asm.store(indexed(Rsi, Scale::Eight, state::LINKED), Rdx);
        asm.alu_immediate(AluOp::Add, Rsi, 1);
        asm.store(field(state::LINKED_COUNT), Rsi);
        asm.patch_here(full);
    }
    asm.jump_indirect(Inst::JumpRegister { reg: Rax });

    // 3. 上位 8 ビットを外す。外した値は 2^48 未満か、これ以上変わらないため、やり直すのは 1 度だけ
    asm.patch_here(high);
    asm.untag(Rax, ARGUMENT);
    asm.alu(AluOp::Cmp, Rax, ARGUMENT);
    let same = asm.jump_if(Cond::Equal);
    asm.copy(ARGUMENT, Rax);
    let again = asm.jump();
    asm.patch(again, lookup);

    asm.patch_here(same);
    asm.patch_here(missed);
    leave(asm, ExitReason::Lookup, exit);

    asm.patch_here(interrupted);
    asm.untag(Rax, ARGUMENT);
    asm.copy(ARGUMENT, Rax);
    leave(asm, ExitReason::Interrupt, exit);
}

/// `pc` へ [`Stub::Dispatch`] で飛ぶだけの、1 命令のブロック。共通コードが動くことを確かめるのに使う。
/// 他のブロックと同じく検証器を通る
pub fn jump_to(pc: u64) -> Translation {
    let mut asm = Assembler::default();
    asm.alu_immediate(AluOp::Sub, BUDGET, 1);
    let short = asm.jump_if(Cond::Sign);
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

/// `code` の `at` の、[`StubRef`] の分岐の飛び先を書く。`offset` は、`at` から共通コードまでの距離。
/// 範囲の外なら、何もせずに false を返す
pub fn aim_stub(code: &mut [u8], at: usize, offset: i64) -> bool {
    // 距離は、4 バイトの欄の後ろから数える。領域は 2 GiB より小さく、必ず届く
    let relative = offset as i32 - 4;
    let place = code.get_mut(at..).and_then(|rest| rest.first_chunk_mut());
    place.map(|place| *place = relative.to_le_bytes()).is_some()
}

/// `code` の `at` の、[`crate::block::LinkRef`] の 4 バイトを、連結の番号 `index` にする。範囲の外なら、何もせずに false を
/// 返す
pub fn number_link(code: &mut [u8], at: usize, index: u32) -> bool {
    let place = code.get_mut(at..).and_then(|rest| rest.first_chunk_mut());
    place.map(|place| *place = index.to_le_bytes()).is_some()
}

/// 機械語に入り、[`Stub::Exit`] で戻るまで動かす。命令数の残りを返す。
///
/// 汎用レジスタを消すのは、Rust が残した値 (書き込み用の写しの番地など) を機械語に渡さないため。XMM は消さず、同じ値が
/// 残っていることがある。読む前に書くことを、検証器が確かめる。
///
/// [`PINS`] は入口で読み込むが、その前にも消す。CPU が分岐を予測して先にブロックを動かしたときに、Rust の値を
/// ゲストの値として使わせない。
///
/// # Safety
///
/// - `entry` は、実行できる所に置いた [`Common::entry`]、`block` は、同じ領域に置いた正しいブロックであること。
/// - `base` は、[`crate::state::State`] の基準の番地で、機械語が触る欄と表が全て正しいこと。
/// - [`state::MXCSR`] は、[`state::MXCSR_DEFAULT`] の丸めだけを変えた値であること。予約されたビットがあると、
///   例外になる。
/// - 書いた後の [`synchronize`] が済んでいること。
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
pub unsafe extern "sysv64" fn enter(entry: u64, block: u64, base: u64, budget: i64) -> i64 {
    std::arch::naked_asm!(
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "push rax",
        "stmxcsr [rsp]",
        "ldmxcsr [rdx + {mxcsr}]",
        "mov rax, rsi",
        "mov r15, rdx",
        "mov r14, rcx",
        "mov rdx, rdi",
        "xor ebx, ebx",
        "xor ecx, ecx",
        "xor esi, esi",
        "xor edi, edi",
        "xor r8d, r8d",
        "xor r9d, r9d",
        "xor r10d, r10d",
        "xor r11d, r11d",
        "xor r12d, r12d",
        "xor r13d, r13d",
        "call rdx",
        "stmxcsr [r15 + {mxcsr}]",
        "ldmxcsr [rsp]",
        "pop rax",
        "mov rax, r14",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "ret",
        mxcsr = const state::MXCSR,
    )
}

/// 書いた範囲を、命令の読み込みに見えるようにする。x86_64 では、キャッシュは常に揃っていて、何も要らない。
///
/// # Safety
///
/// aarch64 の同じ関数と形を揃えるためだけにあり、条件はない。
pub unsafe fn publish(_writable: *const u8, _executable: *const u8, _len: usize) {}

/// 別の番地から書いた機械語を、この後の実行で必ず使わせる。
///
/// x86_64 でも、書いた番地と実行する番地が違うと、CPU が先に読み込んだ古い命令を捨てる保証がなく、直列化命令が要る
/// (Intel SDM Vol. 3 の "Handling Self- and Cross-Modifying Code")。どの CPU でも特権なしで使える直列化命令は、
/// CPUID と IRET (同じ巻の "Serializing Instructions")。CPUID は仮想マシンの外に出て遅い (手元の測定で 7〜8 µs) ため、
/// 次の命令へ戻るだけの IRETQ を使う (約 0.1 µs)。
///
/// シャドースタック (CET) が有効だと、IRETQ は戻り先をそれとも照らし、例外になる。ワーカーでは有効にならない。
/// 実行ファイルに対応の印がなく、環境変数が空で glibc の設定でも有効にできないため。有効なら、確保のときの確認で
/// 使われるので、ワーカーが `open` の間に終わり、後から壊れることはない。
///
/// 書いた後に別の CPU へ移されたときの保証は、SDM にはない。移る間にカーネルが多くの命令と特権の切り替えを通るため、
/// 古い命令が残ることはないと見なす。
#[cfg(target_arch = "x86_64")]
pub fn synchronize() {
    // SAFETY: 今の SS、RSP、RFLAGS、CS と、次の命令の番地を積んで戻るため、レジスタもスタックも元のまま。
    // メモリに触らないとは書かず、前の書き込みを後ろに動かさせない
    unsafe {
        std::arch::asm!(
            "mov {stack}, rsp",
            "mov {other:e}, ss",
            "push {other}",
            "push {stack}",
            "pushfq",
            "mov {other:e}, cs",
            "push {other}",
            "lea {other}, [rip + 2f]",
            "push {other}",
            "iretq",
            "2:",
            stack = out(reg) _,
            other = out(reg) _,
            options(preserves_flags),
        );
    }
}
