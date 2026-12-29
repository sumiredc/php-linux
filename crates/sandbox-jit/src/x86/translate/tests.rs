use super::super::registers::PINS;
use super::super::verify::verify;
use super::*;

const PC: u64 = 0x40_1000;
const LAST_PAGE: u64 = (1 << 48) - 4096;

const fn branch(offset: i64) -> Insn {
    Insn::Branch {
        link: false,
        offset,
    }
}

fn check(pc: u64, translation: &Translation) {
    // 番号は、作ったときの仮の物 (0 から) のまま確かめる
    let links = 0..translation.links.len() as u32;
    let result = verify(pc, translation, translation.metered, links);
    assert_eq!(result, Ok(()), "{pc:#x} {translation:?}");
}

/// 作った物は、必ず検証器を通る。
#[test]
fn every_block_passes_the_verifier() {
    let offsets = [0, 4, -4, 8, -4092, 4096, -4096, (1 << 27) - 4, -(1 << 27)];
    let endings = offsets
        .map(branch)
        .into_iter()
        .chain([Insn::Syscall, Insn::Nop]);
    for ending in endings {
        for nops in [0, 1, 2, 30, MAX_INSNS - 1] {
            let mut insns = vec![Insn::Nop; nops];
            insns.push(ending);
            let end_of_page = 4096 - 4 * insns.len() as u64;
            for pc in [0, PC, PC + end_of_page, LAST_PAGE, LAST_PAGE + end_of_page] {
                for metered in [false, true] {
                    let translation = translate(pc, &insns, metered);
                    assert_eq!(translation.insns, insns.len());
                    check(pc, &translation);
                }
            }
        }
    }
}

/// 側出口は、同じブロックの後ろ、自分の先頭、外のどこへでも出られる。
#[test]
fn side_exits_pass_the_verifier() {
    const INSNS: usize = 6;
    let targets = (0..INSNS as u64 + 2).map(|index| PC + 4 * index);
    for target in targets.chain([PC - 4, PC + 2, PC + 4096, 0, u64::MAX - 3]) {
        for from in 0..INSNS {
            for metered in [false, true] {
                check(PC, &with_side_exit(PC, INSNS, from, target, metered));
            }
        }
    }
}

/// NOP の列の `from` 番目を、「X0 が 0 でなければ `target` へ」に変えたブロック
pub fn with_side_exit(
    pc: u64,
    insns: usize,
    from: usize,
    target: u64,
    metered: bool,
) -> Translation {
    let x0 = PINS[0].1;
    let mut builder = Builder::new(pc, insns, metered);
    for index in 0..insns {
        builder.begin(index);
        if index == from {
            builder.asm.emit(Inst::Test {
                width: Width::W64,
                a: x0,
                b: x0,
            });
            builder.side_exit(Cond::NotEqual, target);
        }
    }
    builder.jump_to(pc.wrapping_add(4 * insns as u64));
    builder.finish()
}

#[test]
fn flags_survive_the_conversion() {
    for bits in 0..16 {
        let nzcv = bits << 28;
        assert_eq!(unpack_flags(pack_flags(nzcv)), nzcv);
        assert_eq!(pack_flags(nzcv | 0x0fff_ffff), pack_flags(nzcv));
    }
    // LAHF の SF、ZF、CF (C の逆) と、SETO AL
    assert_eq!(pack_flags(0b1111 << 28), 0x80_00 | 0x40_00 | 1);
    assert_eq!(pack_flags(0), 0x01_00);
}
