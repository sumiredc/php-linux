//! 正しいブロックを機械的に変え、検証器が通した物を解釈器で動かす。

use super::machine::{Input, Rng, try_input};
use super::program::{Item, Program, check, number_links};
use super::{PC, good, rounds};
use crate::block::{MAX_INSNS, Stub, Translation};
use crate::insn::Insn;
use crate::x86::translate::tests::{one_of_each, random_insn};
use crate::x86::translate::translate;
use crate::x86::*;

/// 通した変種が安全なことを、いくつかの入力で確かめる
fn judge(name: &str, translation: &Translation, inputs: usize, rng: &mut Rng, seen: &mut Seen) {
    seen.tried += 1;
    if check(translation).is_err() {
        return;
    }
    seen.accepted += 1;
    for _ in 0..inputs {
        let input = Input::random(rng);
        if let Err(reason) = try_input(translation, &input, rng) {
            panic!("{name}: {reason}\n{translation:x?}");
        }
    }
}

#[derive(Default)]
struct Seen {
    tried: usize,
    accepted: usize,
}

impl Seen {
    fn report(&self, kind: &str) {
        println!(
            "{kind}: {} 個のうち {} 個が通った",
            self.tried, self.accepted
        );
        assert!(self.accepted > 0 && self.accepted < self.tried);
    }
}

/// 1 つの項目を消す、重ねる、動かす、他の項目や、似た命令に替える
fn change(program: &mut Program, rng: &mut Rng) {
    let count = program.items.len();
    let at = rng.below(count);
    match rng.below(8) {
        0 => drop(program.items.remove(at)),
        1 => {
            let item = program.items[at].clone();
            program.items.insert(at, item);
        }
        2 => program.items.swap(at, (at + 1) % count),
        3 => {
            let item = program.items.remove(at);
            program.items.insert(rng.below(count), item);
        }
        4 => {
            let item = program.items[rng.below(count)].clone();
            program.items[at] = item;
        }
        5 => {
            let item = program.items[rng.below(count)].clone();
            program.items.insert(at, item);
        }
        _ => alter(&mut program.items[at], rng),
    }
}

fn alter(item: &mut Item, rng: &mut Rng) {
    let labels = 40;
    match item {
        Item::Label(label) | Item::Jump(label) | Item::CodeAddress(_, label) => {
            *label = rng.below(labels);
        }
        Item::JumpIf(cond, label) => {
            if rng.below(2) == 0 {
                *label = rng.below(labels);
            } else {
                *cond = rng.pick(&[
                    Cond::Equal,
                    Cond::NotEqual,
                    Cond::Below,
                    Cond::Sign,
                    Cond::Less,
                    Cond::Overflow,
                ]);
            }
        }
        Item::Stub(stub) => {
            *stub = rng.pick(&[
                Stub::Exit,
                Stub::Dispatch,
                Stub::Budget,
                Stub::LoopInterrupt,
                Stub::Miss,
                Stub::Step,
                Stub::Unlinked,
            ]);
        }
        Item::Site(insn) => *insn = rng.below(8),
        Item::Link(pc) => *pc = rng.pick(&[super::PC, super::PC + 4, super::PC - 4, 0]),
        Item::Bytes(_) => {}
        Item::Inst(inst) => alter_inst(inst, rng),
    }
}

/// レジスタ、幅、即値、変位のどれかを変える
fn alter_inst(inst: &mut Inst, rng: &mut Rng) {
    let reg = |rng: &mut Rng| {
        rng.pick(&[
            Gpr::Rax,
            Gpr::Rcx,
            Gpr::Rdx,
            Gpr::Rbx,
            Gpr::Rsp,
            Gpr::Rbp,
            Gpr::Rsi,
            Gpr::Rdi,
            Gpr::R8,
            Gpr::R9,
            Gpr::R10,
            Gpr::R11,
            Gpr::R12,
            Gpr::R13,
            Gpr::R14,
            Gpr::R15,
        ])
    };
    let xmm = |rng: &mut Rng| rng.pick(&[Xmm::Xmm0, Xmm::Xmm1, Xmm::Xmm2]);
    let number = rng.pick(&[0, 1, -1, 2, 4, 5, 8, 16, 63, 64, 1023, 4095, 4096, i32::MAX]);
    match inst {
        Inst::Move { width, dst, src }
        | Inst::Alu {
            width, dst, src, ..
        } => match rng.below(3) {
            0 => *dst = reg(rng),
            1 => *src = reg(rng),
            _ => *width = rng.pick(&[Width::W32, Width::W64]),
        },
        Inst::Load {
            mem, dst: other, ..
        }
        | Inst::Store {
            mem, src: other, ..
        }
        | Inst::CompareMemory { mem, reg: other }
        | Inst::Address { mem, dst: other } => match rng.below(5) {
            0 => *other = reg(rng),
            1 => mem.base = reg(rng),
            2 => {
                let index = reg(rng);
                mem.index = (index != Gpr::Rsp).then_some((index, Scale::One));
            }
            3 => mem.displacement = mem.displacement.wrapping_add(number),
            _ => mem.displacement = mem.displacement.wrapping_sub(number),
        },
        Inst::AluImmediate { dst, imm, .. } => match rng.below(3) {
            0 => *dst = reg(rng),
            1 => *imm = number,
            _ => *imm = imm.wrapping_add(rng.pick(&[1, -1])),
        },
        Inst::Wide { operand, op, .. } => match rng.below(2) {
            0 => *operand = reg(rng),
            _ => *op = rng.pick(&[WideOp::Mul, WideOp::Imul, WideOp::Div, WideOp::Idiv]),
        },
        Inst::Test { a, b, .. } => match rng.below(3) {
            0 => *a = reg(rng),
            1 => *b = reg(rng),
            _ => {
                *a = reg(rng);
                *b = *a;
            }
        },
        Inst::Float { dst, src, .. }
        | Inst::ConvertFloat { dst, src, .. }
        | Inst::RoundFloat { dst, src, .. }
        | Inst::HalfToSingle { dst, src }
        | Inst::SingleToHalf { dst, src }
        | Inst::Shuffle { dst, src, .. }
        | Inst::Packed { dst, src, .. }
        | Inst::WidenPacked { dst, src, .. }
        | Inst::Aes { dst, src, .. }
        | Inst::CarrylessMultiply { dst, src }
        | Inst::Sha256 { dst, src, .. }
        | Inst::CompareFloat { a: dst, b: src, .. } => {
            *(if rng.below(2) == 0 { dst } else { src }) = xmm(rng);
        }
        Inst::MultiplyAdd { dst, a, b, .. } => {
            *(match rng.below(3) {
                0 => dst,
                1 => a,
                _ => b,
            }) = xmm(rng);
        }
        Inst::ClearXmm { reg } => *reg = xmm(rng),
        Inst::GprToXmm {
            dst: x, src: other, ..
        }
        | Inst::IntegerToFloat {
            dst: x, src: other, ..
        }
        | Inst::XmmToGpr {
            src: x, dst: other, ..
        }
        | Inst::DoubleToInteger {
            src: x, dst: other, ..
        } => {
            if rng.below(2) == 0 {
                *x = xmm(rng);
            } else {
                *other = reg(rng);
            }
        }
        Inst::StoreControl { mem } => {
            if rng.below(2) == 0 {
                mem.base = reg(rng);
            } else {
                mem.displacement = mem.displacement.wrapping_add(number);
            }
        }
        Inst::MoveImmediate { dst, value } => match rng.below(2) {
            0 => *dst = reg(rng),
            _ => *value = number as u64,
        },
        _ => {}
    }
}

fn translated(insns: &[Insn], metered: bool) -> Translation {
    let mut translation = translate(PC, insns, metered);
    number_links(&mut translation);
    translation
}

/// 変換器の作った物は、番地を漏らさず、固定したレジスタを状態と揃えて出る。
#[test]
fn translated_blocks_run_safely() {
    let mut rng = Rng(0x53_0001);
    for _ in 0..rounds(300) {
        let mut insns = Vec::new();
        let limit = 1 + rng.below(rng.clone().pick(&[4, 12, MAX_INSNS]));
        while insns.len() < limit && !insns.last().is_some_and(Insn::ends_block) {
            insns.push(random_insn(&mut |limit| rng.below(limit)));
        }
        for metered in [false, true] {
            let translation = translated(&insns, metered);
            assert_eq!(check(&translation), Ok(()), "{insns:?}");
            for _ in 0..4 {
                let input = Input::random(&mut rng);
                if let Err(reason) = try_input(&translation, &input, &mut rng) {
                    panic!("{insns:?}: {reason}");
                }
            }
        }
    }
}

/// 変換できる命令の全てで、機械語を 1 か所ずつ壊す。検証器が拒否するか、通しても隔離は保たれる。
///
/// 通るのは、ゲストの値だけの計算が変わる物。それは差分テストが見つける。
#[test]
fn each_broken_place_of_a_translation_is_refused_or_safe() {
    let mut rng = Rng(0x53_0002);
    let mut seen = Seen::default();
    for insn in one_of_each() {
        // 後ろの命令は、飛び越す分岐と、残したフラグを読む所を作る
        let mut insns = vec![insn];
        if !insn.ends_block() {
            insns.push(Insn::Nop);
            insns.push(Insn::ReadSystem {
                rt: crate::insn::Reg::X(9),
                value: crate::insn::SystemValue::Register(crate::insn::SystemRegister::Flags),
            });
        }
        // 要素ごとに同じ並びを繰り返す長い物は、CI では片方だけにする
        let repeats = matches!(insn, Insn::FloatVector(_)) && rounds(1) == 1;
        for metered in [false, true] {
            if repeats && !metered {
                continue;
            }
            let translation = translated(&insns, metered);
            let program = Program::from_translation(&translation);
            assert_eq!(program.translation(), translation, "{insn:?}");
            let name = format!("{insn:?} (metered: {metered})");
            let before = seen.accepted;
            let tried = seen.tried;
            for at in 0..program.items.len() {
                let mut changed = program.clone();
                changed.items.remove(at);
                judge(&name, &changed.translation(), 2, &mut rng, &mut seen);
                let mut changed = program.clone();
                changed.items.swap(at, (at + 1) % program.items.len());
                judge(&name, &changed.translation(), 2, &mut rng, &mut seen);
                for _ in 0..rounds(2) {
                    let mut changed = program.clone();
                    alter(&mut changed.items[at], &mut rng);
                    judge(&name, &changed.translation(), 2, &mut rng, &mut seen);
                }
            }
            let accepted = seen.accepted - before;
            assert!(accepted < seen.tried - tried, "{name}: 1 つも拒否しない");
        }
    }
    seen.report("変換した物を 1 か所ずつ壊した変種");
}

/// 固定したレジスタか状態の欄の、片方にしか書かない物は、どの命令でも拒否する。
#[test]
fn results_kept_in_one_place_are_refused() {
    use crate::x86::registers::PINS;
    let mut broken = 0;
    for insn in one_of_each() {
        let translation = translated(&[insn], false);
        let program = Program::from_translation(&translation);
        for (number, item) in program.items.iter().enumerate() {
            let Item::Inst(Inst::Store { mem, src, .. }) = item else {
                continue;
            };
            let pinned = PINS.iter().any(|(reg, _)| {
                crate::state::register(*reg) == Some(mem.displacement) && mem.index.is_none()
            });
            if !pinned {
                continue;
            }
            let mut changed = program.clone();
            changed.items.remove(number);
            let refusal = changed.verify().expect_err("状態に書かない物を通した");
            assert_eq!(refusal.reason, super::Reason::PinnedRegister, "{insn:?}");
            // 別の値を書く
            let mut changed = program.clone();
            changed.items.insert(
                number,
                Item::Inst(Inst::Unary {
                    width: Width::W64,
                    op: UnaryOp::Not,
                    reg: *src,
                }),
            );
            let in_pin = PINS.iter().any(|(_, host)| host == src);
            assert_eq!(changed.verify().is_err(), !in_pin, "{insn:?}");
            broken += 1;
        }
    }
    assert!(broken > 30, "{broken}");
}

/// 1〜3 か所を変えた変種。
#[test]
fn changed_programs_that_pass_are_safe() {
    let mut rng = Rng(0x51_0004);
    let mut seen = Seen::default();
    for (name, program) in good() {
        for _ in 0..rounds(200) {
            let mut changed = program.clone();
            for _ in 0..1 + rng.below(3) {
                change(&mut changed, &mut rng);
            }
            judge(name, &changed.translation(), 6, &mut rng, &mut seen);
        }
    }
    seen.report("項目を変えた変種");
}

/// 機械語の 1 バイトを変えた変種。軽い版では間引く。
#[test]
fn changed_bytes_that_pass_are_safe() {
    let mut rng = Rng(0x51_0005);
    let mut seen = Seen::default();
    let share = 160usize.div_ceil(rounds(1)).max(1);
    for (name, program) in good() {
        let mut translation = program.translation();
        for at in 0..translation.code.len() {
            let good = translation.code[at];
            for bad in 0..=u8::MAX {
                if bad == good || rng.below(share) != 0 {
                    continue;
                }
                translation.code[at] = bad;
                judge(name, &translation, 6, &mut rng, &mut seen);
            }
            translation.code[at] = good;
        }
    }
    seen.report("1 バイトを変えた変種");
}

/// 付随情報だけを変えた変種。機械語はそのまま。
#[test]
fn changed_metadata_that_passes_is_safe() {
    let mut rng = Rng(0x51_0006);
    let mut seen = Seen::default();
    for (name, program) in good() {
        let good = program.translation();
        for _ in 0..rounds(100) {
            let mut changed = good.clone();
            let near = |at: usize, rng: &mut Rng| match rng.below(3) {
                0 => at.wrapping_add(rng.below(9)).wrapping_sub(4),
                1 => rng.below(good.code.len() + 1),
                _ => at,
            };
            match rng.below(4) {
                0 if !changed.sites.is_empty() => {
                    let number = rng.below(changed.sites.len());
                    let site = &mut changed.sites[number];
                    site.at = near(site.at, &mut rng);
                    site.insn = rng.below(good.insns + 1);
                }
                1 => {
                    let number = rng.below(changed.stubs.len());
                    let to = changed.stubs[rng.below(good.stubs.len())];
                    let stub = &mut changed.stubs[number];
                    stub.at = near(stub.at, &mut rng);
                    stub.stub = to.stub;
                }
                2 if !changed.links.is_empty() => {
                    let number = rng.below(changed.links.len());
                    let link = &mut changed.links[number];
                    link.at = near(link.at, &mut rng);
                    link.pc = rng.pick(&[super::PC, super::PC + 8, super::PC - 8, u64::MAX]);
                }
                _ => changed.insns = rng.below(66),
            }
            judge(name, &changed, 6, &mut rng, &mut seen);
        }
    }
    seen.report("付随情報を変えた変種");
}

/// 命令を順に足し、検証器が途中まで通した物だけを伸ばす。手書きのブロックから離れた形を作る。
#[test]
fn random_programs_that_pass_are_safe() {
    let mut rng = Rng(0x51_0007);
    let mut seen = Seen::default();
    let pool: Vec<Item> = good()
        .into_iter()
        .flat_map(|(_, program)| program.items)
        .filter(|item| matches!(item, Item::Inst(_)))
        .collect();
    for _ in 0..rounds(40) {
        let mut program = super::block(4, |_| {});
        // 課金と JS の後
        let mut at = 3;
        for _ in 0..40 {
            let mut item = pool[rng.below(pool.len())].clone();
            if rng.below(2) == 0 {
                alter(&mut item, &mut rng);
            }
            program.items.insert(at, item);
            seen.tried += 1;
            if program.verify().is_err() {
                program.items.remove(at);
            } else {
                at += 1;
            }
        }
        judge("random", &program.translation(), 10, &mut rng, &mut seen);
    }
    seen.report("足していった変種");
}

/// どの入力でも panic せずに終わる。
#[test]
fn any_input_is_refused_or_accepted() {
    let mut rng = Rng(0x51_0008);
    for (_, program) in good() {
        let good = program.translation();
        for _ in 0..rounds(200) {
            let mut changed = good.clone();
            for _ in 0..1 + rng.below(8) {
                let at = rng.below(changed.code.len());
                changed.code[at] = rng.next() as u8;
            }
            changed.code.truncate(rng.below(good.code.len()) + 1);
            changed.insns = rng.pick(&[0, 1, good.insns, 64, 65, usize::MAX]);
            for stub in &mut changed.stubs {
                if rng.below(8) == 0 {
                    stub.at =
                        rng.pick(&[0, 1, 1 << 63, usize::MAX, usize::MAX - 3, good.code.len()]);
                }
            }
            for site in &mut changed.sites {
                if rng.below(8) == 0 {
                    site.at = rng.pick(&[0, 1, 1 << 63, usize::MAX, good.code.len()]);
                }
            }
            for link in &mut changed.links {
                if rng.below(8) == 0 {
                    link.at = rng.pick(&[0, 1, 3, 1 << 63, usize::MAX, usize::MAX - 3]);
                }
            }
            let pc = rng.pick(&[0, super::PC, u64::MAX - 3, u64::MAX]);
            let slots = rng.pick(&[0, 7, u32::MAX])..rng.pick(&[0, 9, u32::MAX]);
            for metered in [false, true] {
                let _ = super::verify(pc, &changed, metered, slots.clone());
            }
        }
    }
}
