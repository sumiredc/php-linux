//! 解釈器 ([`super::machine`]) の命令の意味を、実際の CPU と比べる。

use std::arch::asm;
use std::ffi::{c_int, c_void};

use super::machine::{Cpu, Flags, Rng};
use super::program::*;
use crate::x86::asm::Assembler;
use crate::x86::*;

unsafe extern "C" {
    fn mmap(
        at: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        off: i64,
    ) -> *mut c_void;
    fn munmap(at: *mut c_void, len: usize) -> c_int;
}

const LEN: usize = 4096;

/// RSP と RBP の他のレジスタとフラグを置いてから 1 命令を動かし、結果を同じ場所に書く
struct Native(*mut u8);

impl Native {
    fn new() -> Self {
        // SAFETY: 新しい領域を作るだけ。テストだけなので、書き込みと実行を同時に許す
        let at = unsafe { mmap(std::ptr::null_mut(), LEN, 7, 0x22, -1, 0) };
        assert_ne!(at as isize, -1);
        Self(at.cast())
    }

    fn run(&self, inst: Inst, registers: &mut [u64; 16], flags: u64) -> u64 {
        let others = || {
            REGISTERS
                .into_iter()
                .filter(|reg| ![Rsp, Rbp].contains(reg))
        };
        let field = |reg: Gpr| at(Rbp, 8 * reg as i32);
        let mut code = Assembler::default();
        for reg in others() {
            code.emit(Inst::Load {
                size: Size::B8,
                extend: Extend::Zero,
                dst: reg,
                mem: field(reg),
            });
        }
        code.emit(inst);
        for reg in others() {
            code.emit(Inst::Store {
                size: Size::B8,
                mem: field(reg),
                src: reg,
            });
        }
        code.emit(Inst::Return);
        let code = code.finish();
        assert!(code.len() <= LEN);
        let result: u64;
        // SAFETY: コードは領域に収まり、RBP の指す配列だけを読み書きする。壊すレジスタは全て戻すか、宣言する
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), self.0, code.len());
            asm!(
                "push rbx",
                "push rbp",
                "mov rbp, rax",
                "push rdx",
                "popfq",
                "call rcx",
                "pushfq",
                "pop rax",
                "pop rbp",
                "pop rbx",
                inout("rax") registers.as_mut_ptr() => result,
                inout("rcx") self.0 => _,
                inout("rdx") flags => _,
                out("rsi") _, out("rdi") _, out("r8") _, out("r9") _, out("r10") _,
                out("r11") _, out("r12") _, out("r13") _, out("r14") _, out("r15") _,
            );
        }
        result
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        // SAFETY: new で作った領域
        unsafe { munmap(self.0.cast(), LEN) };
    }
}

const REGISTERS: [Gpr; 16] = [
    Rax, Rcx, Rdx, Rbx, Rsp, Rbp, Rsi, Rdi, R8, R9, R10, R11, R12, R13, R14, R15,
];

fn word(flags: &Flags) -> u64 {
    let bits = [
        (0, flags.cf),
        (2, flags.pf),
        (4, flags.af),
        (6, flags.zf),
        (7, flags.sf),
        (11, flags.of),
    ];
    bits.iter()
        .fold(2, |word, (at, flag)| word | u64::from(*flag) << at)
}

fn random_inst(rng: &mut Rng) -> Inst {
    let registers: Vec<Gpr> = REGISTERS
        .into_iter()
        .filter(|reg| ![Rsp, Rbp].contains(reg))
        .collect();
    let width = rng.pick(&[Width::W32, Width::W64]);
    let bits = if width == Width::W32 { 32 } else { 64 };
    let (dst, src) = (rng.pick(&registers), rng.pick(&registers));
    let ops = [
        AluOp::Add,
        AluOp::Or,
        AluOp::Adc,
        AluOp::Sbb,
        AluOp::And,
        AluOp::Sub,
        AluOp::Xor,
        AluOp::Cmp,
    ];
    let shifts = [
        ShiftOp::RotateLeft,
        ShiftOp::RotateRight,
        ShiftOp::Left,
        ShiftOp::LogicalRight,
        ShiftOp::ArithmeticRight,
    ];
    let conds = [
        Cond::Overflow,
        Cond::NotOverflow,
        Cond::Below,
        Cond::AboveOrEqual,
        Cond::Equal,
        Cond::NotEqual,
        Cond::BelowOrEqual,
        Cond::Above,
        Cond::Sign,
        Cond::NotSign,
        Cond::Less,
        Cond::GreaterOrEqual,
        Cond::LessOrEqual,
        Cond::Greater,
    ];
    let imm = rng.pick(&[0, 1, -1, 127, -128, 0xfff, i32::MAX, i32::MIN]);
    let few = rng.below(2) == 0; // OF は 1 のときだけ決まる
    let count = 1 + rng.below(if few { 2 } else { bits - 1 }) as u8;
    match rng.below(24) {
        0 => Inst::Move { width, dst, src },
        1 => Inst::MoveImmediate {
            dst,
            value: rng.next() >> rng.below(64),
        },
        2 => {
            let (size, extend) = rng.pick(&[
                (Size::B1, Extend::Zero),
                (Size::B2, Extend::Zero),
                (Size::B1, Extend::Sign32),
                (Size::B2, Extend::Sign32),
                (Size::B1, Extend::Sign64),
                (Size::B2, Extend::Sign64),
                (Size::B4, Extend::Sign64),
            ]);
            Inst::ExtendRegister {
                size,
                extend,
                dst,
                src,
            }
        }
        3 => Inst::Address {
            dst,
            mem: Mem {
                base: src,
                index: Some((rng.pick(&registers), rng.pick(&[Scale::One, Scale::Eight]))),
                displacement: imm,
            },
        },
        4..7 => Inst::Alu {
            width,
            op: rng.pick(&ops),
            dst,
            src,
        },
        7 => Inst::AluImmediate {
            width,
            op: rng.pick(&ops),
            dst,
            imm,
        },
        8 => Inst::Test {
            width,
            a: dst,
            b: src,
        },
        9 => Inst::TestImmediate {
            width,
            reg: dst,
            imm,
        },
        10 => Inst::Shift {
            width,
            op: rng.pick(&shifts),
            dst,
            count,
        },
        11 => Inst::ShiftByCl {
            width,
            op: rng.pick(&shifts),
            dst,
        },
        12 => Inst::ShiftRightDouble {
            width,
            dst,
            high: src,
            count,
        },
        13 => Inst::Unary {
            width,
            op: rng.pick(&[UnaryOp::Not, UnaryOp::Neg]),
            reg: dst,
        },
        14..16 => Inst::Wide {
            width,
            op: rng.pick(&[WideOp::Mul, WideOp::Imul, WideOp::Div, WideOp::Idiv]),
            operand: src,
        },
        16 => Inst::Multiply { width, dst, src },
        17 => Inst::SignOfRax { width },
        18 => Inst::ReverseBytes { width, reg: dst },
        19 => Inst::HighestBit { width, dst, src },
        20 => Inst::MoveIf {
            width,
            cond: rng.pick(&conds),
            dst,
            src,
        },
        21 => Inst::SetIf {
            cond: rng.pick(&conds),
            dst,
        },
        22 => Inst::BitTest {
            reg: dst,
            bit: rng.below(64) as u8,
        },
        _ => rng.pick(&[
            Inst::ComplementCarry,
            Inst::FlagsToAh,
            Inst::AhToFlags,
            Inst::AddAl { imm: 0x7f },
            Inst::AddAl { imm: -3 },
        ]),
    }
}

#[test]
fn the_machine_matches_the_processor() {
    let native = Native::new();
    let mut rng = Rng(0x51_0001);
    let mut ran = 0;
    for _ in 0..super::rounds(20_000) {
        let inst = random_inst(&mut rng);
        let mut registers = [0; 16];
        registers.fill_with(|| match rng.below(4) {
            0 => rng.pick(&[0, 1, u64::MAX, 1 << 63, 1 << 31, 0xffff_ffff]),
            1 => rng.next() % 70,
            _ => rng.next(),
        });
        // 割られる数の上位を小さくし、例外にならない除算を増やす
        if inst.can_raise_divide_error() && rng.below(2) == 0 {
            registers[Rdx as usize] = 0;
        }
        let bits = rng.next();
        let flag = |at: u32| bits >> at & 1 != 0;
        let mut cpu = Cpu {
            registers,
            flags: Flags {
                cf: flag(0),
                pf: flag(1),
                af: flag(2),
                zf: flag(3),
                sf: flag(4),
                of: flag(5),
            },
            noise: Rng(rng.next() | 1),
        };
        let before = word(&cpu.flags);
        if cpu.compute(inst).is_none() {
            continue;
        }
        let after = native.run(inst, &mut registers, before | 0x200);
        for reg in REGISTERS {
            if ![Rsp, Rbp].contains(&reg) {
                let (got, want) = (cpu.registers[reg as usize], registers[reg as usize]);
                assert_eq!(got, want, "{inst:?} の {reg:?}");
            }
        }
        // 不定の物は比べない。AF だけは、論理演算で 0 になることを確かめる
        let effect = inst.flags();
        let mut compared = 0;
        for (flag, bit) in [
            (crate::x86::Flags::CF, 0),
            (crate::x86::Flags::PF, 2),
            (crate::x86::Flags::AF, 4),
            (crate::x86::Flags::ZF, 6),
            (crate::x86::Flags::SF, 7),
            (crate::x86::Flags::OF, 11),
        ] {
            let af_of_logic = flag == crate::x86::Flags::AF && super::super::clears_adjust(inst);
            if !effect.unknown.contains(flag) || af_of_logic {
                compared |= 1 << bit;
            }
        }
        assert_eq!(word(&cpu.flags) & compared, after & compared, "{inst:?}");
        ran += 1;
    }
    assert!(ran > super::rounds(20_000) * 9 / 10);
}
