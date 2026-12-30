//! 拒否の例は、go-linux の `x86verify_holes_test.go` と `x86verify_test.go` のうち、整数、分岐、メモリの物を
//! 全て移した (`LICENSE-go-linux`)。

mod crypto;
mod machine;
mod mutants;
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
mod processor;
mod program;

use super::*;
use machine::{End, Input, Rng, try_input};
use program::{Block, FIRST_SLOT, Item, LINK_JUMP, PC, Program, at, check, indexed, slot};

use AluOp::{Add, And, Cmp, Sub, Xor};
use Gpr::*;
use Width::{W32, W64};
use Xmm::{Xmm0, Xmm1, Xmm2};

/// 試す数。環境変数 `VERIFY_ROUNDS` を掛けて、手元で重く動かせる
fn rounds(light: usize) -> usize {
    let times = std::env::var("VERIFY_ROUNDS").map_or(1, |times| times.parse().unwrap());
    light * times
}

// ---- 正しいブロック ----

/// 加減算、フラグ、条件の選択、ビット、乗除算
fn integers(metered: bool) -> Program {
    let mut b = Block::new(10, metered);
    // add x0, x0, x1
    b.alu(W64, Add, Rbx, R13);
    b.store(slot(0), Rbx);
    b.next(); // subs w4, w2, w3
    b.mov(Rax, R10);
    b.alu(W32, Sub, Rax, R11);
    b.store(slot(4), Rax);
    b.save_flags();
    b.next(); // csel x5, x6, x7, ge
    b.load(Rsi, slot(6));
    b.load(Rdi, slot(7));
    b.load_flags();
    b.emit(Inst::MoveIf {
        width: W64,
        cond: Cond::GreaterOrEqual,
        dst: Rdi,
        src: Rsi,
    });
    b.store(slot(5), Rdi);
    b.next(); // ands x8, x8, x9 と、保留したフラグの保存
    b.load(Rcx, slot(9));
    b.load(Rax, slot(8));
    b.alu(W64, And, Rax, Rcx);
    b.store(slot(8), Rax);
    b.emit(Inst::ComplementCarry);
    b.save_flags();
    b.next(); // udiv x1, x2, x9
    b.mov(Rax, R10);
    b.load(Rcx, slot(9));
    divide(&mut b, W64, false);
    b.mov(R13, Rax);
    b.store(slot(1), Rax);
    b.next(); // sdiv w10, w4, w5
    b.load(Rax, slot(4));
    b.load(Rcx, slot(5));
    divide(&mut b, W32, true);
    b.mov32(Rax, Rax);
    b.store(slot(10), Rax);
    b.next(); // clz x11, x12
    b.load(Rax, slot(12));
    b.imm(Rdx, 127);
    b.mov(Rcx, Rdx);
    b.emit(Inst::HighestBit {
        width: W64,
        dst: Rcx,
        src: Rax,
    });
    b.emit(Inst::MoveIf {
        width: W64,
        cond: Cond::Equal,
        dst: Rcx,
        src: Rdx,
    });
    b.alu_imm(W32, Xor, Rcx, 63);
    b.store(slot(11), Rcx);
    b.next(); // adc x3, x3, x0
    b.load_part(Size::B2, Rdx, at(STATE, state::FLAGS));
    b.emit(Inst::BitTest { reg: Rdx, bit: 8 });
    b.emit(Inst::ComplementCarry);
    b.alu(W64, AluOp::Adc, R11, Rbx);
    b.store(slot(3), R11);
    b.next(); // mrs x13, cntvct_el0
    b.load(Rax, at(STATE, state::COUNTER));
    b.alu(W64, Sub, Rax, BUDGET);
    b.alu_imm(W64, Sub, Rax, if metered { 1 } else { 2 });
    b.store(slot(13), Rax);
    b.next(); // umulh x14, x0, x2 と、レジスタの数だけずらす lsl x15, x14, x2
    b.mov(Rax, Rbx);
    b.wide(W64, WideOp::Mul, R10);
    b.store(slot(14), Rdx);
    b.mov(Rcx, R10);
    b.emit(Inst::ShiftByCl {
        width: W64,
        op: ShiftOp::Left,
        dst: Rdx,
    });
    b.store(slot(15), Rdx);
    b.jump_to(PC + 40);
    b.finish()
}

/// 手本の UDIV、SDIV。RAX ÷ RCX
fn divide(b: &mut Block, width: Width, signed: bool) {
    let (zero, minus_one, done) = (b.label(), b.label(), b.label());
    b.test(width, Rcx);
    b.put(Item::JumpIf(Cond::Equal, zero));
    if signed {
        b.alu_imm(width, Cmp, Rcx, -1);
        b.put(Item::JumpIf(Cond::Equal, minus_one));
        b.emit(Inst::SignOfRax { width });
        b.wide(width, WideOp::Idiv, Rcx);
    } else {
        b.imm(Rdx, 0);
        b.wide(width, WideOp::Div, Rcx);
    }
    b.put(Item::Jump(done));
    b.put(Item::Label(zero));
    b.imm(Rax, 0);
    if signed {
        b.put(Item::Jump(done));
        b.put(Item::Label(minus_one));
        b.emit(Inst::Unary {
            width,
            op: UnaryOp::Neg,
            reg: Rax,
        });
    }
    b.put(Item::Label(done));
}

/// 読み書き、組の読み書き、DC ZVA、揃っていない番地、BR
fn memory(metered: bool) -> Program {
    let mut b = Block::new(6, metered);
    let host = |offset| indexed(Rdi, R8, offset);
    // ldr x2, [x1, #8]
    b.mov(Rax, R13);
    b.alu_imm(W64, Add, Rax, 8);
    b.tlb(false, 8);
    b.load(R10, host(0));
    b.store(slot(2), R10);
    b.next(); // strb w3, [x4]
    b.load(Rax, slot(4));
    b.tlb(true, 1);
    b.store_part(Size::B1, host(0), R11);
    b.next(); // ldpsw x5, x6, [sp], #16
    b.mov(Rax, R12);
    b.tlb(false, 8);
    for (offset, dst) in [(0, Rdx), (4, Rsi)] {
        b.emit(Inst::Load {
            size: Size::B4,
            extend: Extend::Sign64,
            dst,
            mem: host(offset),
        });
    }
    b.store(slot(5), Rdx);
    b.store(slot(6), Rsi);
    b.alu_imm(W64, Add, Rax, 16);
    b.mov(R12, Rax);
    b.store(slot(31), Rax);
    b.next(); // dc zva, x7
    b.load(Rax, slot(7));
    b.alu_imm(W64, And, Rax, -64);
    b.tlb(true, 64);
    b.imm(Rdx, 0);
    for offset in (0..64).step_by(8) {
        b.store(host(offset), Rdx);
    }
    b.next(); // ldar x8, [x9]。揃っていなければ、実行ループに任せる
    b.load(Rax, slot(9));
    b.emit(Inst::TestImmediate {
        width: W32,
        reg: Rax,
        imm: 7,
    });
    b.step_if(Cond::NotEqual);
    b.tlb(false, 8);
    b.load(Rdx, host(0));
    b.store(slot(8), Rdx);
    b.store(at(STATE, state::MONITOR_ADDRESS), Rax);
    b.next(); // br x8
    b.load(ARGUMENT, slot(8));
    b.put(Item::Stub(Stub::Dispatch));
    b.finish()
}

/// V レジスタの読み書き。中身は汎用レジスタで運ぶ
fn vectors(metered: bool) -> Program {
    let mut b = Block::new(3, metered);
    let host = |offset| indexed(Rdi, R8, offset);
    // ldr q31, [x1]
    b.mov(Rax, R13);
    b.tlb(false, 16);
    b.load(R9, at(STATE, state::VECTOR_REGISTERS));
    for half in [0, 8] {
        b.load(Rdx, host(half));
        b.store(at(R9, 16 * 31 + half), Rdx);
    }
    b.next(); // stp s0, s1, [x2]
    b.mov(Rax, R10);
    b.tlb(true, 8);
    b.load(R9, at(STATE, state::VECTOR_REGISTERS));
    for number in [0, 1] {
        b.load_part(Size::B4, Rdx, at(R9, 16 * number));
        b.store_part(Size::B4, host(4 * number), Rdx);
    }
    b.next(); // ldr b2, [x3]
    b.mov(Rax, R11);
    b.tlb(false, 1);
    b.load(R9, at(STATE, state::VECTOR_REGISTERS));
    b.load_part(Size::B1, Rdx, host(0));
    b.store(at(R9, 32), Rdx);
    b.imm(Rdx, 0);
    b.store(at(R9, 40), Rdx);
    b.jump_to(PC + 12);
    b.finish()
}

/// ブロックの中と外への条件分岐
fn branches(metered: bool) -> Program {
    let mut b = Block::new(6, metered);
    // cbz x0, 3 番目の命令へ
    b.test(W64, Rbx);
    b.skip_if(Cond::Equal, 3);
    b.next(); // cmp x1, #5
    b.alu_imm(W64, Cmp, R13, 5);
    if metered {
        b.save_flags();
    }
    b.next(); // b.lt 前のページへ
    if metered {
        b.load_flags();
    }
    b.jump_out(Cond::Less, |b| {
        if !b.program.metered {
            b.save_flags();
        }
        b.refund(3);
        b.jump_to(PC - 0x1000);
    });
    if !metered {
        b.save_flags();
    }
    b.next(); // tbnz x2, #7, 同じページの後ろへ
    b.emit(Inst::BitTest { reg: R10, bit: 7 });
    b.leave_if(Cond::Below, PC + 0x100);
    b.next(); // add x3, x3, #1
    b.alu_imm(W64, Add, R11, 1);
    b.store(slot(3), R11);
    b.next(); // bl 別のページへ
    b.imm(Rax, PC + 24);
    b.store(slot(30), Rax);
    b.jump_to(PC + 0x2000);
    b.finish()
}

/// subs x0, x0, #1; b.ne 先頭へ
fn repeats(metered: bool) -> Program {
    let mut b = Block::new(2, metered);
    b.alu_imm(W64, Sub, Rbx, 1);
    b.store(slot(0), Rbx);
    if metered {
        b.save_flags();
    }
    b.next();
    if metered {
        b.load_flags();
    }
    b.jump_out(Cond::NotEqual, |b| {
        if !b.program.metered {
            b.save_flags();
        }
        b.jump_to(PC);
    });
    if !metered {
        b.save_flags();
    }
    b.jump_to(PC + 8);
    b.finish()
}

/// mov x8, #93; svc #0
fn syscall(metered: bool) -> Program {
    let mut b = Block::new(2, metered);
    b.imm(Rax, 93);
    b.store(slot(8), Rax);
    b.next();
    b.imm(ARGUMENT, PC + 8);
    b.imm(REASON, ExitReason::Syscall as u64);
    b.put(Item::Stub(Stub::Exit));
    b.finish()
}

/// 条件付きの比較、フラグの読み書き、ビット列、符号拡張、排他の書き込み
fn others(metered: bool) -> Program {
    let mut b = Block::new(6, metered);
    // ccmp x0, x1, #4, lt
    let (fails, done) = (b.label(), b.label());
    b.load_flags();
    b.put(Item::JumpIf(Cond::GreaterOrEqual, fails));
    b.mov(Rax, Rbx);
    b.alu(W64, Cmp, Rax, R13);
    b.put(Item::Jump(done));
    b.put(Item::Label(fails));
    b.imm(Rax, 0x4100);
    b.emit(Inst::AddAl { imm: 0x7f });
    b.emit(Inst::AhToFlags);
    b.put(Item::Label(done));
    b.save_flags();
    b.next(); // mrs x4, nzcv
    b.load_part(Size::B2, Rax, at(STATE, state::FLAGS));
    b.alu_imm(W32, And, Rax, 0xc101);
    b.imm(Rcx, 0x1021_0000);
    b.emit(Inst::Multiply {
        width: W32,
        dst: Rax,
        src: Rcx,
    });
    b.alu_imm(W32, And, Rax, -1 << 28);
    b.alu_imm(W32, Xor, Rax, 1 << 29);
    b.store(slot(4), Rax);
    b.next(); // extr、bfi、rev32 の一部
    b.load(Rax, slot(5));
    b.load(Rcx, slot(6));
    b.emit(Inst::ShiftRightDouble {
        width: W64,
        dst: Rax,
        high: Rcx,
        count: 9,
    });
    b.shift(W64, ShiftOp::Left, Rax, 40);
    b.shift(W64, ShiftOp::LogicalRight, Rax, 12);
    b.imm(Rdx, 0xffff_0000_ffff_0000);
    b.alu(W64, And, Rcx, Rdx);
    b.alu(W64, AluOp::Or, Rax, Rcx);
    b.emit(Inst::ReverseBytes {
        width: W64,
        reg: Rax,
    });
    b.shift(W64, ShiftOp::RotateRight, Rax, 32);
    b.store(slot(5), Rax);
    b.next(); // smsubl x2, w0, w1, x2
    for (dst, src) in [(Rax, Rbx), (Rcx, R13)] {
        b.emit(Inst::ExtendRegister {
            size: Size::B4,
            extend: Extend::Sign64,
            dst,
            src,
        });
    }
    b.emit(Inst::Multiply {
        width: W64,
        dst: Rax,
        src: Rcx,
    });
    b.alu(W64, Sub, R10, Rax);
    b.store(slot(2), R10);
    b.next(); // stxr w7, x3, [x6]
    let (other, done) = (b.label(), b.label());
    b.load(Rax, slot(6));
    b.load(Rcx, at(STATE, state::MONITOR_ADDRESS));
    b.alu(W64, Cmp, Rcx, Rax);
    b.put(Item::JumpIf(Cond::NotEqual, other));
    b.load(Rcx, at(STATE, state::MONITOR_SIZE));
    b.alu_imm(W64, Cmp, Rcx, 8);
    b.put(Item::JumpIf(Cond::NotEqual, other));
    b.tlb(true, 8);
    b.store(indexed(Rdi, R8, 0), R11);
    b.imm(Rax, 0);
    b.put(Item::Jump(done));
    b.put(Item::Label(other));
    b.imm(Rax, 1);
    b.put(Item::Label(done));
    b.store(slot(7), Rax);
    b.imm(Rax, state::CLOSED_MONITOR);
    b.store(at(STATE, state::MONITOR_ADDRESS), Rax);
    b.next(); // csneg x3, x0, x1, eq
    b.mov(Rsi, Rbx);
    b.mov(Rdi, R13);
    b.emit(Inst::Unary {
        width: W64,
        op: UnaryOp::Not,
        reg: Rdi,
    });
    b.emit(Inst::Address {
        dst: Rdi,
        mem: at(Rdi, 1),
    });
    b.load_flags();
    b.emit(Inst::MoveIf {
        width: W64,
        cond: Cond::Equal,
        dst: Rdi,
        src: Rsi,
    });
    b.mov(R11, Rdi);
    b.store(slot(3), Rdi);
    b.jump_to(PC + 24);
    b.finish()
}

/// 浮動小数点。XMM と MXCSR
fn floats(metered: bool) -> Program {
    let mut b = Block::new(5, metered);
    let add = |b: &mut Block, op, dst, src| {
        b.emit(Inst::Float {
            precision: Precision::Double,
            op,
            dst,
            src,
        });
    };
    // fadd d0, d1, d2。FZ と NaN は任せる
    b.load(R9, at(STATE, state::VECTOR_REGISTERS));
    b.load(Rax, at(STATE, state::FP_CONTROL));
    b.emit(Inst::TestImmediate {
        width: W32,
        reg: Rax,
        imm: 1 << 24,
    });
    b.step_if(Cond::NotEqual);
    b.load_xmm(Xmm0, at(R9, 16));
    b.load_xmm(Xmm1, at(R9, 32));
    add(&mut b, FloatOp::Add, Xmm0, Xmm1);
    b.compare_float(Xmm0, Xmm0);
    b.step_if(Cond::Parity);
    b.read_xmm(Rax, Xmm0);
    b.store(at(R9, 0), Rax);
    b.imm(Rdx, 0);
    b.store(at(R9, 8), Rdx);
    b.next(); // scvtf d3, x2。残りの部分も自分で書いた物にする
    b.load(R9, at(STATE, state::VECTOR_REGISTERS));
    b.emit(Inst::ClearXmm { reg: Xmm2 });
    b.emit(Inst::IntegerToFloat {
        precision: Precision::Double,
        dst: Xmm2,
        src: R10,
    });
    b.read_xmm(Rax, Xmm2);
    b.store(at(R9, 48), Rax);
    b.next(); // fcvtzs x3, d0
    b.load(R9, at(STATE, state::VECTOR_REGISTERS));
    b.load_xmm(Xmm0, at(R9, 0));
    b.emit(Inst::DoubleToInteger {
        width: W64,
        dst: Rax,
        src: Xmm0,
    });
    b.mov(R11, Rax);
    b.store(slot(3), Rax);
    b.next(); // mrs x4, fpsr
    b.emit(Inst::StoreControl {
        mem: at(STATE, state::MXCSR),
    });
    b.load_part(Size::B4, Rax, at(STATE, state::MXCSR));
    b.load(Rcx, at(STATE, state::FP_STATUS));
    b.alu(W64, AluOp::Or, Rax, Rcx);
    b.store(slot(4), Rax);
    b.next(); // msr fpcr, x2
    b.mov(Rax, R10);
    b.alu_imm(W32, And, Rax, 0x07c0_0000);
    b.store(at(STATE, state::FP_CONTROL), Rax);
    b.imm(ARGUMENT, PC + 20);
    b.imm(REASON, ExitReason::Control as u64);
    b.put(Item::Stub(Stub::Exit));
    b.finish()
}

fn atomics(metered: bool) -> Program {
    let mut b = Block::new(4, metered);
    let host = indexed(Rdi, R8, 0);
    // ldadd x3, x4, [x1]
    b.mov(Rax, R13);
    b.tlb(true, 8);
    b.load(Rdx, host);
    b.mov(Rcx, R11);
    b.alu(W64, Add, Rcx, Rdx);
    b.store(host, Rcx);
    b.store(slot(4), Rdx);
    b.next(); // cas w5, w3, [x1]
    b.mov(Rax, R13);
    b.tlb(true, 4);
    b.load_part(Size::B4, Rdx, host);
    b.load(Rcx, slot(5));
    b.alu(W32, Cmp, Rcx, Rdx);
    b.mov(Rsi, R11);
    b.emit(Inst::MoveIf {
        width: W32,
        cond: Cond::NotEqual,
        dst: Rsi,
        src: Rdx,
    });
    b.store_part(Size::B4, host, Rsi);
    b.store(slot(5), Rdx);
    b.next(); // ldxr x6, [x1]
    b.mov(Rax, R13);
    b.tlb(false, 8);
    b.load(Rdx, host);
    b.store(slot(6), Rdx);
    b.store(at(STATE, state::MONITOR_ADDRESS), Rax);
    b.imm(Rax, 8);
    b.store(at(STATE, state::MONITOR_SIZE), Rax);
    b.next(); // clrex
    b.imm(Rax, state::CLOSED_MONITOR);
    b.store(at(STATE, state::MONITOR_ADDRESS), Rax);
    b.jump_to(PC + 16);
    b.finish()
}

/// 必ず成り立つ条件分岐。後ろの命令は動かない
fn unreachable(metered: bool) -> Program {
    let mut b = Block::new(3, metered);
    let taken = b.label();
    b.put(Item::Jump(taken)); // b.al
    b.next(); // ldr x0, [x1]
    b.mov(Rax, R13);
    b.tlb(false, 8);
    b.load(Rbx, indexed(Rdi, R8, 0));
    b.store(slot(0), Rbx);
    b.next(); // b 後ろへ
    b.jump_to(PC + 12);
    b.put(Item::Label(taken));
    b.insn = 0;
    b.refund(2);
    b.jump_to(PC + 0x40);
    b.finish()
}

fn good() -> Vec<(&'static str, Program)> {
    type Make = fn(bool) -> Program;
    let makers: [(&str, Make); 10] = [
        ("integers", integers),
        ("memory", memory),
        ("vectors", vectors),
        ("branches", branches),
        ("others", others),
        ("atomics", atomics),
        ("floats", floats),
        ("repeats", repeats),
        ("syscall", syscall),
        ("unreachable", unreachable),
    ];
    makers
        .into_iter()
        .flat_map(|(name, make)| [(name, make(false)), (name, make(true))])
        .collect()
}

#[test]
fn handwritten_blocks_are_accepted_and_run_safely() {
    let mut rng = Rng(0x51_0002);
    for (name, program) in good() {
        let metered = program.metered;
        let translation = program.translation();
        if let Err(refusal) = check(&translation) {
            panic!("{name} (metered: {metered}): {refusal:?}");
        }
        let mut ends = Vec::new();
        for _ in 0..rounds(300) {
            let input = Input::random(&mut rng);
            let end = try_input(&translation, &input, &mut rng)
                .unwrap_or_else(|reason| panic!("{name} (metered: {metered}): {reason}"));
            let kind = std::mem::discriminant(&end);
            if !ends.contains(&kind) {
                ends.push(kind);
            }
        }
        // 途中で戻る道も通っている
        let expected = match name {
            "memory" | "vectors" | "atomics" | "floats" => 3, // 終わり、残りの不足、Site
            "repeats" | "branches" => 3,
            _ => 2,
        };
        assert!(ends.len() >= expected, "{name}: {ends:?}");
    }
}

/// 2 番目の候補で当たる道と、外れて戻る道の両方を通る。
#[test]
fn both_ways_of_the_tlb_are_used() {
    let translation = memory(false).translation();
    let mut rng = Rng(0x51_0003);
    let (mut finished, mut missed) = (0, 0);
    for _ in 0..500 {
        let input = Input::random(&mut rng);
        match try_input(&translation, &input, &mut rng).unwrap() {
            End::Dispatch(_) => finished += 1,
            End::Site(Stub::Miss, _) => missed += 1,
            _ => {}
        }
    }
    assert!(finished > 0 && missed > 0, "{finished} {missed}");
}

// ---- 拒否 ----

/// 課金、`body`、X0 へ進む終わり
fn block(insns: usize, body: impl FnOnce(&mut Block)) -> Program {
    let mut b = Block::new(insns, false);
    body(&mut b);
    b.dispatch();
    b.finish()
}

fn metered(insns: usize, body: impl FnOnce(&mut Block)) -> Program {
    let mut b = Block::new(insns, true);
    body(&mut b);
    b.dispatch();
    b.finish()
}

#[track_caller]
fn refused(name: &str, program: &Program, reason: Reason) {
    refused_translation(name, &program.translation(), reason);
}

#[track_caller]
fn refused_translation(name: &str, translation: &Translation, reason: Reason) {
    match check(translation) {
        Ok(()) => panic!("{name}: 通った"),
        Err(refusal) => assert_eq!(refusal.reason, reason, "{name}: {refusal:?}"),
    }
}

/// 手本の `tlbOff`。タグと、組と位置に、別の番地を使える
fn tlb_of(b: &mut Block, write: bool, bytes: i32, tag: Gpr, set: Gpr, page: Gpr, offset: Gpr) {
    let place = state::TLB + if write { 16 } else { 0 };
    b.emit(Inst::Address {
        dst: Rcx,
        mem: at(tag, bytes - 1),
    });
    b.shift(W64, ShiftOp::LogicalRight, Rcx, 12);
    b.mov(Rsi, set);
    b.shift(W64, ShiftOp::LogicalRight, Rsi, 12);
    b.alu_imm(W32, And, Rsi, 1023);
    b.shift(W32, ShiftOp::Left, Rsi, 6);
    b.emit(Inst::CompareMemory {
        reg: Rcx,
        mem: indexed(STATE, Rsi, place),
    });
    let site = b.label();
    b.jump_out(Cond::NotEqual, move |b| {
        b.put(Item::CodeAddress(ARGUMENT, site));
        b.put(Item::Stub(Stub::Miss));
    });
    b.put(Item::Label(site));
    b.put(Item::Site(b.insn));
    b.load(page, indexed(STATE, Rsi, place + 8));
    b.mov32(offset, set);
    b.alu_imm(W32, And, offset, 0xfff);
}

#[test]
fn holes_of_the_model_in_charging() {
    // A: 足りるかを確かめない課金で、自分へ戻り続ける
    let charge = Item::Inst(Inst::AluImmediate {
        width: W64,
        op: Sub,
        dst: BUDGET,
        imm: 1,
    });
    let program = |items| Program {
        items,
        insns: 1,
        metered: false,
    };
    let forever = program(vec![Item::Label(0), charge.clone(), Item::Jump(0)]);
    refused("課金の後に JS がない", &forever, Reason::BudgetTest);
    // 届かない所からの分岐が、課金の直後に合流する
    let joined = program(vec![
        Item::Label(0),
        charge.clone(),
        Item::Label(1),
        Item::Jump(2),
        Item::Inst(Inst::Breakpoint),
        Item::Inst(Inst::Test {
            width: W64,
            a: Rbx,
            b: Rbx,
        }),
        Item::JumpIf(Cond::Equal, 1),
        Item::Label(2),
        Item::Inst(Inst::Load {
            size: Size::B8,
            extend: Extend::Zero,
            dst: ARGUMENT,
            mem: slot(0),
        }),
        Item::Stub(Stub::Dispatch),
    ]);
    refused("課金の直後の合流", &joined, Reason::BudgetTest);
    let back = program(vec![
        Item::Label(0),
        charge,
        Item::JumpIf(Cond::Sign, 0),
        Item::Inst(Inst::Load {
            size: Size::B8,
            extend: Extend::Zero,
            dst: ARGUMENT,
            mem: slot(0),
        }),
        Item::Stub(Stub::Dispatch),
    ]);
    refused("JS で課金へ戻る", &back, Reason::BudgetExit);

    // B: 書き込みと払い戻しの後に、課金を取り消して戻る
    let mut b = Block::new(4, false);
    let start = 0;
    b.load(Rax, slot(0));
    b.alu_imm(W64, Add, Rax, 1);
    b.store(slot(0), Rax);
    b.refund(3);
    b.put(Item::CodeAddress(ARGUMENT, start));
    b.put(Item::Stub(Stub::Budget));
    refused("途中の Budget", &b.finish(), Reason::BudgetExit);
}

#[test]
fn holes_of_the_model_in_divisions() {
    // C: 0 でないことは 64 ビット、-1 でないことは 32 ビットで確かめた、32 ビットの除算
    let program = block(1, |b| {
        let out = b.label();
        b.load(Rax, slot(1));
        b.load(R9, slot(2));
        b.test(W64, R9);
        b.put(Item::JumpIf(Cond::Equal, out));
        b.alu_imm(W32, Cmp, R9, -1);
        b.put(Item::JumpIf(Cond::Equal, out));
        b.imm(Rdx, 0);
        b.wide(W32, WideOp::Div, R9);
        b.store(slot(5), Rax);
        b.put(Item::Label(out));
    });
    refused("幅の違う検査", &program, Reason::Division);

    // 割られる数の上位が 0 とは限らない
    let program = block(1, |b| {
        let out = b.label();
        b.load(Rcx, slot(5));
        b.load(Rax, slot(6));
        b.load(Rdx, slot(7));
        b.test(W64, Rcx);
        b.put(Item::JumpIf(Cond::Equal, out));
        b.wide(W64, WideOp::Div, Rcx);
        b.put(Item::Label(out));
    });
    refused("大きな商", &program, Reason::Division);
    // 検査が片方の道だけにあるか、道によって違う値の検査
    for tested in [None, Some(Rax)] {
        let program = block(1, |b| {
            let (other, joined, out) = (b.label(), b.label(), b.label());
            b.load(Rcx, slot(5));
            b.load(Rax, slot(6));
            b.imm(Rdx, 0);
            b.test(W64, Rbx);
            b.put(Item::JumpIf(Cond::Equal, other));
            b.test(W64, Rcx);
            if tested.is_none() {
                b.put(Item::JumpIf(Cond::Equal, out));
            }
            b.put(Item::Jump(joined));
            b.put(Item::Label(other));
            if let Some(reg) = tested {
                b.test(W64, reg);
            }
            b.put(Item::Label(joined));
            if tested.is_some() {
                b.put(Item::JumpIf(Cond::Equal, out));
            }
            b.wide(W64, WideOp::Div, Rcx);
            b.put(Item::Label(out));
        });
        refused("片方の道の検査", &program, Reason::Division);
    }

    // D: MUL の RAX の検査で、RDX を 0 でないと見なす
    let program = block(1, |b| {
        let out = b.label();
        b.load(Rax, slot(1));
        b.load(R9, slot(2));
        b.wide(W64, WideOp::Mul, R9);
        b.test(W64, Rax);
        b.mov(Rax, Rdx);
        b.put(Item::JumpIf(Cond::Equal, out));
        b.mov(Rdi, Rax);
        b.imm(Rdx, 0);
        b.wide(W64, WideOp::Div, Rdi);
        b.store(slot(5), Rax);
        b.put(Item::Label(out));
    });
    refused("MUL の上位", &program, Reason::Division);

    // D2: RDX が、MUL のもう一方の符号
    let program = block(1, |b| {
        let out = b.label();
        b.load(Rax, slot(1));
        b.load(R9, slot(2));
        b.load(R8, slot(4));
        b.test(W64, R8);
        b.put(Item::JumpIf(Cond::Equal, out));
        b.alu_imm(W64, Cmp, R8, -1);
        b.put(Item::JumpIf(Cond::Equal, out));
        b.wide(W64, WideOp::Mul, R9);
        b.mov(Rdi, Rdx);
        b.emit(Inst::SignOfRax { width: W64 });
        b.mov(Rax, Rdi);
        b.wide(W64, WideOp::Idiv, R8);
        b.store(slot(5), Rax);
        b.put(Item::Label(out));
    });
    refused("別の値の符号", &program, Reason::Division);
}

#[test]
fn holes_of_the_model_in_accesses() {
    // E: タグは A、組と位置は B。B のページの端を越えて書ける
    let program = block(1, |b| {
        b.load(Rax, slot(1));
        b.load(R9, slot(2));
        b.wide(W64, WideOp::Mul, R9);
        b.mov(R9, Rdx);
        tlb_of(b, true, 64, Rax, R9, Rdi, R8);
        b.load(Rdx, slot(3));
        b.store(indexed(Rdi, R8, 56), Rdx);
    });
    refused("2 つの番地の照合", &program, Reason::TlbCheck);

    // I: 2^31 に近い変位で、終わりが負になる
    let program = block(1, |b| {
        b.load(Rax, slot(1));
        tlb_of(b, true, 8, Rax, Rax, Rdx, R8);
        b.load(R9, slot(3));
        b.store(indexed(Rdx, R8, 0x7fff_fffc), R9);
    });
    refused("変位のあふれ", &program, Reason::GuestAccess);
}

/// 復号器が見分ける物も含め、AH、BH、CH、DH を使う命令は通らない。
#[test]
fn holes_of_the_model_in_byte_registers() {
    // F: SETE DH で、照合したページを変える
    let program = block(1, |b| {
        b.load(Rax, slot(1));
        tlb_of(b, true, 8, Rax, Rax, Rdx, R8);
        b.imm(Rsi, 0);
        b.put(Item::Bytes(vec![0x0f, 0x94, 0xc6]));
        b.load(R9, slot(3));
        b.store(indexed(Rdx, R8, 0), R9);
    });
    refused("sete dh", &program, Reason::Undecodable);

    // G: ホストの番地の一部を、ゲストのレジスタへ
    for (name, last) in [("movzx eax, bh", 0xc7), ("movzx eax, dh", 0xc6)] {
        let program = block(1, |b| {
            b.put(Item::CodeAddress(Rdx, 0));
            b.load(Rdi, slot(1));
            b.load(Rsi, slot(1));
            b.put(Item::Bytes(vec![0x0f, 0xb6, last]));
            b.store(slot(5), Rax);
        });
        refused(name, &program, Reason::Undecodable);
    }

    // H: ホストの番地の一部を、ゲストのメモリへ
    let program = block(1, |b| {
        b.load(Rax, slot(1));
        tlb_of(b, true, 1, Rax, Rax, Rdi, Rcx);
        b.put(Item::CodeAddress(Rdx, 0));
        b.put(Item::Bytes(vec![0x88, 0x34, 0x0f]));
    });
    refused("mov [rdi + rcx], dh", &program, Reason::Undecodable);

    // 同じ形で、REX のある方 (SIL など) は通る
    let program = block(1, |b| {
        b.load(Rax, slot(1));
        tlb_of(b, true, 1, Rax, Rax, Rdi, Rcx);
        b.load(Rsi, slot(2));
        b.store_part(Size::B1, indexed(Rdi, Rcx, 0), Rsi);
    });
    assert_eq!(program.verify(), Ok(()));
}

/// `program` の `nth` 番目の、`find` に合う項目を置き換える
fn replace(
    program: &Program,
    nth: usize,
    find: impl Fn(&Item) -> bool,
    with: impl FnOnce(&mut Item),
) -> Program {
    let mut changed = program.clone();
    let item = changed.items.iter_mut().filter(|item| find(item)).nth(nth);
    with(item.expect("合う項目がない"));
    assert_ne!(changed.items, program.items);
    changed
}

fn is_inst(find: impl Fn(&Inst) -> bool) -> impl Fn(&Item) -> bool {
    move |item| matches!(item, Item::Inst(inst) if find(inst))
}

/// 手本の `TestX86VerifyRefuses`。正しいブロックを 1 か所だけ変える。
#[test]
fn single_changes_of_the_model_are_refused() {
    let (memory, integers) = (memory(false), integers(false));
    let tag = |write| {
        let place = state::TLB + if write { 16 } else { 0 };
        is_inst(
            move |inst| matches!(inst, Inst::CompareMemory { mem, .. } if mem.displacement == place),
        )
    };
    let shift_tag = |by| {
        move |item: &mut Item| {
            if let Item::Inst(Inst::CompareMemory { mem, .. }) = item {
                mem.displacement += by;
            }
        }
    };
    let put = |inst| move |item: &mut Item| *item = Item::Inst(inst);
    let guest_load = is_inst(|inst| matches!(inst, Inst::Load { mem, .. } if mem.base == Rdi));

    let changed = replace(&memory, 0, tag(false), shift_tag(16));
    refused("書き込みのタグで読む", &changed, Reason::GuestAccess);
    let changed = replace(&memory, 0, tag(true), shift_tag(-16));
    refused("読み出しのタグで書く", &changed, Reason::GuestAccess);
    let changed = replace(
        &memory,
        0,
        |item| matches!(item, Item::JumpIf(Cond::NotEqual, _)),
        |item| {
            if let Item::JumpIf(cond, _) = item {
                *cond = Cond::Equal;
            }
        },
    );
    refused("外れた側で触る", &changed, Reason::GuestAccess);
    let changed = replace(&memory, 0, &guest_load, |item| {
        if let Item::Inst(Inst::Load { mem, .. }) = item {
            mem.displacement = 4;
        }
    });
    refused("照合した範囲の外", &changed, Reason::GuestAccess);
    let changed = replace(
        &memory,
        0,
        is_inst(|inst| {
            matches!(
                inst,
                Inst::Move {
                    width: W32,
                    dst: R8,
                    ..
                }
            )
        }),
        put(Inst::Move {
            width: W32,
            dst: R8,
            src: Rdx,
        }),
    );
    refused("別の値の位置", &changed, Reason::GuestAccess);
    let is_charge =
        is_inst(|inst| matches!(inst, Inst::AluImmediate { op: Sub, dst, .. } if *dst == BUDGET));
    let changed = replace(
        &memory,
        0,
        &is_charge,
        put(Inst::AluImmediate {
            width: W64,
            op: Sub,
            dst: BUDGET,
            imm: 1,
        }),
    );
    refused("少ない課金", &changed, Reason::Charge);
    let changed = replace(
        &memory,
        0,
        |item| matches!(item, Item::JumpIf(Cond::Sign, _)),
        |item| {
            if let Item::JumpIf(cond, _) = item {
                *cond = Cond::NotSign;
            }
        },
    );
    refused("足りるときに戻る", &changed, Reason::BudgetTest);
    let changed = replace(
        &memory,
        0,
        is_inst(|inst| matches!(inst, Inst::Store { mem, .. } if *mem == slot(2))),
        put(Inst::Store {
            size: Size::B8,
            mem: slot(2),
            src: STATE,
        }),
    );
    refused("状態の番地をゲストへ", &changed, Reason::HostValue);
    let changed = replace(
        &memory,
        0,
        is_inst(|inst| matches!(inst, Inst::Load { mem, .. } if *mem == slot(4))),
        put(Inst::Load {
            size: Size::B8,
            extend: Extend::Zero,
            dst: BUDGET,
            mem: slot(4),
        }),
    );
    refused("残りを書く", &changed, Reason::ReservedRegister);
    let changed = replace(
        &memory,
        1,
        |item| matches!(item, Item::JumpIf(..)),
        |item| *item = Item::JumpIf(Cond::NotEqual, 9999),
    );
    refused("ブロックの外へ", &changed, Reason::Target);
    let changed = replace(
        &integers,
        0,
        is_inst(|inst| matches!(inst, Inst::Test { a: Rcx, .. })),
        put(Inst::Test {
            width: W64,
            a: Rax,
            b: Rax,
        }),
    );
    refused("割る数の検査がない", &changed, Reason::Division);
    let changed = replace(
        &integers,
        0,
        is_inst(|inst| {
            matches!(
                inst,
                Inst::AluImmediate {
                    op: Cmp,
                    imm: -1,
                    ..
                }
            )
        }),
        put(Inst::AluImmediate {
            width: W32,
            op: Cmp,
            dst: Rcx,
            imm: -2,
        }),
    );
    refused("あふれる除算", &changed, Reason::Division);
    let changed = replace(
        &integers,
        0,
        is_inst(|inst| matches!(inst, Inst::SignOfRax { .. })),
        put(Inst::SignOfRax { width: W64 }),
    );
    refused("幅の違う符号", &changed, Reason::Division);
    let changed = replace(
        &memory,
        0,
        |item| matches!(item, Item::CodeAddress(..)),
        |item| *item = Item::CodeAddress(ARGUMENT, 1),
    );
    refused("課金の場所でない Budget", &changed, Reason::BudgetExit);
    let changed = replace(
        &memory,
        1,
        |item| matches!(item, Item::CodeAddress(..)),
        |item| *item = Item::CodeAddress(ARGUMENT, 0),
    );
    refused("Site でない Miss", &changed, Reason::StubArgument);
    let changed = replace(&memory, 0, &guest_load, |item| {
        *item = Item::Bytes(vec![0x90, 0x90]);
    });
    refused("NOP", &changed, Reason::Undecodable);

    // 理由が SVC でない Exit
    let changed = replace(
        &syscall(false),
        0,
        is_inst(|inst| matches!(inst, Inst::MoveImmediate { dst: Rax, value: 4 })),
        put(Inst::MoveImmediate { dst: Rax, value: 3 }),
    );
    refused("別の理由", &changed, Reason::StubArgument);
}

/// 手本の `TestX86PatchLink`。
#[test]
fn links_use_only_the_slots_of_the_block() {
    let translation = block(1, |b| {
        let skip = b.label();
        b.test(W64, Rbx);
        b.put(Item::JumpIf(Cond::Equal, skip));
        b.jump_to(PC + 64);
        b.put(Item::Label(skip));
    })
    .translation();
    let within = |slots| verify(PC, &translation, false, slots).map_err(|refusal| refusal.reason);
    assert_eq!(within(FIRST_SLOT..FIRST_SLOT + 1), Ok(()));
    assert_eq!(within(0..100), Ok(()));
    assert_eq!(within(0..FIRST_SLOT), Err(Reason::LinkRef));
    assert_eq!(within(FIRST_SLOT + 1..100), Err(Reason::LinkRef));
    assert_eq!(within(0..0), Err(Reason::LinkRef));

    let changed = |change: fn(&mut Translation)| {
        let mut changed = translation.clone();
        change(&mut changed);
        check(&changed).map_err(|refusal| refusal.reason)
    };
    // 番号が、番地と pc の間を指す
    let odd = changed(|t| t.code[t.links[0].at] += 1);
    assert_eq!(odd, Err(Reason::LinkRef));
    // 番号を書き込む場所の嘘
    for wrong in [-1i64, 1, 5, -20, 1 << 40] {
        let mut changed = translation.clone();
        changed.links[0].at = (changed.links[0].at as i64 + wrong) as usize;
        let refusal = check(&changed).unwrap_err();
        assert_eq!(refusal.reason, Reason::LinkRef, "{wrong}");
    }
    let twice = changed(|t| t.links.push(t.links[0]));
    assert_eq!(twice, Err(Reason::LinkRef));
    // 10 バイトの MOV。番号を書き込むと、命令の種類まで変わる
    let mut wide = Block::new(1, false);
    wide.imm(ARGUMENT, u64::from(state::link_index(0)) + (1 << 32));
    wide.emit(LINK_JUMP);
    let mut wide = wide.finish().translation();
    wide.links.push(crate::block::LinkRef {
        at: 4 + 6 + 1,
        pc: PC + 4,
    });
    let refusal = verify(PC, &wide, false, 0..u32::MAX).unwrap_err();
    assert_eq!(refusal.reason, Reason::LinkRef);
    // 連結だと言わない番号で飛ぶ
    let hidden = changed(|t| t.links.clear());
    assert_eq!(hidden, Err(Reason::IndirectBranch));
}

/// 手本の検証器が見ない所。
#[test]
fn our_own_holes_in_charging() {
    // 残りが足りるのに、書いてから Budget へ合流する。課金が取り消され、同じ書き込みを繰り返す
    let mut b = Block::new(2, false);
    let out = b.label();
    b.load(Rax, slot(5));
    b.alu_imm(W64, Add, Rax, 1);
    b.store(slot(5), Rax);
    b.put(Item::Jump(out));
    let mut program = b.finish();
    let exit = program.items.len() - 3;
    program.items.insert(exit, Item::Label(out));
    refused("書いてから Budget へ合流", &program, Reason::BudgetExit);

    // 残りが足りないのに、書いてから戻る
    let mut b = Block::new(1, false);
    b.dispatch();
    let mut program = b.finish();
    let exit = program.items.len() - 3;
    let store = Inst::Store {
        size: Size::B8,
        mem: slot(5),
        src: Rbx,
    };
    program.items.insert(exit, Item::Inst(store));
    refused("足りないのに書く", &program, Reason::BudgetExit);

    // 残りが足りないのに進む
    let program = Program {
        items: vec![
            Item::Inst(Inst::AluImmediate {
                width: W64,
                op: Sub,
                dst: BUDGET,
                imm: 1,
            }),
            Item::JumpIf(Cond::Sign, 0),
            Item::Label(0),
            Item::Inst(Inst::Move {
                width: W64,
                dst: ARGUMENT,
                src: Rbx,
            }),
            Item::Stub(Stub::Dispatch),
        ],
        insns: 1,
        metered: false,
    };
    refused("足りなくても同じ所へ進む", &program, Reason::BudgetExit);
    let mut program = block(1, |_| {});
    let last = program.items.len() - 3;
    program.items.truncate(last);
    program.items.extend([
        Item::Inst(Inst::Move {
            width: W64,
            dst: ARGUMENT,
            src: Rbx,
        }),
        Item::Stub(Stub::Dispatch),
    ]);
    refused("足りないのに進む", &program, Reason::BudgetExit);

    // 合計は課金より少ないが、飛ばせる数より多い
    let program = block(6, |b| {
        b.refund(2);
        b.refund(3);
    });
    refused("2 度の払い戻し", &program, Reason::Refund);
    let program = block(6, |b| {
        b.refund(2);
        b.refund(2);
    });
    assert_eq!(program.verify(), Ok(()));
    let program = block(4, |b| b.refund(4));
    refused("課金と同じ払い戻し", &program, Reason::Refund);
    for imm in [-1, 0, i32::MIN] {
        let program = block(4, |b| b.alu_imm(W64, Add, BUDGET, imm));
        refused("負の払い戻し", &program, Reason::Refund);
    }
    let program = block(4, |b| b.alu_imm(W32, Add, BUDGET, 1));
    refused("上位を消す払い戻し", &program, Reason::Refund);
    let program = metered(4, |b| b.alu_imm(W64, Add, BUDGET, 1));
    refused("1 命令ごとの版の払い戻し", &program, Reason::Refund);
    let program = block(4, |b| b.alu_imm(W64, Sub, BUDGET, 1));
    refused("途中の課金", &program, Reason::Refund);

    // 3 番目の命令の後に、4 つ飛ばしたことにする
    let program = block(6, |b| {
        b.load(Rax, slot(4));
        for _ in 0..3 {
            b.next();
        }
        b.tlb(false, 8);
        b.refund(4);
    });
    refused("残りの命令より多い払い戻し", &program, Reason::Refund);

    // 払い戻した後に、前の命令で戻る。実行ループも同じ分を戻す
    let program = block(6, |b| {
        b.refund(3);
        let here = b.place();
        b.put(Item::Site(1));
        b.put(Item::CodeAddress(ARGUMENT, here));
        b.put(Item::Stub(Stub::Step));
        b.place();
    });
    refused("2 重の払い戻し", &program, Reason::Site);

    // 1 命令ごとの版で、課金していない命令として戻る
    let program = metered(3, |b| {
        let here = b.place();
        b.put(Item::Site(2));
        b.put(Item::CodeAddress(ARGUMENT, here));
        b.put(Item::Stub(Stub::Step));
    });
    refused("課金していない命令", &program, Reason::Site);
    // 課金した所より前の命令として戻る
    let program = metered(3, |b| {
        let before = b.place();
        b.put(Item::Site(0));
        b.mov(Rax, Rbx);
        b.next();
        b.put(Item::CodeAddress(ARGUMENT, before));
        b.put(Item::Stub(Stub::Step));
    });
    refused("前の命令として戻る", &program, Reason::StubArgument);
    // まだ課金していない、後の命令として戻る
    let program = metered(2, |b| {
        let (over, later) = (b.label(), b.label());
        b.test(W64, Rbx);
        b.put(Item::JumpIf(Cond::Equal, over));
        b.put(Item::CodeAddress(ARGUMENT, later));
        b.put(Item::Stub(Stub::Step));
        b.put(Item::Label(over));
        b.put(Item::Label(later));
        b.next();
    });
    refused("後の命令として戻る", &program, Reason::StubArgument);
    // 払い戻しの前の場所として戻る
    let program = block(6, |b| {
        let before = b.place();
        b.put(Item::Site(1));
        b.mov(Rax, Rbx);
        b.refund(3);
        b.put(Item::CodeAddress(ARGUMENT, before));
        b.put(Item::Stub(Stub::Step));
    });
    refused("払い戻しの前へ戻る", &program, Reason::StubArgument);
    // 課金した命令が、道によって違う
    let program = metered(3, |b| {
        let (cold, joined) = (b.label(), b.label());
        b.test(W64, Rbx);
        b.put(Item::JumpIf(Cond::Equal, cold));
        b.next();
        b.put(Item::Jump(joined));
        b.put(Item::Label(cold));
        b.put(Item::Jump(joined));
        b.put(Item::Label(joined));
        b.put(Item::Site(1));
        b.put(Item::CodeAddress(ARGUMENT, joined));
        b.put(Item::Stub(Stub::Step));
    });
    refused("道によって違う命令", &program, Reason::Site);
    // 前へ戻る番号の課金
    let mut b = Block::new(3, true);
    b.next();
    b.next();
    b.insn = 0;
    b.next();
    b.dispatch();
    refused("順でない課金", &b.finish(), Reason::Charge);
    // 途中の命令の課金を飛ばす
    let mut b = Block::new(3, true);
    b.insn = 1;
    b.next();
    b.dispatch();
    refused("課金のない命令", &b.finish(), Reason::Charge);
}

#[test]
fn our_own_holes_in_loops() {
    // 先頭を通らない輪
    let program = block(1, |b| {
        let here = b.place();
        b.test(W64, Rbx);
        b.put(Item::JumpIf(Cond::NotEqual, here));
    });
    refused("課金しない輪", &program, Reason::UnchargedLoop);
    // 動かない輪も、投機実行で入りうる
    let program = block(1, |b| {
        let (over, here) = (b.label(), b.label());
        b.put(Item::Jump(over));
        b.put(Item::Label(here));
        b.put(Item::Jump(here));
        b.put(Item::Label(over));
    });
    refused("動かない輪", &program, Reason::UnchargedLoop);

    // 割り込みを確かめない繰り返しと連結
    let program = block(1, |b| {
        b.test(W64, Rbx);
        b.put(Item::JumpIf(Cond::NotEqual, 0));
    });
    refused("確かめない繰り返し", &program, Reason::Interrupt);
    for pc in [PC, PC - 4, PC + 0x1000, 0] {
        let mut b = Block::new(1, false);
        b.put(Item::Link(pc));
        b.emit(LINK_JUMP);
        refused("確かめない連結", &b.finish(), Reason::Interrupt);
    }
    // 片方の道だけで確かめる
    let mut b = Block::new(1, false);
    let over = b.label();
    b.test(W64, Rbx);
    b.put(Item::JumpIf(Cond::Equal, over));
    b.interrupt_test();
    b.jump_out(Cond::NotEqual, Block::dispatch);
    b.put(Item::Label(over));
    b.put(Item::Link(PC));
    b.emit(LINK_JUMP);
    refused("片方の道だけ", &b.finish(), Reason::Interrupt);
    // 割り込みがある側で進む
    let mut b = Block::new(1, false);
    b.interrupt_test();
    b.put(Item::JumpIf(Cond::NotEqual, 0));
    b.put(Item::CodeAddress(ARGUMENT, 0));
    b.put(Item::Stub(Stub::LoopInterrupt));
    refused("逆の側", &b.finish(), Reason::Interrupt);
}

#[test]
fn our_own_holes_in_metadata() {
    let good = memory(false).translation();
    let changed = |change: &dyn Fn(&mut Translation)| {
        let mut changed = good.clone();
        change(&mut changed);
        check(&changed).unwrap_err().reason
    };
    // 飛び先を書き込む場所の嘘。書き込むと、別の命令になる
    for wrong in [1, 2, 4, 1 << 40] {
        assert_eq!(changed(&|t| t.stubs[0].at += wrong), Reason::StubRef);
    }
    assert_eq!(changed(&|t| t.stubs[0].at = 0), Reason::StubRef);
    assert_eq!(changed(&|t| t.stubs.push(t.stubs[0])), Reason::StubRef);
    // 共通コードへ飛ぶと言わなければ、直後の INT3 へ進む
    assert_eq!(changed(&|t| t.stubs.clear()), Reason::Breakpoint);

    assert_eq!(changed(&|t| t.sites[0].at += 1), Reason::Site);
    assert_eq!(changed(&|t| t.sites[0].at = usize::MAX), Reason::Site);
    assert_eq!(changed(&|t| t.sites[0].insn = t.insns), Reason::Site);
    assert_eq!(changed(&|t| t.sites.swap(0, 1)), Reason::Site);
    assert_eq!(changed(&|t| t.sites.insert(0, t.sites[0])), Reason::Site);
    assert_eq!(changed(&|t| t.sites.truncate(1)), Reason::StubArgument);
    // 後ろの命令だと言えば、その後の命令の番号と合わない
    assert_eq!(changed(&|t| t.sites[0].insn = 5), Reason::Site);

    assert_eq!(changed(&|t| t.insns += 1), Reason::Charge);
    assert_eq!(changed(&|t| t.insns = 0), Reason::Shape);
    assert_eq!(changed(&|t| t.insns = MAX_INSNS + 1), Reason::Shape);
    assert_eq!(changed(&|t| t.code.clear()), Reason::Shape);
    assert_eq!(
        changed(&|t| t.code.resize(MAX_CODE + 1, 0xf5)),
        Reason::Shape
    );
    assert_eq!(changed(&|t| t.metered = true), Reason::Charge);
    assert_eq!(changed(&|t| t.code.push(0xf5)), Reason::Target);

    // どちらの版として動かすかと、ページの終わり
    let links = || 0..0;
    let reason = |result: Result<(), Refusal>| result.unwrap_err().reason;
    assert_eq!(reason(verify(PC, &good, true, links())), Reason::Shape);
    assert_eq!(reason(verify(PC + 2, &good, false, links())), Reason::Shape);
    let end = 0x1000 - 4 * good.insns as u64;
    assert_eq!(verify(end, &good, false, links()), Ok(()));
    assert_eq!(
        reason(verify(end + 4, &good, false, links())),
        Reason::Shape
    );
}

/// 残りから作ったフラグを残す
fn compare_with_counter(b: &mut Block) {
    b.load(Rcx, at(STATE, state::COUNTER));
    b.alu(W64, Sub, Rcx, BUDGET);
}

/// [`Block::tlb`] と同じ番地を、もう一度比べる
fn compare_tag(b: &mut Block) {
    b.emit(Inst::CompareMemory {
        reg: Rdx,
        mem: indexed(STATE, Rsi, state::TLB),
    });
}

#[test]
fn host_values_stay_out_of_the_guest() {
    use Reason::{GuestAccess, HostFlags, HostValue, ReservedRegister, StateAccess, TlbCheck};
    type Body = fn(&mut Block);
    let cases: [(&str, Reason, Body); 42] = [
        ("前のブロックの残り", HostValue, |b| {
            b.store(slot(5), Rax)
        }),
        ("状態の番地の計算", HostValue, |b| {
            b.emit(Inst::Address {
                dst: Rax,
                mem: at(STATE, 0),
            });
        }),
        ("RSP の計算", HostValue, |b| b.mov(Rax, Rsp)),
        ("残りの写し", HostValue, |b| b.mov(Rax, BUDGET)),
        ("ゲストの値から残りを引く", HostValue, |b| {
            b.alu(W64, Sub, Rbx, BUDGET);
        }),
        ("引く前のカウンター", HostValue, |b| {
            b.load(Rax, at(STATE, state::COUNTER));
            b.store(slot(5), Rax);
        }),
        ("機械語の番地", HostValue, |b| {
            b.put(Item::CodeAddress(Rax, 0));
            b.store(slot(5), Rax);
        }),
        ("機械語の番地との比較", HostValue, |b| {
            b.put(Item::CodeAddress(Rax, 0));
            b.alu(W64, Cmp, Rbx, Rax);
        }),
        ("割り込みのワードの番地", HostValue, |b| {
            b.load(Rax, at(STATE, state::INTERRUPT_WORD));
            b.store(slot(5), Rax);
        }),
        ("割り込みのワード", HostValue, |b| {
            b.load(Rax, at(STATE, state::INTERRUPT_WORD));
            b.load_part(Size::B4, Rax, at(Rax, 0));
            b.store(slot(5), Rax);
        }),
        ("割り込みのワードの隣", HostValue, |b| {
            b.load(Rax, at(STATE, state::INTERRUPT_WORD));
            b.load_part(Size::B4, Rax, at(Rax, 4));
        }),
        (
            "割り込みのワードを大きく読む",
            HostValue,
            |b| {
                b.load(Rax, at(STATE, state::INTERRUPT_WORD));
                b.load(Rax, at(Rax, 0));
            },
        ),
        ("連結の番号", HostValue, |b| {
            b.put(Item::Link(PC + 64));
            b.store(slot(5), Rcx);
        }),
        ("照合したページの番地", HostValue, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 8);
            b.store(slot(5), Rdi);
        }),
        (
            "照合したページの番地をゲストのメモリへ",
            HostValue,
            |b| {
                b.mov(Rax, Rbx);
                b.tlb(true, 8);
                b.store(indexed(Rdi, R8, 0), Rdi);
            },
        ),
        ("片方の道だけのゲストの値", HostValue, |b| {
            let over = b.label();
            b.test(W64, Rbx);
            b.put(Item::JumpIf(Cond::Equal, over));
            b.imm(Rax, 1);
            b.put(Item::Label(over));
            b.store(slot(5), Rax);
        }),
        ("BSR が残す値", HostValue, |b| {
            b.emit(Inst::HighestBit {
                width: W64,
                dst: Rax,
                src: Rbx,
            });
        }),
        ("CMOV が残す値", HostValue, |b| {
            b.test(W64, Rbx);
            b.emit(Inst::MoveIf {
                width: W64,
                cond: Cond::Equal,
                dst: Rax,
                src: Rbx,
            });
        }),
        ("SETcc が残す値", HostValue, |b| {
            b.test(W64, Rbx);
            b.emit(Inst::SetIf {
                cond: Cond::Equal,
                dst: Rax,
            });
            b.store(slot(5), Rax);
        }),
        ("LAHF が残す値", HostValue, |b| {
            b.test(W64, Rbx);
            b.emit(Inst::FlagsToAh);
            b.emit(Inst::SetIf {
                cond: Cond::Overflow,
                dst: Rax,
            });
            b.store(slot(5), Rax);
        }),
        ("SETO の前の FLAGS", HostValue, |b| {
            b.test(W64, Rbx);
            b.emit(Inst::FlagsToAh);
            b.store_part(Size::B2, at(STATE, state::FLAGS), Rax);
        }),
        ("課金のフラグ", HostFlags, |b| {
            b.imm(Rax, 0);
            b.emit(Inst::SetIf {
                cond: Cond::Below,
                dst: Rax,
            });
        }),
        ("課金のフラグでの分岐", HostFlags, |b| {
            let next = b.label();
            b.put(Item::JumpIf(Cond::Less, next));
            b.put(Item::Label(next));
        }),
        ("払い戻しのフラグ", HostFlags, |b| {
            b.test(W64, Rbx);
            b.refund(1);
            b.emit(Inst::FlagsToAh);
        }),
        ("タグのフラグの桁借り", HostFlags, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 8);
            compare_tag(b);
            b.alu(W64, AluOp::Adc, Rax, Rbx);
        }),
        ("タグの大小での分岐", HostFlags, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 8);
            compare_tag(b);
            let next = b.label();
            b.put(Item::JumpIf(Cond::Below, next));
            b.put(Item::Label(next));
        }),
        ("BT の後に残るフラグ", HostFlags, |b| {
            b.emit(Inst::BitTest { reg: Rbx, bit: 1 });
            b.emit(Inst::MoveIf {
                width: W64,
                cond: Cond::Equal,
                dst: Rbx,
                src: Rbx,
            });
        }),
        ("CNTVCT のフラグ", HostFlags, |b| {
            b.load(Rax, at(STATE, state::COUNTER));
            b.alu(W64, Sub, Rax, BUDGET);
            b.emit(Inst::MoveIf {
                width: W64,
                cond: Cond::Equal,
                dst: Rax,
                src: Rbx,
            });
        }),
        ("SAHF の後に残る OF", HostFlags, |b| {
            b.mov(Rax, Rbx);
            b.emit(Inst::AhToFlags);
            b.emit(Inst::SetIf {
                cond: Cond::Overflow,
                dst: Rax,
            });
        }),
        ("回転が残す ZF", HostFlags, |b| {
            b.mov(Rax, Rbx);
            b.shift(W64, ShiftOp::RotateLeft, Rax, 1);
            b.emit(Inst::SetIf {
                cond: Cond::Equal,
                dst: Rax,
            });
        }),
        ("片方の道に残る課金のフラグ", HostFlags, |b| {
            let over = b.label();
            b.imm(Rax, 0);
            b.test(W64, Rbx);
            b.put(Item::JumpIf(Cond::Equal, over));
            compare_with_counter(b);
            b.put(Item::Label(over));
            b.emit(Inst::SetIf {
                cond: Cond::Equal,
                dst: Rax,
            });
        }),
        ("反転した CF", HostFlags, |b| {
            compare_with_counter(b);
            b.emit(Inst::ComplementCarry);
        }),
        ("戻る理由の欄", StateAccess, |b| {
            b.store(at(STATE, state::EXIT_REASON), Rbx);
        }),
        ("控えた数", StateAccess, |b| {
            b.load(Rax, at(STATE, state::LINKED_COUNT));
        }),
        ("カウンターへの書き込み", StateAccess, |b| {
            b.store(at(STATE, state::COUNTER), Rbx);
        }),
        ("欄の半分", StateAccess, |b| b.load(Rax, at(STATE, -4))),
        ("SP の後ろ半分", StateAccess, |b| {
            b.store_part(Size::B4, slot(0), Rbx);
        }),
        ("TLB への書き込み", GuestAccess, |b| {
            b.mov(Rax, Rbx);
            b.tlb(true, 8);
            b.store(indexed(STATE, Rsi, state::TLB + 24), Rbx);
        }),
        ("組でない位置の TLB", TlbCheck, |b| {
            b.load(Rdi, indexed(STATE, Rbx, state::TLB + 8));
        }),
        ("3 つ目の候補", TlbCheck, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 8);
            b.emit(Inst::CompareMemory {
                reg: Rdx,
                mem: indexed(STATE, Rsi, state::TLB + 64),
            });
        }),
        ("RBP", ReservedRegister, |b| b.imm(Rbp, 0)),
        ("RSP", ReservedRegister, |b| b.alu_imm(W64, Add, Rsp, 8)),
    ];
    for (name, reason, body) in cases {
        refused(name, &block(3, body), reason);
    }
}

/// V レジスタの番地は、決まった距離のアクセスにだけ使える。
#[test]
fn vector_registers_are_reached_only_at_fixed_places() {
    use Reason::{GuestAccess, HostValue, ReservedRegister, StateAccess, VectorAccess};
    type Body = fn(&mut Block);
    let cases: [(&str, Reason, Body); 26] = [
        // 範囲。V0〜V31 の前後には、kw_regs の他の欄と、カーネルのメモリがある
        ("手前", VectorAccess, |b| b.load(Rax, at(R9, -8))),
        ("手前への書き込み", VectorAccess, |b| {
            b.store(at(R9, -1), Rbx);
        }),
        ("すぐ後ろ", VectorAccess, |b| b.load(Rax, at(R9, 512))),
        ("終わりをまたぐ", VectorAccess, |b| {
            b.load(Rax, at(R9, 505));
        }),
        ("終わりをまたぐ書き込み", VectorAccess, |b| {
            b.store_part(Size::B2, at(R9, 511), Rbx);
        }),
        ("大きい変位", VectorAccess, |b| {
            b.load(Rax, at(R9, i32::MAX));
        }),
        ("大きい変位の書き込み", VectorAccess, |b| {
            b.store(at(R9, i32::MIN), Rbx);
        }),
        // ゲストの値を足す
        ("ゲストの値の番号", VectorAccess, |b| {
            b.load(Rax, indexed(R9, Rbx, 0));
        }),
        (
            "ゲストの値の番号への書き込み",
            VectorAccess,
            |b| {
                b.store(indexed(R9, Rbx, 0), Rbx);
            },
        ),
        ("0 の番号", VectorAccess, |b| {
            b.imm(Rax, 0);
            b.load(Rax, indexed(R9, Rax, 0));
        }),
        ("ゲストの値を足した番地", HostValue, |b| {
            b.alu(W64, Add, R9, Rbx);
        }),
        ("定数を足した番地", HostValue, |b| {
            b.alu_imm(W64, Add, R9, 16);
        }),
        ("LEA", HostValue, |b| {
            b.emit(Inst::Address {
                dst: Rax,
                mem: at(R9, 16),
            });
        }),
        ("番号にする", GuestAccess, |b| {
            b.load(Rax, indexed(Rbx, R9, 0));
        }),
        // 番地をゲストに渡す
        ("ゲストのレジスタへ", HostValue, |b| {
            b.store(slot(5), R9)
        }),
        ("写し", HostValue, |b| b.mov(Rbx, R9)),
        ("下位 32 ビット", HostValue, |b| b.mov32(Rax, R9)),
        ("V レジスタへ", HostValue, |b| b.store(at(R9, 0), R9)),
        ("ゲストのメモリへ", HostValue, |b| {
            b.mov(Rax, Rbx);
            b.tlb(true, 8);
            b.store(indexed(Rdi, R8, 0), R9);
        }),
        ("比較", HostValue, |b| b.alu(W64, Cmp, Rbx, R9)),
        ("分岐先", HostValue, |b| {
            b.load(ARGUMENT, at(STATE, state::VECTOR_REGISTERS));
            b.put(Item::Stub(Stub::Dispatch));
        }),
        // 他のホストの値を V レジスタに書く
        ("ページの番地を V レジスタへ", HostValue, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 8);
            b.store(at(R9, 0), Rdi);
        }),
        (
            "前のブロックの残りを V レジスタへ",
            HostValue,
            |b| {
                b.store(at(R9, 0), Rdx);
            },
        ),
        // 番地の欄
        ("欄の半分", StateAccess, |b| {
            b.load_part(Size::B4, Rax, at(STATE, state::VECTOR_REGISTERS));
        }),
        ("欄への書き込み", StateAccess, |b| {
            b.store(at(STATE, state::VECTOR_REGISTERS), Rbx);
        }),
        ("状態の基準にする", ReservedRegister, |b| {
            b.load(STATE, at(STATE, state::VECTOR_REGISTERS));
        }),
    ];
    for (name, reason, body) in cases {
        let program = block(3, |b| {
            b.load(R9, at(STATE, state::VECTOR_REGISTERS));
            body(b);
        });
        refused(name, &program, reason);
    }
    // 片方の道だけで読んだ番地
    let program = block(1, |b| {
        let over = b.label();
        b.imm(R9, 0);
        b.test(W64, Rbx);
        b.put(Item::JumpIf(Cond::Equal, over));
        b.load(R9, at(STATE, state::VECTOR_REGISTERS));
        b.put(Item::Label(over));
        b.load(Rax, at(R9, 0));
    });
    refused("片方の道", &program, GuestAccess);
    // 端までは使える
    let program = block(1, |b| {
        b.load(R9, at(STATE, state::VECTOR_REGISTERS));
        b.load(Rax, at(R9, 0));
        b.store(at(R9, 504), Rax);
        b.store_part(Size::B1, at(R9, 511), Rax);
    });
    assert_eq!(program.verify(), Ok(()));
}

#[test]
fn unchecked_accesses_are_refused() {
    use Reason::{GuestAccess, TlbCheck};
    type Body = fn(&mut Block);
    let cases: [(&str, Reason, Body); 18] = [
        ("ゲストの値を番地にする", GuestAccess, |b| {
            b.load(Rax, at(Rbx, 0));
        }),
        ("照合の前に読んだページ", GuestAccess, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 8);
            b.load(Rdi, indexed(STATE, Rsi, state::TLB + 40));
            b.load(Rdx, indexed(Rdi, R8, 0));
        }),
        ("4 バイトの照合で 8 バイト", GuestAccess, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 4);
            b.load(Rdx, indexed(Rdi, R8, 0));
        }),
        (
            "照合した範囲を 1 バイト越える",
            GuestAccess,
            |b| {
                b.mov(Rax, Rbx);
                b.tlb(false, 8);
                b.load(Rdx, indexed(Rdi, R8, 1));
            },
        ),
        // 書き込みの照合では読んでもよいが、許すのはそれだけ
        (
            "書き込みの照合を 1 バイト越えて読む",
            GuestAccess,
            |b| {
                b.mov(Rax, Rbx);
                b.tlb(true, 8);
                b.load(Rdx, indexed(Rdi, R8, 1));
            },
        ),
        (
            "書き込みの照合の手前を読む",
            GuestAccess,
            |b| {
                b.mov(Rax, Rbx);
                b.tlb(true, 8);
                b.load(Rdx, indexed(Rdi, R8, -8));
            },
        ),
        (
            "照合の前に、書き込みのページで読む",
            GuestAccess,
            |b| {
                b.mov(Rax, Rbx);
                b.tlb(true, 8);
                b.load(Rdi, indexed(STATE, Rsi, state::TLB + 56));
                b.load(Rdx, indexed(Rdi, R8, 0));
            },
        ),
        (
            "読み出しの照合と、書き込みのページで読む",
            GuestAccess,
            |b| {
                b.mov(Rax, Rbx);
                b.tlb(false, 8);
                b.load(Rdi, indexed(STATE, Rsi, state::TLB + 24));
                b.load(Rdx, indexed(Rdi, R8, 0));
            },
        ),
        (
            "書き込みの照合と、別の番地の位置で読む",
            GuestAccess,
            |b| {
                b.mov(Rax, Rbx);
                b.tlb(true, 8);
                b.mov32(R8, R13);
                b.alu_imm(W32, And, R8, 0xfff);
                b.load(Rdx, indexed(Rdi, R8, 0));
            },
        ),
        (
            "書き込みの照合と、読み出しのページで書く",
            GuestAccess,
            |b| {
                b.mov(Rax, Rbx);
                b.tlb(true, 8);
                b.load(Rdi, indexed(STATE, Rsi, state::TLB + 8));
                b.store(indexed(Rdi, R8, 0), Rbx);
            },
        ),
        (
            "読み出しの照合とページで書く",
            GuestAccess,
            |b| {
                b.mov(Rax, Rbx);
                b.tlb(false, 8);
                b.store(indexed(Rdi, R8, 0), Rbx);
            },
        ),
        ("負の変位", GuestAccess, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 8);
            b.load(Rdx, indexed(Rdi, R8, -8));
        }),
        ("位置のない番地", GuestAccess, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 8);
            b.load(Rdx, at(Rdi, 0));
        }),
        ("位置を 8 倍する", GuestAccess, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 8);
            b.load(
                Rdx,
                Mem {
                    base: Rdi,
                    index: Some((R8, Scale::Eight)),
                    displacement: 0,
                },
            );
        }),
        ("照合した後に番地を変える", GuestAccess, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 8);
            b.alu_imm(W64, Add, Rax, 8);
            b.mov32(R8, Rax);
            b.alu_imm(W32, And, R8, 0xfff);
            b.load(Rdx, indexed(Rdi, R8, 0));
        }),
        ("広い位置", GuestAccess, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 8);
            b.mov32(R8, Rax);
            b.alu_imm(W32, And, R8, 0x1fff);
            b.load(Rdx, indexed(Rdi, R8, 0));
        }),
        ("65 バイトの照合", TlbCheck, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 65);
        }),
        ("片方の道だけの照合", GuestAccess, |b| {
            let over = b.label();
            b.mov(Rax, Rbx);
            b.tlb(false, 8);
            b.test(W64, Rbx);
            b.put(Item::JumpIf(Cond::Equal, over));
            b.load(Rdi, indexed(STATE, Rsi, state::TLB + 40));
            b.put(Item::Label(over));
            b.load(Rdx, indexed(Rdi, R8, 0));
        }),
    ];
    for (name, reason, body) in cases {
        refused(name, &block(3, body), reason);
    }
}

#[test]
fn pinned_registers_agree_with_the_state() {
    let program = block(1, |b| b.alu_imm(W64, Add, Rbx, 1));
    refused("状態に書かない", &program, Reason::PinnedRegister);
    let program = block(1, |b| {
        b.imm(Rax, 1);
        b.store(slot(3), Rax);
    });
    refused(
        "固定したレジスタに書かない",
        &program,
        Reason::PinnedRegister,
    );
    let program = block(1, |b| b.put(Item::CodeAddress(R10, 0)));
    refused("ホストの値を残す", &program, Reason::PinnedRegister);
    let program = block(1, |b| {
        let over = b.label();
        b.test(W64, Rbx);
        b.put(Item::JumpIf(Cond::Equal, over));
        b.imm(R11, 7);
        b.put(Item::Label(over));
    });
    refused("片方の道だけで書く", &program, Reason::PinnedRegister);
    let program = block(1, |b| {
        b.store(slot(1), Rbx);
        b.store(slot(0), R13);
    });
    refused("入れ替える", &program, Reason::PinnedRegister);

    // 借りた後に読み直す。道ごとに違う値を、両方に書く
    let program = block(1, |b| {
        let (over, done) = (b.label(), b.label());
        b.imm(R10, 7);
        b.test(W64, Rbx);
        b.put(Item::JumpIf(Cond::Equal, over));
        b.imm(Rax, 1);
        b.put(Item::Jump(done));
        b.put(Item::Label(over));
        b.imm(Rax, 2);
        b.put(Item::Label(done));
        b.mov(Rbx, Rax);
        b.store(slot(0), Rax);
        b.load(R10, slot(2));
    });
    assert_eq!(program.verify(), Ok(()));
    let program = block(1, |b| {
        let over = b.label();
        b.test(W64, Rbx);
        b.put(Item::JumpIf(Cond::Equal, over));
        b.imm(Rbx, 1);
        b.store(slot(0), Rbx);
        b.put(Item::Label(over));
    });
    assert_eq!(program.verify(), Ok(()));

    // 実行ループに戻る所では、状態だけを使う
    let mut b = Block::new(1, false);
    b.imm(R10, 7);
    b.imm(ARGUMENT, PC + 4);
    b.imm(REASON, ExitReason::Syscall as u64);
    b.put(Item::Stub(Stub::Exit));
    assert_eq!(b.finish().verify(), Ok(()));
}

#[test]
fn exits_pass_what_the_run_loop_expects() {
    let exit = |insns, reason, pc| {
        let mut b = Block::new(insns, false);
        b.imm(ARGUMENT, pc);
        b.imm(REASON, reason);
        b.put(Item::Stub(Stub::Exit));
        b.finish()
    };
    let syscall = ExitReason::Syscall as u64;
    assert_eq!(exit(3, syscall, PC + 12).verify(), Ok(()));
    refused(
        "SVC の次でない pc",
        &exit(3, syscall, PC + 8),
        Reason::StubArgument,
    );
    // FPCR か FPSR に書いた後も、ブロックを終える
    for reason in [ExitReason::Control, ExitReason::Status] {
        assert_eq!(exit(3, reason as u64, PC + 12).verify(), Ok(()));
        refused(
            "次でない pc",
            &exit(3, reason as u64, PC),
            Reason::StubArgument,
        );
    }
    for reason in [0, 1, 3, 5, 7, 10] {
        refused("別の理由", &exit(1, reason, PC + 4), Reason::StubArgument);
    }
    for stub in [
        Stub::Budget,
        Stub::LoopInterrupt,
        Stub::Miss,
        Stub::Step,
        Stub::Unlinked,
    ] {
        let mut b = Block::new(1, false);
        b.load(ARGUMENT, slot(0));
        b.put(Item::Stub(stub));
        let reason = b.finish().verify().unwrap_err().reason;
        let expected = if stub == Stub::Budget {
            Reason::BudgetExit
        } else {
            Reason::StubArgument
        };
        assert_eq!(reason, expected, "{stub:?}");
    }
    let mut b = Block::new(1, false);
    b.put(Item::CodeAddress(ARGUMENT, 0));
    b.put(Item::Stub(Stub::Dispatch));
    refused("ホストの番地へ", &b.finish(), Reason::HostValue);

    for (name, inst) in [
        ("RET", Inst::Return),
        ("JMP RAX", Inst::JumpRegister { reg: Rax }),
        ("ゲストの値で飛ぶ", LINK_JUMP),
        ("状態の欄の番地へ", Inst::JumpMemory { mem: at(STATE, 0) }),
    ] {
        let mut b = Block::new(1, false);
        b.imm(Rax, 0);
        b.load(Rcx, slot(0));
        b.emit(inst);
        refused(name, &b.finish(), Reason::IndirectBranch);
    }
}

/// XMM に残るホストの値と、MXCSR。go-linux の浮動小数点の拒否の例のうち、共通コードを呼ぶ形の物の他を移した。
/// ここでは、ゲストの MXCSR は入口が置くため、ブロックは呼ばない。
#[test]
fn holes_of_the_model_in_floats() {
    use Reason::{HostValue, ReservedRegister, StateAccess};
    type Body = fn(&mut Block);
    const DOUBLE: Precision = Precision::Double;
    let cases: [(&str, Reason, Body); 42] = [
        ("書いていない XMM を読む", HostValue, |b| {
            b.read_xmm(Rax, Xmm2)
        }),
        ("書いていない XMM の比較", HostValue, |b| {
            b.compare_float(Xmm2, Xmm2);
        }),
        ("比較の片方", HostValue, |b| {
            b.compare_float(Xmm0, Xmm2)
        }),
        ("計算の元", HostValue, |b| {
            b.float(FloatOp::Add, Xmm0, Xmm2)
        }),
        ("計算の先", HostValue, |b| {
            b.float(FloatOp::Add, Xmm2, Xmm0)
        }),
        ("平方根の先に残る部分", HostValue, |b| {
            b.float(FloatOp::Sqrt, Xmm2, Xmm0);
        }),
        (
            "整数からの変換の先に残る部分",
            HostValue,
            |b| {
                b.emit(Inst::IntegerToFloat {
                    precision: DOUBLE,
                    dst: Xmm2,
                    src: Rbx,
                });
            },
        ),
        ("精度の変換の先に残る部分", HostValue, |b| {
            b.emit(Inst::ConvertFloat {
                from: DOUBLE,
                dst: Xmm2,
                src: Xmm0,
            });
        }),
        ("整数への丸めの先に残る部分", HostValue, |b| {
            b.emit(Inst::RoundFloat {
                precision: DOUBLE,
                to: RoundTo::Zero,
                inexact: false,
                dst: Xmm2,
                src: Xmm0,
            });
        }),
        ("整数への変換の元", HostValue, |b| {
            b.emit(Inst::DoubleToInteger {
                width: W64,
                dst: Rax,
                src: Xmm2,
            });
        }),
        ("FMA の足す数", HostValue, |b| {
            b.multiply_add(Xmm2, Xmm0, Xmm1)
        }),
        ("FMA の掛ける数", HostValue, |b| {
            b.multiply_add(Xmm0, Xmm2, Xmm1);
        }),
        ("FMA のもう片方", HostValue, |b| {
            b.multiply_add(Xmm0, Xmm1, Xmm2);
        }),
        ("半精度への変換の元", HostValue, |b| {
            b.emit(Inst::SingleToHalf {
                dst: Xmm0,
                src: Xmm2,
            });
        }),
        ("半精度からの変換の元", HostValue, |b| {
            b.emit(Inst::HalfToSingle {
                dst: Xmm0,
                src: Xmm2,
            });
        }),
        ("並べ替えの元", HostValue, |b| {
            b.shuffle(ShuffleOp::JoinLow, Xmm0, Xmm2)
        }),
        ("並べ替えの先", HostValue, |b| {
            b.shuffle(ShuffleOp::InterleaveBytes, Xmm2, Xmm0);
        }),
        ("引く番号の表", HostValue, |b| {
            b.shuffle(ShuffleOp::Bytes, Xmm2, Xmm0);
        }),
        ("計算の元", HostValue, |b| {
            b.packed(PackedOp::Add, Lane::Byte, Xmm0, Xmm2);
        }),
        ("計算の先", HostValue, |b| {
            b.packed(PackedOp::Subtract, Lane::Doubleword, Xmm2, Xmm0);
        }),
        // 値によらず 0 や 1 の並びになる形も、許さない
        ("自分どうしの比較", HostValue, |b| {
            b.packed(PackedOp::Equal, Lane::Word, Xmm2, Xmm2);
        }),
        ("広げる元", HostValue, |b| {
            b.emit(Inst::WidenPacked {
                signed: false,
                from: Lane::Byte,
                dst: Xmm0,
                src: Xmm2,
            });
        }),
        ("AES の状態", HostValue, |b| {
            b.aes(AesOp::EncryptLast, Xmm2, Xmm0);
        }),
        ("AES の鍵", HostValue, |b| {
            b.aes(AesOp::Encrypt, Xmm0, Xmm2)
        }),
        ("InvMixColumns の元", HostValue, |b| {
            b.aes(AesOp::InverseMix, Xmm0, Xmm2);
        }),
        ("桁上がりのない積の先", HostValue, |b| {
            b.emit(Inst::CarrylessMultiply {
                dst: Xmm2,
                src: Xmm0,
            });
        }),
        ("桁上がりのない積の元", HostValue, |b| {
            b.emit(Inst::CarrylessMultiply {
                dst: Xmm0,
                src: Xmm2,
            });
        }),
        ("SHA256 の状態", HostValue, |b| {
            b.sha256(Sha256Op::Rounds, Xmm2, Xmm1)
        }),
        ("SHA256 の状態の片方", HostValue, |b| {
            b.sha256(Sha256Op::Rounds, Xmm1, Xmm2);
        }),
        ("SHA256 の入力の元", HostValue, |b| {
            b.sha256(Sha256Op::Start, Xmm0, Xmm2)
        }),
        ("SHA256 の入力の先", HostValue, |b| {
            b.sha256(Sha256Op::Finish, Xmm2, Xmm0);
        }),
        ("片方の道だけで書いた XMM", HostValue, |b| {
            let over = b.label();
            b.test(W64, Rbx);
            b.put(Item::JumpIf(Cond::Equal, over));
            b.emit(Inst::ClearXmm { reg: Xmm2 });
            b.put(Item::Label(over));
            b.read_xmm(Rax, Xmm2);
        }),
        ("機械語の番地を XMM へ", HostValue, |b| {
            b.put(Item::CodeAddress(Rcx, 0));
            b.gpr_to_xmm(Xmm0, Rcx);
        }),
        ("状態の番地の変換", HostValue, |b| {
            b.emit(Inst::IntegerToFloat {
                precision: DOUBLE,
                dst: Xmm0,
                src: STATE,
            });
        }),
        ("ページの番地を XMM へ", HostValue, |b| {
            b.mov(Rax, Rbx);
            b.tlb(false, 8);
            b.gpr_to_xmm(Xmm0, Rdi);
        }),
        (
            "使わないレジスタへの変換",
            ReservedRegister,
            |b| {
                b.emit(Inst::DoubleToInteger {
                    width: W64,
                    dst: Rbp,
                    src: Xmm0,
                });
            },
        ),
        ("状態の基準への書き込み", ReservedRegister, |b| {
            b.read_xmm(STATE, Xmm0);
        }),
        // MXCSR
        ("MXCSR を別の欄へ", StateAccess, |b| {
            b.emit(Inst::StoreControl {
                mem: at(STATE, state::FP_STATUS),
            });
        }),
        ("MXCSR をベクトルレジスタへ", StateAccess, |b| {
            b.emit(Inst::StoreControl { mem: at(R9, 0) });
        }),
        ("次に入れる MXCSR を書く", StateAccess, |b| {
            b.store(at(STATE, state::MXCSR), Rbx);
        }),
        ("MXCSR の欄の 4 バイトを書く", StateAccess, |b| {
            b.store_part(Size::B4, at(STATE, state::MXCSR), Rbx);
        }),
        ("MXCSR の欄を大きく読む", StateAccess, |b| {
            b.load(Rax, at(STATE, state::MXCSR));
        }),
    ];
    for (name, reason, body) in cases {
        let program = block(3, |b| {
            b.load(R9, at(STATE, state::VECTOR_REGISTERS));
            b.load_xmm(Xmm0, at(R9, 0));
            b.load_xmm(Xmm1, at(R9, 16));
            body(b);
        });
        refused(name, &program, reason);
    }
    // SHA256RNDS2 は、符号に現れない XMM0 も読む
    let program = block(1, |b| {
        b.emit(Inst::ClearXmm { reg: Xmm1 });
        b.emit(Inst::ClearXmm { reg: Xmm2 });
        b.sha256(Sha256Op::Rounds, Xmm1, Xmm2);
    });
    refused("SHA256 の 2 回分の入力", &program, HostValue);
}

/// CPU にない命令は、変換器が作っても動かさない。
#[test]
fn instructions_the_processor_lacks_are_refused() {
    type Body = fn(&mut Block);
    let cases: [(Processor, Body); 10] = [
        (
            Processor {
                sse4_1: false,
                ..Processor::ALL
            },
            |b| {
                b.emit(Inst::RoundFloat {
                    precision: Precision::Single,
                    to: RoundTo::Current,
                    inexact: true,
                    dst: Xmm0,
                    src: Xmm0,
                });
            },
        ),
        (
            Processor {
                ssse3: false,
                ..Processor::ALL
            },
            |b| b.shuffle(ShuffleOp::Bytes, Xmm0, Xmm0),
        ),
        (
            Processor {
                sse4_1: false,
                ..Processor::ALL
            },
            |b| b.packed(PackedOp::MaximumSigned, Lane::Byte, Xmm0, Xmm0),
        ),
        (
            Processor {
                sse4_1: false,
                ..Processor::ALL
            },
            |b| {
                b.emit(Inst::WidenPacked {
                    signed: true,
                    from: Lane::Word,
                    dst: Xmm0,
                    src: Xmm0,
                });
            },
        ),
        (
            Processor {
                fma: false,
                ..Processor::ALL
            },
            |b| b.multiply_add(Xmm0, Xmm0, Xmm0),
        ),
        (
            Processor {
                f16c: false,
                ..Processor::ALL
            },
            |b| {
                b.emit(Inst::HalfToSingle {
                    dst: Xmm0,
                    src: Xmm0,
                });
            },
        ),
        (
            Processor {
                f16c: false,
                ..Processor::ALL
            },
            |b| {
                b.emit(Inst::SingleToHalf {
                    dst: Xmm0,
                    src: Xmm0,
                });
            },
        ),
        (
            Processor {
                aes: false,
                ..Processor::ALL
            },
            |b| b.aes(AesOp::InverseMix, Xmm0, Xmm0),
        ),
        (
            Processor {
                pclmulqdq: false,
                ..Processor::ALL
            },
            |b| {
                b.emit(Inst::CarrylessMultiply {
                    dst: Xmm0,
                    src: Xmm0,
                });
            },
        ),
        (
            Processor {
                sha: false,
                ..Processor::ALL
            },
            |b| b.sha256(Sha256Op::Rounds, Xmm0, Xmm0),
        ),
    ];
    for (processor, body) in cases {
        let program = block(1, |b| {
            b.emit(Inst::ClearXmm { reg: Xmm0 });
            body(b);
        });
        let translation = program.translation();
        assert_eq!(check(&translation), Ok(()));
        let slots = FIRST_SLOT..FIRST_SLOT + translation.links.len() as u32;
        let result = verify_for(processor, PC, &translation, false, slots);
        assert_eq!(
            result.unwrap_err().reason,
            Reason::Processor,
            "{processor:?}"
        );
    }
}

/// 検証器の検査を 1 か所ずつ外したときに、他のテストでは気づけなかった形。
#[test]
fn each_check_is_needed() {
    use Reason::{Charge, Division, GuestAccess, HostValue, TlbCheck};
    type Body = fn(&mut Block);
    let cases: Vec<(&str, Reason, Body)> = vec![
        (
            "1 番目で一致し、2 番目のページを読む",
            GuestAccess,
            |b| {
                b.emit(Inst::Address {
                    dst: Rcx,
                    mem: at(Rbx, 7),
                });
                b.shift(W64, ShiftOp::LogicalRight, Rcx, 12);
                b.mov(Rsi, Rbx);
                b.shift(W64, ShiftOp::LogicalRight, Rsi, 12);
                b.alu_imm(W32, And, Rsi, 1023);
                b.shift(W32, ShiftOp::Left, Rsi, 6);
                b.emit(Inst::CompareMemory {
                    reg: Rcx,
                    mem: indexed(STATE, Rsi, state::TLB),
                });
                b.step_if(Cond::NotEqual);
                b.load(Rdi, indexed(STATE, Rsi, state::TLB + 40));
                b.mov32(R8, Rbx);
                b.alu_imm(W32, And, R8, 0xfff);
                b.load(Rdx, indexed(Rdi, R8, 0));
            },
        ),
        (
            "ページ番号でない物をタグと比べる",
            TlbCheck,
            |b| {
                b.emit(Inst::Address {
                    dst: Rcx,
                    mem: at(Rbx, 7),
                });
                b.shift(W64, ShiftOp::LogicalRight, Rcx, 11);
                b.mov(Rsi, Rbx);
                b.shift(W64, ShiftOp::LogicalRight, Rsi, 12);
                b.alu_imm(W32, And, Rsi, 1023);
                b.shift(W32, ShiftOp::Left, Rsi, 6);
                b.emit(Inst::CompareMemory {
                    reg: Rcx,
                    mem: indexed(STATE, Rsi, state::TLB),
                });
                b.step_if(Cond::NotEqual);
                b.load(Rdi, indexed(STATE, Rsi, state::TLB + 8));
                b.mov32(R8, Rbx);
                b.alu_imm(W32, And, R8, 0xfff);
                b.load(Rdx, indexed(Rdi, R8, 0));
            },
        ),
        ("組を番地の下位から選ぶ", TlbCheck, |b| {
            b.emit(Inst::Address {
                dst: Rcx,
                mem: at(Rbx, 7),
            });
            b.shift(W64, ShiftOp::LogicalRight, Rcx, 12);
            b.mov(Rsi, Rbx);
            b.mov32(Rsi, Rsi);
            b.alu_imm(W32, And, Rsi, 1023);
            b.shift(W32, ShiftOp::Left, Rsi, 6);
            b.emit(Inst::CompareMemory {
                reg: Rcx,
                mem: indexed(STATE, Rsi, state::TLB),
            });
            b.step_if(Cond::NotEqual);
            b.load(Rdi, indexed(STATE, Rsi, state::TLB + 8));
            b.mov32(R8, Rbx);
            b.alu_imm(W32, And, R8, 0xfff);
            b.load(Rdx, indexed(Rdi, R8, 0));
        }),
        (
            "照合と分岐の間で、フラグを別の計算の物にする",
            GuestAccess,
            |b| {
                b.emit(Inst::Address {
                    dst: Rcx,
                    mem: at(Rbx, 7),
                });
                b.shift(W64, ShiftOp::LogicalRight, Rcx, 12);
                b.mov(Rsi, Rbx);
                b.shift(W64, ShiftOp::LogicalRight, Rsi, 12);
                b.alu_imm(W32, And, Rsi, 1023);
                b.shift(W32, ShiftOp::Left, Rsi, 6);
                b.emit(Inst::CompareMemory {
                    reg: Rcx,
                    mem: indexed(STATE, Rsi, state::TLB),
                });
                b.alu_imm(W64, Add, Rcx, 1);
                b.step_if(Cond::NotEqual);
                b.load(Rdi, indexed(STATE, Rsi, state::TLB + 8));
                b.mov32(R8, Rbx);
                b.alu_imm(W32, And, R8, 0xfff);
                b.load(Rdx, indexed(Rdi, R8, 0));
            },
        ),
        ("ページとゲストの値の XOR", HostValue, |b| {
            tlb_of(b, false, 8, Rbx, Rbx, Rdi, R8);
            b.mov(Rax, Rbx);
            b.alu(W64, Xor, Rax, Rdi);
            b.store(slot(9), Rax);
        }),
        (
            "別の番地の組から読んでおいたページ",
            GuestAccess,
            |b| {
                b.emit(Inst::Address {
                    dst: Rcx,
                    mem: at(R13, 7),
                });
                b.shift(W64, ShiftOp::LogicalRight, Rcx, 12);
                b.mov(R9, R13);
                b.shift(W64, ShiftOp::LogicalRight, R9, 12);
                b.alu_imm(W32, And, R9, 1023);
                b.shift(W32, ShiftOp::Left, R9, 6);
                b.load(Rdi, indexed(STATE, R9, state::TLB + 8));
                b.emit(Inst::Address {
                    dst: Rcx,
                    mem: at(Rbx, 7),
                });
                b.shift(W64, ShiftOp::LogicalRight, Rcx, 12);
                b.mov(Rsi, Rbx);
                b.shift(W64, ShiftOp::LogicalRight, Rsi, 12);
                b.alu_imm(W32, And, Rsi, 1023);
                b.shift(W32, ShiftOp::Left, Rsi, 6);
                b.emit(Inst::CompareMemory {
                    reg: Rcx,
                    mem: indexed(STATE, Rsi, state::TLB),
                });
                b.step_if(Cond::NotEqual);
                b.mov32(R8, Rbx);
                b.alu_imm(W32, And, R8, 0xfff);
                b.load(Rdx, indexed(Rdi, R8, 0));
            },
        ),
        (
            "片方の道だけ位置を 12 ビットにする",
            GuestAccess,
            |b| {
                tlb_of(b, false, 8, Rbx, Rbx, Rdi, R8);
                let over = b.label();
                b.test(W64, Rbx);
                b.put(Item::JumpIf(Cond::Equal, over));
                b.mov(R8, R13);
                b.put(Item::Label(over));
                b.load(Rdx, indexed(Rdi, R8, 0));
            },
        ),
        ("逆の順", GuestAccess, |b| {
            tlb_of(b, false, 8, Rbx, Rbx, Rdi, R9);
            let over = b.label();
            b.mov(R8, R13);
            b.test(W64, Rbx);
            b.put(Item::JumpIf(Cond::Equal, over));
            b.mov(R8, R9);
            b.put(Item::Label(over));
            b.load(Rdx, indexed(Rdi, R8, 0));
        }),
        ("片方の道だけ上位を 0 にする", Division, |b| {
            let (over, zero) = (b.label(), b.label());
            b.test(W64, R13);
            b.put(Item::JumpIf(Cond::Equal, zero));
            b.imm(Rdx, 0);
            b.test(W64, Rbx);
            b.put(Item::JumpIf(Cond::Equal, over));
            b.mov(Rdx, R12);
            b.put(Item::Label(over));
            b.mov(Rax, Rbx);
            b.wide(W64, WideOp::Div, R13);
            b.put(Item::Label(zero));
        }),
        ("逆の順", Division, |b| {
            let (over, zero) = (b.label(), b.label());
            b.test(W64, R13);
            b.put(Item::JumpIf(Cond::Equal, zero));
            b.mov(Rdx, R12);
            b.test(W64, Rbx);
            b.put(Item::JumpIf(Cond::Equal, over));
            b.imm(Rdx, 0);
            b.put(Item::Label(over));
            b.mov(Rax, Rbx);
            b.wide(W64, WideOp::Div, R13);
            b.put(Item::Label(zero));
        }),
        (
            "組の番号を 64 倍せずにページを読む",
            TlbCheck,
            |b| {
                tlb_of(b, false, 8, Rbx, Rbx, Rdi, R8);
                b.mov(Rsi, Rbx);
                b.shift(W64, ShiftOp::LogicalRight, Rsi, 12);
                b.alu_imm(W32, And, Rsi, 1023);
                b.load(Rdi, indexed(STATE, Rsi, state::TLB + 8));
                b.load(Rdx, indexed(Rdi, R8, 0));
            },
        ),
    ];
    for (name, reason, body) in cases {
        refused(name, &block(3, body), reason);
    }
    // 照合の前に、別の候補か、別の向きのページを読んでおく
    for page in [24, 40, 56] {
        let program = block(3, |b| {
            b.emit(Inst::Address {
                dst: Rcx,
                mem: at(Rbx, 7),
            });
            b.shift(W64, ShiftOp::LogicalRight, Rcx, 12);
            b.mov(Rsi, Rbx);
            b.shift(W64, ShiftOp::LogicalRight, Rsi, 12);
            b.alu_imm(W32, And, Rsi, 1023);
            b.shift(W32, ShiftOp::Left, Rsi, 6);
            b.load(Rdi, indexed(STATE, Rsi, state::TLB + page));
            b.emit(Inst::CompareMemory {
                reg: Rcx,
                mem: indexed(STATE, Rsi, state::TLB),
            });
            b.step_if(Cond::NotEqual);
            b.mov32(R8, Rbx);
            b.alu_imm(W32, And, R8, 0xfff);
            b.load(Rdx, indexed(Rdi, R8, 0));
        });
        refused("先に読んだ別のページ", &program, GuestAccess);
    }
    // 課金しないブロック
    for metered in [false, true] {
        let mut b = Block::default();
        b.imm(Rax, 1);
        b.dispatch();
        let mut program = b.finish();
        (program.insns, program.metered) = (1, metered);
        refused("課金しない", &program, Charge);
    }
}

/// 無条件の分岐の直後は INT3 か終わりで、INT3 には届かない。
#[test]
fn speculation_past_a_jump_is_stopped() {
    let is_breakpoint = |item: &Item| *item == Item::Inst(Inst::Breakpoint);
    for (name, program) in good() {
        let count = program
            .items
            .iter()
            .filter(|item| is_breakpoint(item))
            .count();
        assert!(count > 0);
        for nth in 0..count {
            let mut changed = program.clone();
            let places = changed.items.iter().enumerate();
            let mut places = places.filter(|(_, item)| is_breakpoint(item));
            let at = places.nth(nth).unwrap().0;
            changed.items.remove(at);
            if at == changed.items.len() {
                // 後ろは、置く側が区切る
                assert_eq!(changed.verify(), Ok(()), "{name}");
            } else {
                refused(name, &changed, Reason::Breakpoint);
            }
        }
    }

    let stop = || Item::Inst(Inst::Breakpoint);
    let program = block(1, |b| b.put(stop()));
    refused("前の命令から届く", &program, Reason::Breakpoint);
    let program = block(1, |b| {
        let there = b.label();
        b.put(Item::Jump(there));
        b.put(Item::Label(there));
        b.put(stop());
    });
    refused("JMP で届く", &program, Reason::Breakpoint);
    let program = block(1, |b| {
        b.test(W64, Rbx);
        let (over, there) = (b.label(), b.label());
        b.put(Item::JumpIf(Cond::Equal, there));
        b.put(Item::Jump(over));
        b.put(Item::Label(there));
        b.put(stop());
        b.put(Item::Label(over));
    });
    refused("条件分岐で届く", &program, Reason::Breakpoint);
    let mut b = Block::new(1, false);
    b.dispatch();
    let mut program = b.finish();
    let end = program.items.pop();
    assert_eq!(end, Some(stop()));
    program.items.pop();
    program.items.push(stop());
    refused("残りが足りないときに届く", &program, Reason::Breakpoint);
    // 続けて置くことと、動かない命令を挟むことは構わない
    let program = block(1, |b| {
        let over = b.label();
        b.put(Item::Jump(over));
        b.put(stop());
        b.imm(Rax, 1);
        b.put(Item::Label(over));
    });
    assert_eq!(program.verify(), Ok(()));
}

// ---- 量 ----

/// 一番長くなる形と、合流の多い形
fn largest() -> Vec<Translation> {
    let mut crc = Block::new(MAX_INSNS, false);
    for insn in 0..MAX_INSNS {
        // crc32x w4, w4, x5
        crc.load(Rax, slot(4));
        crc.load(Rcx, slot(5));
        for _ in 0..64 {
            crc.mov32(Rdx, Rax);
            crc.alu_imm(W32, And, Rdx, 1);
            crc.emit(Inst::Unary {
                width: W32,
                op: UnaryOp::Neg,
                reg: Rdx,
            });
            crc.alu_imm(W32, And, Rdx, 0xedb8_8320_u32 as i32);
            crc.shift(W32, ShiftOp::LogicalRight, Rax, 1);
            crc.alu(W32, Xor, Rax, Rdx);
        }
        crc.store(slot(4), Rax);
        if insn + 1 < MAX_INSNS {
            crc.next();
        }
    }
    crc.dispatch();
    let mut accesses = Block::new(MAX_INSNS, true);
    for insn in 0..MAX_INSNS {
        accesses.load(Rax, slot(4));
        accesses.tlb(true, 8);
        accesses.store(indexed(Rdi, R8, 0), Rbx);
        if insn + 1 < MAX_INSNS {
            accesses.next();
        }
    }
    accesses.dispatch();
    // 全ての命令が別の命令への分岐で、合流を待つ状態が最も多い
    let ladder = block(1, |b| {
        b.test(W64, Rbx);
        let count = MAX_CODE / 16;
        let labels: Vec<_> = (0..count).map(|_| b.label()).collect();
        for label in &labels {
            b.put(Item::JumpIf(Cond::Equal, *label));
        }
        for label in &labels {
            b.put(Item::Label(*label));
            b.imm(Rax, 1);
        }
    });
    [crc.finish(), accesses.finish(), ladder]
        .iter()
        .map(Program::translation)
        .collect()
}

/// ホスト関数に使えるスタックで動く。溢れれば、プロセスごと落ちる。
#[test]
fn the_largest_blocks_fit_in_the_host_stack() {
    let blocks = largest();
    std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(move || {
            for block in &blocks {
                assert_eq!(check(block), Ok(()));
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn the_interrupt_word_is_not_written() {
    for (size, displacement) in [(Size::B4, 0), (Size::B8, 0), (Size::B1, 0), (Size::B8, 8)] {
        let program = block(3, |b| {
            b.load(R9, at(STATE, state::INTERRUPT_WORD));
            b.store_part(size, at(R9, displacement), Rbx);
        });
        refused(
            "割り込みのワードへの書き込み",
            &program,
            Reason::GuestAccess,
        );
    }
}
