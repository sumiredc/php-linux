use super::Extend;
use super::asm::Assembler;
use super::decode::{Decoded, Flow, decode};
use super::processor::Processor;
use super::*;

use AluOp::{Adc, Add, And, Cmp, Or, Sbb, Sub, Xor};
use Extend::{Sign32, Sign64, Zero};
use Gpr::*;
use Inst::*;
use Precision::{Double, Single};
use Scale::{Eight, One};
use Size::{B1, B2, B4, B8};
use Width::{W32, W64};
use Xmm::{Xmm0, Xmm1, Xmm2};

const REGISTERS: [Gpr; 16] = [
    Rax, Rcx, Rdx, Rbx, Rsp, Rbp, Rsi, Rdi, R8, R9, R10, R11, R12, R13, R14, R15,
];
const WIDTHS: [Width; 2] = [W32, W64];
const XMMS: [Xmm; 3] = [Xmm0, Xmm1, Xmm2];
const PRECISIONS: [Precision; 2] = [Single, Double];
const SHUFFLES: [ShuffleOp; 6] = [
    ShuffleOp::InterleaveBytes,
    ShuffleOp::InterleaveWords,
    ShuffleOp::InterleaveDoublewords,
    ShuffleOp::JoinLow,
    ShuffleOp::JoinHigh,
    ShuffleOp::Bytes,
];
/// [`PackedOp`] と [`Lane`] の、命令がある組の全て
pub const PACKED: [(PackedOp, Lane); 26] = {
    use Lane::{Byte, Doubleword, Word};
    [
        (PackedOp::Add, Byte),
        (PackedOp::Add, Word),
        (PackedOp::Add, Doubleword),
        (PackedOp::Subtract, Byte),
        (PackedOp::Subtract, Word),
        (PackedOp::Subtract, Doubleword),
        (PackedOp::Equal, Byte),
        (PackedOp::Equal, Word),
        (PackedOp::Equal, Doubleword),
        (PackedOp::Greater, Byte),
        (PackedOp::Greater, Word),
        (PackedOp::Greater, Doubleword),
        (PackedOp::MaximumSigned, Byte),
        (PackedOp::MaximumSigned, Word),
        (PackedOp::MaximumSigned, Doubleword),
        (PackedOp::MinimumSigned, Byte),
        (PackedOp::MinimumSigned, Word),
        (PackedOp::MinimumSigned, Doubleword),
        (PackedOp::MaximumUnsigned, Byte),
        (PackedOp::MaximumUnsigned, Word),
        (PackedOp::MaximumUnsigned, Doubleword),
        (PackedOp::MinimumUnsigned, Byte),
        (PackedOp::MinimumUnsigned, Word),
        (PackedOp::MinimumUnsigned, Doubleword),
        (PackedOp::Multiply, Word),
        (PackedOp::Multiply, Doubleword),
    ]
};
const AES: [AesOp; 4] = [
    AesOp::Encrypt,
    AesOp::EncryptLast,
    AesOp::DecryptLast,
    AesOp::InverseMix,
];
const SHA256: [Sha256Op; 3] = [Sha256Op::Rounds, Sha256Op::Start, Sha256Op::Finish];
const ALU: [AluOp; 8] = [Add, Or, Adc, Sbb, And, Sub, Xor, Cmp];
const SHIFTS: [ShiftOp; 5] = [
    ShiftOp::RotateLeft,
    ShiftOp::RotateRight,
    ShiftOp::Left,
    ShiftOp::LogicalRight,
    ShiftOp::ArithmeticRight,
];
const WIDE: [WideOp; 4] = [WideOp::Mul, WideOp::Imul, WideOp::Div, WideOp::Idiv];
const CONDITIONS: [Cond; 16] = [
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
    Cond::Parity,
    Cond::NotParity,
    Cond::Less,
    Cond::GreaterOrEqual,
    Cond::LessOrEqual,
    Cond::Greater,
];
/// 8 ビットに収まる値と、収まらない値の境界
const IMMEDIATES: [i32; 9] = [0, 1, -1, 127, 128, -128, -129, i32::MAX, i32::MIN];
const EXTENSIONS: [(Size, Extend); 7] = [
    (B1, Zero),
    (B2, Zero),
    (B1, Sign32),
    (B2, Sign32),
    (B1, Sign64),
    (B2, Sign64),
    (B4, Sign64),
];

fn mem(base: Gpr, index: Option<(Gpr, Scale)>, displacement: i32) -> Mem {
    Mem {
        base,
        index,
        displacement,
    }
}

fn bytes(inst: Inst) -> Vec<u8> {
    let mut asm = Assembler::default();
    asm.emit(inst);
    asm.finish()
}

fn from_hex(hex: &str) -> Vec<u8> {
    let hex = hex.replace(' ', "");
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect()
}

/// 作れる命令を全て `visit` に渡す。即値と変位は境界の値だけ
fn all_forms(mut visit: impl FnMut(Inst)) {
    for reg in REGISTERS {
        for value in [
            0,
            0x7fff_ffff,
            0x8000_0000,
            0xffff_ffff,
            0x1_0000_0000,
            0x1234_5678_9abc_def0,
            0xffff_ffff_7fff_ffff,
            0xffff_ffff_8000_0000,
            u64::MAX,
        ] {
            visit(MoveImmediate { dst: reg, value });
        }
        for relative in IMMEDIATES {
            visit(CodeAddress { dst: reg, relative });
        }
        for bit in 0..64 {
            visit(BitTest { reg, bit });
        }
        for cond in CONDITIONS {
            visit(SetIf { cond, dst: reg });
        }
        visit(JumpRegister { reg });
        for width in WIDTHS {
            for op in SHIFTS {
                for count in 1..bits(width) {
                    visit(Shift {
                        width,
                        op,
                        dst: reg,
                        count,
                    });
                }
                visit(ShiftByCl {
                    width,
                    op,
                    dst: reg,
                });
            }
            for imm in IMMEDIATES {
                for op in ALU {
                    visit(AluImmediate {
                        width,
                        op,
                        dst: reg,
                        imm,
                    });
                }
                visit(TestImmediate { width, reg, imm });
            }
            for op in [UnaryOp::Not, UnaryOp::Neg] {
                visit(Unary { width, op, reg });
            }
            for op in WIDE {
                visit(Wide {
                    width,
                    op,
                    operand: reg,
                });
            }
            visit(ReverseBytes { width, reg });
            for other in REGISTERS {
                register_pairs(width, reg, other, &mut visit);
            }
        }
        for src in REGISTERS {
            for (size, extend) in EXTENSIONS {
                visit(ExtendRegister {
                    size,
                    extend,
                    dst: reg,
                    src,
                });
            }
        }
    }
    for width in WIDTHS {
        visit(SignOfRax { width });
    }
    for inst in [ComplementCarry, FlagsToAh, AhToFlags, Return, Breakpoint] {
        visit(inst);
    }
    for imm in [0, 1, 127, -128] {
        visit(AddAl { imm });
    }
    for relative in IMMEDIATES {
        visit(Jump { relative });
        for cond in CONDITIONS {
            visit(JumpIf { cond, relative });
        }
    }
    float_forms(&mut visit);
    let indexes = REGISTERS
        .into_iter()
        .filter(|index| *index != Rsp)
        .flat_map(|index| [Some((index, One)), Some((index, Eight))])
        .chain([None]);
    for index in indexes {
        for base in REGISTERS {
            for displacement in IMMEDIATES {
                memory_forms(mem(base, index, displacement), &mut visit);
            }
        }
    }
}

fn float_forms(visit: &mut impl FnMut(Inst)) {
    for xmm in XMMS {
        visit(ClearXmm { reg: xmm });
        for reg in REGISTERS {
            for width in WIDTHS {
                visit(GprToXmm {
                    width,
                    dst: xmm,
                    src: reg,
                });
                visit(XmmToGpr {
                    width,
                    dst: reg,
                    src: xmm,
                });
                visit(DoubleToInteger {
                    width,
                    dst: reg,
                    src: xmm,
                });
            }
            for precision in PRECISIONS {
                visit(IntegerToFloat {
                    precision,
                    dst: xmm,
                    src: reg,
                });
            }
        }
    }
    for (dst, src) in XMMS.into_iter().flat_map(|dst| XMMS.map(|src| (dst, src))) {
        visit(HalfToSingle { dst, src });
        visit(SingleToHalf { dst, src });
        for op in SHUFFLES {
            visit(Shuffle { op, dst, src });
        }
        for (op, lane) in PACKED {
            visit(Packed { op, lane, dst, src });
        }
        for op in AES {
            visit(Aes { op, dst, src });
        }
        visit(CarrylessMultiply { dst, src });
        for op in SHA256 {
            visit(Sha256 { op, dst, src });
        }
        for (signed, from) in [true, false]
            .into_iter()
            .flat_map(|signed| [Lane::Byte, Lane::Word].map(|from| (signed, from)))
        {
            visit(WidenPacked {
                signed,
                from,
                dst,
                src,
            });
        }
        for precision in PRECISIONS {
            for op in [
                FloatOp::Add,
                FloatOp::Mul,
                FloatOp::Sub,
                FloatOp::Div,
                FloatOp::Sqrt,
            ] {
                visit(Float {
                    precision,
                    op,
                    dst,
                    src,
                });
            }
            visit(ConvertFloat {
                from: precision,
                dst,
                src,
            });
            for (first, second) in [(false, false), (false, true), (true, false), (true, true)] {
                visit(CompareFloat {
                    precision,
                    signal: first,
                    a: dst,
                    b: src,
                });
                for a in XMMS {
                    visit(MultiplyAdd {
                        precision,
                        negate_product: first,
                        negate_addend: second,
                        dst,
                        a,
                        b: src,
                    });
                }
                for to in [
                    RoundTo::Nearest,
                    RoundTo::Down,
                    RoundTo::Up,
                    RoundTo::Zero,
                    RoundTo::Current,
                ] {
                    visit(RoundFloat {
                        precision,
                        to,
                        inexact: first,
                        dst,
                        src,
                    });
                }
            }
        }
    }
}

fn bits(width: Width) -> u8 {
    match width {
        W32 => 32,
        W64 => 64,
    }
}

fn register_pairs(width: Width, dst: Gpr, src: Gpr, visit: &mut impl FnMut(Inst)) {
    visit(Move { width, dst, src });
    for op in ALU {
        visit(Alu {
            width,
            op,
            dst,
            src,
        });
    }
    visit(Test {
        width,
        a: dst,
        b: src,
    });
    for count in [1, 2, bits(width) - 1] {
        visit(ShiftRightDouble {
            width,
            dst,
            high: src,
            count,
        });
    }
    visit(Multiply { width, dst, src });
    visit(HighestBit { width, dst, src });
    for cond in CONDITIONS {
        visit(MoveIf {
            width,
            cond,
            dst,
            src,
        });
    }
}

fn memory_forms(mem: Mem, visit: &mut impl FnMut(Inst)) {
    visit(JumpMemory { mem });
    visit(StoreControl { mem });
    for reg in REGISTERS {
        for (size, extend) in EXTENSIONS.into_iter().chain([(B4, Zero), (B8, Zero)]) {
            visit(Load {
                size,
                extend,
                dst: reg,
                mem,
            });
        }
        for size in [B1, B2, B4, B8] {
            visit(Store {
                size,
                mem,
                src: reg,
            });
        }
        visit(Address { dst: reg, mem });
        visit(CompareMemory { reg, mem });
    }
}

/// 期待する値は、手本のテストの物 (別のアセンブラの出力)
#[test]
fn encodings_match_another_assembler() {
    let expected = [
        // mov rax, rbx
        (
            Move {
                width: W64,
                dst: Rax,
                src: Rbx,
            },
            "4889d8",
        ),
        // mov r9d, r12d
        (
            Move {
                width: W32,
                dst: R9,
                src: R12,
            },
            "4589e1",
        ),
        // mov rcx, [r15 - 128]
        (
            Load {
                size: B8,
                extend: Zero,
                dst: Rcx,
                mem: mem(R15, None, -128),
            },
            "498b4f80",
        ),
        // mov r11, [r15 + 4096]
        (
            Load {
                size: B8,
                extend: Zero,
                dst: R11,
                mem: mem(R15, None, 4096),
            },
            "4d8b9f00100000",
        ),
        // mov [r15 + 8], rax
        (
            Store {
                size: B8,
                mem: mem(R15, None, 8),
                src: Rax,
            },
            "49894708",
        ),
        // mov eax, [rcx + rdx]
        (
            Load {
                size: B4,
                extend: Zero,
                dst: Rax,
                mem: mem(Rcx, Some((Rdx, One)), 0),
            },
            "8b0411",
        ),
        // mov rax, [r13 + r12]
        (
            Load {
                size: B8,
                extend: Zero,
                dst: Rax,
                mem: mem(R13, Some((R12, One)), 0),
            },
            "4b8b442500",
        ),
        // mov rax, [rsp + 8]
        (
            Load {
                size: B8,
                extend: Zero,
                dst: Rax,
                mem: mem(Rsp, None, 8),
            },
            "488b442408",
        ),
        // mov rax, [r12]
        (
            Load {
                size: B8,
                extend: Zero,
                dst: Rax,
                mem: mem(R12, None, 0),
            },
            "498b0424",
        ),
        // mov rax, [rbp]
        (
            Load {
                size: B8,
                extend: Zero,
                dst: Rax,
                mem: mem(Rbp, None, 0),
            },
            "488b4500",
        ),
        // movzx eax, byte ptr [rcx + rdx]
        (
            Load {
                size: B1,
                extend: Zero,
                dst: Rax,
                mem: mem(Rcx, Some((Rdx, One)), 0),
            },
            "0fb60411",
        ),
        // movzx r10d, word ptr [rcx + rdx]
        (
            Load {
                size: B2,
                extend: Zero,
                dst: R10,
                mem: mem(Rcx, Some((Rdx, One)), 0),
            },
            "440fb71411",
        ),
        // movsx rax, byte ptr [rcx + rdx]
        (
            Load {
                size: B1,
                extend: Sign64,
                dst: Rax,
                mem: mem(Rcx, Some((Rdx, One)), 0),
            },
            "480fbe0411",
        ),
        // movsx eax, word ptr [rcx + rdx]
        (
            Load {
                size: B2,
                extend: Sign32,
                dst: Rax,
                mem: mem(Rcx, Some((Rdx, One)), 0),
            },
            "0fbf0411",
        ),
        // movsxd rax, dword ptr [rcx + rdx]
        (
            Load {
                size: B4,
                extend: Sign64,
                dst: Rax,
                mem: mem(Rcx, Some((Rdx, One)), 0),
            },
            "48630411",
        ),
        // mov [rcx + rdx], sil
        (
            Store {
                size: B1,
                mem: mem(Rcx, Some((Rdx, One)), 0),
                src: Rsi,
            },
            "40883411",
        ),
        // mov [rcx + rdx], al
        (
            Store {
                size: B1,
                mem: mem(Rcx, Some((Rdx, One)), 0),
                src: Rax,
            },
            "880411",
        ),
        // mov [rcx + rdx], r9w
        (
            Store {
                size: B2,
                mem: mem(Rcx, Some((Rdx, One)), 0),
                src: R9,
            },
            "6644890c11",
        ),
        // xor eax, eax
        (
            Alu {
                width: W32,
                op: AluOp::Xor,
                dst: Rax,
                src: Rax,
            },
            "31c0",
        ),
        // mov r8d, 0x12345678
        (
            MoveImmediate {
                dst: R8,
                value: 0x1234_5678,
            },
            "41b878563412",
        ),
        // mov rax, -2
        (
            MoveImmediate {
                dst: Rax,
                value: -2_i64 as u64,
            },
            "48c7c0feffffff",
        ),
        // movabs r11, 0x123456789abcdef0
        (
            MoveImmediate {
                dst: R11,
                value: 0x1234_5678_9abc_def0,
            },
            "49bbf0debc9a78563412",
        ),
        // mov ecx, 0
        (MoveImmediate { dst: Rcx, value: 0 }, "b900000000"),
        // movzx eax, sil
        (
            ExtendRegister {
                size: B1,
                extend: Zero,
                dst: Rax,
                src: Rsi,
            },
            "400fb6c6",
        ),
        // movzx eax, r9w
        (
            ExtendRegister {
                size: B2,
                extend: Zero,
                dst: Rax,
                src: R9,
            },
            "410fb7c1",
        ),
        // movsx rax, dil
        (
            ExtendRegister {
                size: B1,
                extend: Sign64,
                dst: Rax,
                src: Rdi,
            },
            "480fbec7",
        ),
        // movsx rdx, cx
        (
            ExtendRegister {
                size: B2,
                extend: Sign64,
                dst: Rdx,
                src: Rcx,
            },
            "480fbfd1",
        ),
        // movsxd rax, r10d
        (
            ExtendRegister {
                size: B4,
                extend: Sign64,
                dst: Rax,
                src: R10,
            },
            "4963c2",
        ),
        // lea rax, [rcx + 16]
        (
            Address {
                dst: Rax,
                mem: mem(Rcx, None, 16),
            },
            "488d4110",
        ),
        // add rax, rcx
        (
            Alu {
                width: W64,
                op: AluOp::Add,
                dst: Rax,
                src: Rcx,
            },
            "4801c8",
        ),
        // sub r10d, r11d
        (
            Alu {
                width: W32,
                op: AluOp::Sub,
                dst: R10,
                src: R11,
            },
            "4529da",
        ),
        // cmp rax, 100
        (
            AluImmediate {
                width: W64,
                op: AluOp::Cmp,
                dst: Rax,
                imm: 100,
            },
            "4883f864",
        ),
        // and ecx, 4096
        (
            AluImmediate {
                width: W32,
                op: AluOp::And,
                dst: Rcx,
                imm: 4096,
            },
            "81e100100000",
        ),
        // cmp rdx, [r15 + rsi + 256]
        (
            CompareMemory {
                reg: Rdx,
                mem: mem(R15, Some((Rsi, One)), 256),
            },
            "493b943700010000",
        ),
        // test rax, rcx
        (
            Test {
                width: W64,
                a: Rax,
                b: Rcx,
            },
            "4885c8",
        ),
        // test ecx, 255
        (
            TestImmediate {
                width: W32,
                reg: Rcx,
                imm: 255,
            },
            "f7c1ff000000",
        ),
        // shl rax, 3
        (
            Shift {
                width: W64,
                op: ShiftOp::Left,
                dst: Rax,
                count: 3,
            },
            "48c1e003",
        ),
        // sar r9d, 7
        (
            Shift {
                width: W32,
                op: ShiftOp::ArithmeticRight,
                dst: R9,
                count: 7,
            },
            "41c1f907",
        ),
        // ror rdx, cl
        (
            ShiftByCl {
                width: W64,
                op: ShiftOp::RotateRight,
                dst: Rdx,
            },
            "48d3ca",
        ),
        // neg rax
        (
            Unary {
                width: W64,
                op: UnaryOp::Neg,
                reg: Rax,
            },
            "48f7d8",
        ),
        // mul rcx
        (
            Wide {
                width: W64,
                op: WideOp::Mul,
                operand: Rcx,
            },
            "48f7e1",
        ),
        // idiv r8d
        (
            Wide {
                width: W32,
                op: WideOp::Idiv,
                operand: R8,
            },
            "41f7f8",
        ),
        // imul rax, r11
        (
            Multiply {
                width: W64,
                dst: Rax,
                src: R11,
            },
            "490fafc3",
        ),
        // cqo
        (SignOfRax { width: W64 }, "4899"),
        // cdq
        (SignOfRax { width: W32 }, "99"),
        // bswap r12
        (
            ReverseBytes {
                width: W64,
                reg: R12,
            },
            "490fcc",
        ),
        // bswap eax
        (
            ReverseBytes {
                width: W32,
                reg: Rax,
            },
            "0fc8",
        ),
        // bsr rax, rcx
        (
            HighestBit {
                width: W64,
                dst: Rax,
                src: Rcx,
            },
            "480fbdc1",
        ),
        // shrd rax, rcx, 5
        (
            ShiftRightDouble {
                width: W64,
                dst: Rax,
                high: Rcx,
                count: 5,
            },
            "480facc805",
        ),
        // setb sil
        (
            SetIf {
                cond: Cond::Below,
                dst: Rsi,
            },
            "400f92c6",
        ),
        // sete r10b
        (
            SetIf {
                cond: Cond::Equal,
                dst: R10,
            },
            "410f94c2",
        ),
        // cmovl rax, rcx
        (
            MoveIf {
                width: W64,
                cond: Cond::Less,
                dst: Rax,
                src: Rcx,
            },
            "480f4cc1",
        ),
        // lahf
        (FlagsToAh, "9f"),
        // sahf
        (AhToFlags, "9e"),
        // cmc
        (ComplementCarry, "f5"),
        // add al, 127
        (AddAl { imm: 127 }, "047f"),
        // bt rax, 63
        (BitTest { reg: Rax, bit: 63 }, "480fbae03f"),
        // jmp rax
        (JumpRegister { reg: Rax }, "ffe0"),
        // jmp r11
        (JumpRegister { reg: R11 }, "41ffe3"),
        // jmp [r15 + rax + 8]
        (
            JumpMemory {
                mem: mem(R15, Some((Rax, One)), 8),
            },
            "41ff640708",
        ),
        // jmp [r15 + 8*rcx]
        (
            JumpMemory {
                mem: mem(R15, Some((Rcx, Eight)), 0),
            },
            "41ff24cf",
        ),
        // xorps xmm1, xmm1
        (ClearXmm { reg: Xmm1 }, "0f57c9"),
        // stmxcsr [r15 + 104]
        (
            StoreControl {
                mem: mem(R15, None, 104),
            },
            "410fae5f68",
        ),
        // stmxcsr [rcx + rdx]
        (
            StoreControl {
                mem: mem(Rcx, Some((Rdx, One)), 0),
            },
            "0fae1c11",
        ),
        // ret
        (Return, "c3"),
        // int3
        (Breakpoint, "cc"),
    ];
    for (inst, hex) in expected {
        assert_eq!(bytes(inst), from_hex(hex), "{inst:?}");
        assert_eq!(decode(&from_hex(hex), 0).unwrap().inst, inst);
    }
}

/// 浮動小数点の符号。期待する値は GNU as の出力
#[test]
fn float_encodings_match_another_assembler() {
    let float = |precision, op, dst, src| Float {
        precision,
        op,
        dst,
        src,
    };
    let multiply_add = |precision, negate_product, negate_addend, dst, a, b| MultiplyAdd {
        precision,
        negate_product,
        negate_addend,
        dst,
        a,
        b,
    };
    let compare = |precision, signal, a, b| CompareFloat {
        precision,
        signal,
        a,
        b,
    };
    let shuffle = |op, dst, src| Shuffle { op, dst, src };
    let packed = |op, lane, dst, src| Packed { op, lane, dst, src };
    let aes = |op, dst, src| Aes { op, dst, src };
    let sha256 = |op, dst, src| Sha256 { op, dst, src };
    let widen = |signed, from, dst, src| WidenPacked {
        signed,
        from,
        dst,
        src,
    };
    let round = |precision, to, inexact, dst, src| RoundFloat {
        precision,
        to,
        inexact,
        dst,
        src,
    };
    let to_xmm = |width, dst, src| GprToXmm { width, dst, src };
    let from_xmm = |width, dst, src| XmmToGpr { width, dst, src };
    let convert = |from, dst, src| ConvertFloat { from, dst, src };
    let to_integer = |width, dst, src| DoubleToInteger { width, dst, src };
    let from_integer = |precision, dst, src| IntegerToFloat {
        precision,
        dst,
        src,
    };
    for (inst, hex, text) in [
        (to_xmm(W32, Xmm0, Rdx), "660f6ec2", "movd xmm0, edx"),
        (to_xmm(W64, Xmm2, Rdx), "66480f6ed2", "movq xmm2, rdx"),
        (to_xmm(W32, Xmm1, R9), "66410f6ec9", "movd xmm1, r9d"),
        (from_xmm(W32, Rax, Xmm1), "660f7ec8", "movd eax, xmm1"),
        (from_xmm(W64, Rsi, Xmm2), "66480f7ed6", "movq rsi, xmm2"),
        (from_xmm(W64, R8, Xmm0), "66490f7ec0", "movq r8, xmm0"),
        (
            float(Double, FloatOp::Add, Xmm0, Xmm1),
            "f20f58c1",
            "addsd xmm0, xmm1",
        ),
        (
            float(Single, FloatOp::Sub, Xmm2, Xmm1),
            "f30f5cd1",
            "subss xmm2, xmm1",
        ),
        (
            float(Double, FloatOp::Mul, Xmm1, Xmm2),
            "f20f59ca",
            "mulsd xmm1, xmm2",
        ),
        (
            float(Single, FloatOp::Div, Xmm0, Xmm2),
            "f30f5ec2",
            "divss xmm0, xmm2",
        ),
        (
            float(Double, FloatOp::Sqrt, Xmm0, Xmm0),
            "f20f51c0",
            "sqrtsd xmm0, xmm0",
        ),
        (
            multiply_add(Double, false, false, Xmm0, Xmm1, Xmm2),
            "c4e2f1b9c2",
            "vfmadd231sd xmm0, xmm1, xmm2",
        ),
        (
            multiply_add(Single, false, true, Xmm0, Xmm1, Xmm2),
            "c4e271bbc2",
            "vfmsub231ss xmm0, xmm1, xmm2",
        ),
        (
            multiply_add(Single, true, false, Xmm2, Xmm0, Xmm1),
            "c4e279bdd1",
            "vfnmadd231ss xmm2, xmm0, xmm1",
        ),
        (
            multiply_add(Double, true, true, Xmm0, Xmm1, Xmm2),
            "c4e2f1bfc2",
            "vfnmsub231sd xmm0, xmm1, xmm2",
        ),
        (
            compare(Double, false, Xmm0, Xmm1),
            "660f2ec1",
            "ucomisd xmm0, xmm1",
        ),
        (
            compare(Single, false, Xmm2, Xmm0),
            "0f2ed0",
            "ucomiss xmm2, xmm0",
        ),
        (
            compare(Double, true, Xmm0, Xmm1),
            "660f2fc1",
            "comisd xmm0, xmm1",
        ),
        (
            compare(Single, true, Xmm1, Xmm2),
            "0f2fca",
            "comiss xmm1, xmm2",
        ),
        (
            convert(Double, Xmm1, Xmm0),
            "f20f5ac8",
            "cvtsd2ss xmm1, xmm0",
        ),
        (
            convert(Single, Xmm2, Xmm1),
            "f30f5ad1",
            "cvtss2sd xmm2, xmm1",
        ),
        (
            round(Double, RoundTo::Nearest, false, Xmm1, Xmm0),
            "660f3a0bc808",
            "roundsd xmm1, xmm0, 8",
        ),
        (
            round(Single, RoundTo::Current, true, Xmm0, Xmm2),
            "660f3a0ac204",
            "roundss xmm0, xmm2, 4",
        ),
        (
            round(Double, RoundTo::Zero, true, Xmm0, Xmm0),
            "660f3a0bc003",
            "roundsd xmm0, xmm0, 3",
        ),
        (
            to_integer(W32, Rax, Xmm0),
            "f20f2cc0",
            "cvttsd2si eax, xmm0",
        ),
        (
            to_integer(W64, R9, Xmm1),
            "f24c0f2cc9",
            "cvttsd2si r9, xmm1",
        ),
        (
            from_integer(Double, Xmm0, Rax),
            "f2480f2ac0",
            "cvtsi2sd xmm0, rax",
        ),
        (
            from_integer(Single, Xmm1, R8),
            "f3490f2ac8",
            "cvtsi2ss xmm1, r8",
        ),
        (
            HalfToSingle {
                dst: Xmm2,
                src: Xmm1,
            },
            "c4e27913d1",
            "vcvtph2ps xmm2, xmm1",
        ),
        (
            SingleToHalf {
                dst: Xmm0,
                src: Xmm1,
            },
            "c4e3791dc804",
            "vcvtps2ph xmm0, xmm1, 4",
        ),
        (
            shuffle(ShuffleOp::InterleaveBytes, Xmm0, Xmm1),
            "660f60c1",
            "punpcklbw xmm0, xmm1",
        ),
        (
            shuffle(ShuffleOp::InterleaveWords, Xmm2, Xmm0),
            "660f61d0",
            "punpcklwd xmm2, xmm0",
        ),
        (
            shuffle(ShuffleOp::InterleaveDoublewords, Xmm1, Xmm2),
            "660f62ca",
            "punpckldq xmm1, xmm2",
        ),
        (
            shuffle(ShuffleOp::JoinLow, Xmm0, Xmm2),
            "660f6cc2",
            "punpcklqdq xmm0, xmm2",
        ),
        (
            shuffle(ShuffleOp::JoinHigh, Xmm1, Xmm1),
            "660f6dc9",
            "punpckhqdq xmm1, xmm1",
        ),
        (
            shuffle(ShuffleOp::Bytes, Xmm2, Xmm1),
            "660f3800d1",
            "pshufb xmm2, xmm1",
        ),
        (
            packed(PackedOp::Add, Lane::Byte, Xmm0, Xmm1),
            "660ffcc1",
            "paddb xmm0, xmm1",
        ),
        (
            packed(PackedOp::Add, Lane::Word, Xmm2, Xmm0),
            "660ffdd0",
            "paddw xmm2, xmm0",
        ),
        (
            packed(PackedOp::Add, Lane::Doubleword, Xmm1, Xmm2),
            "660ffeca",
            "paddd xmm1, xmm2",
        ),
        (
            packed(PackedOp::Subtract, Lane::Byte, Xmm0, Xmm1),
            "660ff8c1",
            "psubb xmm0, xmm1",
        ),
        (
            packed(PackedOp::Subtract, Lane::Word, Xmm2, Xmm0),
            "660ff9d0",
            "psubw xmm2, xmm0",
        ),
        (
            packed(PackedOp::Subtract, Lane::Doubleword, Xmm1, Xmm2),
            "660ffaca",
            "psubd xmm1, xmm2",
        ),
        (
            packed(PackedOp::Equal, Lane::Byte, Xmm0, Xmm1),
            "660f74c1",
            "pcmpeqb xmm0, xmm1",
        ),
        (
            packed(PackedOp::Equal, Lane::Word, Xmm2, Xmm0),
            "660f75d0",
            "pcmpeqw xmm2, xmm0",
        ),
        (
            packed(PackedOp::Equal, Lane::Doubleword, Xmm1, Xmm2),
            "660f76ca",
            "pcmpeqd xmm1, xmm2",
        ),
        (
            packed(PackedOp::Greater, Lane::Byte, Xmm0, Xmm1),
            "660f64c1",
            "pcmpgtb xmm0, xmm1",
        ),
        (
            packed(PackedOp::Greater, Lane::Word, Xmm2, Xmm0),
            "660f65d0",
            "pcmpgtw xmm2, xmm0",
        ),
        (
            packed(PackedOp::Greater, Lane::Doubleword, Xmm1, Xmm2),
            "660f66ca",
            "pcmpgtd xmm1, xmm2",
        ),
        (
            packed(PackedOp::MaximumSigned, Lane::Byte, Xmm0, Xmm1),
            "660f383cc1",
            "pmaxsb xmm0, xmm1",
        ),
        (
            packed(PackedOp::MaximumSigned, Lane::Word, Xmm2, Xmm0),
            "660feed0",
            "pmaxsw xmm2, xmm0",
        ),
        (
            packed(PackedOp::MaximumSigned, Lane::Doubleword, Xmm1, Xmm2),
            "660f383dca",
            "pmaxsd xmm1, xmm2",
        ),
        (
            packed(PackedOp::MinimumSigned, Lane::Byte, Xmm0, Xmm1),
            "660f3838c1",
            "pminsb xmm0, xmm1",
        ),
        (
            packed(PackedOp::MinimumSigned, Lane::Word, Xmm2, Xmm0),
            "660fead0",
            "pminsw xmm2, xmm0",
        ),
        (
            packed(PackedOp::MinimumSigned, Lane::Doubleword, Xmm1, Xmm2),
            "660f3839ca",
            "pminsd xmm1, xmm2",
        ),
        (
            packed(PackedOp::MaximumUnsigned, Lane::Byte, Xmm0, Xmm1),
            "660fdec1",
            "pmaxub xmm0, xmm1",
        ),
        (
            packed(PackedOp::MaximumUnsigned, Lane::Word, Xmm2, Xmm0),
            "660f383ed0",
            "pmaxuw xmm2, xmm0",
        ),
        (
            packed(PackedOp::MaximumUnsigned, Lane::Doubleword, Xmm1, Xmm2),
            "660f383fca",
            "pmaxud xmm1, xmm2",
        ),
        (
            packed(PackedOp::MinimumUnsigned, Lane::Byte, Xmm0, Xmm1),
            "660fdac1",
            "pminub xmm0, xmm1",
        ),
        (
            packed(PackedOp::MinimumUnsigned, Lane::Word, Xmm2, Xmm0),
            "660f383ad0",
            "pminuw xmm2, xmm0",
        ),
        (
            packed(PackedOp::MinimumUnsigned, Lane::Doubleword, Xmm1, Xmm2),
            "660f383bca",
            "pminud xmm1, xmm2",
        ),
        (
            packed(PackedOp::Multiply, Lane::Word, Xmm2, Xmm0),
            "660fd5d0",
            "pmullw xmm2, xmm0",
        ),
        (
            packed(PackedOp::Multiply, Lane::Doubleword, Xmm1, Xmm2),
            "660f3840ca",
            "pmulld xmm1, xmm2",
        ),
        (
            widen(true, Lane::Byte, Xmm0, Xmm1),
            "660f3820c1",
            "pmovsxbw xmm0, xmm1",
        ),
        (
            widen(true, Lane::Word, Xmm2, Xmm0),
            "660f3823d0",
            "pmovsxwd xmm2, xmm0",
        ),
        (
            widen(false, Lane::Byte, Xmm1, Xmm2),
            "660f3830ca",
            "pmovzxbw xmm1, xmm2",
        ),
        (
            widen(false, Lane::Word, Xmm0, Xmm2),
            "660f3833c2",
            "pmovzxwd xmm0, xmm2",
        ),
        (
            aes(AesOp::Encrypt, Xmm0, Xmm1),
            "660f38dcc1",
            "aesenc xmm0, xmm1",
        ),
        (
            aes(AesOp::EncryptLast, Xmm2, Xmm0),
            "660f38ddd0",
            "aesenclast xmm2, xmm0",
        ),
        (
            aes(AesOp::DecryptLast, Xmm1, Xmm2),
            "660f38dfca",
            "aesdeclast xmm1, xmm2",
        ),
        (
            aes(AesOp::InverseMix, Xmm0, Xmm2),
            "660f38dbc2",
            "aesimc xmm0, xmm2",
        ),
        (
            CarrylessMultiply {
                dst: Xmm2,
                src: Xmm1,
            },
            "660f3a44d100",
            "pclmulqdq xmm2, xmm1, 0",
        ),
        (
            sha256(Sha256Op::Rounds, Xmm1, Xmm2),
            "0f38cbca",
            "sha256rnds2 xmm1, xmm2",
        ),
        (
            sha256(Sha256Op::Start, Xmm0, Xmm1),
            "0f38ccc1",
            "sha256msg1 xmm0, xmm1",
        ),
        (
            sha256(Sha256Op::Finish, Xmm2, Xmm0),
            "0f38cdd0",
            "sha256msg2 xmm2, xmm0",
        ),
    ] {
        assert_eq!(bytes(inst), from_hex(hex), "{text}");
        assert_eq!(decode(&from_hex(hex), 0).unwrap().inst, inst, "{text}");
    }
}

#[test]
fn every_form_decodes_to_itself() {
    let mut count = 0;
    all_forms(|inst| {
        let code = bytes(inst);
        let decoded = Decoded {
            inst,
            start: 0,
            end: code.len(),
        };
        assert_eq!(decode(&code, 0), Some(decoded), "{code:02x?}");
        count += 1;
    });
    assert!(count > 1_000_000, "{count}");
}

/// 飛び先と機械語の番地は、書き込んだ位置を指す。
#[test]
fn branches_reach_their_targets() {
    let mut asm = Assembler::default();
    let back = asm.jump_if(Cond::NotEqual);
    asm.emit(ComplementCarry);
    let forward = asm.jump();
    asm.patch(back, 0);
    asm.patch(forward, asm.position());
    let address = asm.code_address(Rax);
    asm.patch(address, 0);
    assert_eq!((back, forward, address), (2, 8, 16));
    let code = asm.finish();
    assert_eq!(
        code,
        from_hex("0f85faffffff f5 e901000000 cc 488d05 ecffffff")
    );

    let at = |start| decode(&code, start).unwrap();
    assert_eq!(at(0).flow(), Flow::Branch(0));
    assert_eq!(at(6).flow(), Flow::Next);
    assert_eq!(at(7).flow(), Flow::Jump(13));
    assert_eq!(at(12).flow(), Flow::Stop);
    // 番地を作るだけの命令は、分岐ではない
    assert_eq!(at(13).flow(), Flow::Next);
    assert_eq!(at(13).code_address(), Some(0));
    assert_eq!([0, 6, 7].map(|start| at(start).code_address()), [None; 3]);

    // 32 ビットを超えても負に変わらない
    let far = [
        &[0xf5; 8][..],
        &bytes(Jump { relative: i32::MAX }),
        &bytes(Jump { relative: i32::MIN }),
    ]
    .concat();
    let flow = |start| decode(&far, start).unwrap().flow();
    assert_eq!(flow(8), Flow::Jump(13 + i64::from(i32::MAX)));
    assert_eq!(flow(13), Flow::Jump(18 + i64::from(i32::MIN)));
}

/// 変換器が作らないバイト列は、意味が同じでも拒否する。
#[test]
fn other_encodings_are_refused() {
    for (hex, what) in [
        // REX がないと AH〜BH になる (手本の検証器の穴)
        ("0f94c6", "sete dh"),
        ("0fb6c7", "movzx eax, bh"),
        ("0fb6c6", "movzx eax, dh"),
        ("0fbec4", "movsx eax, ah"),
        ("88340f", "mov [rdi + rcx], dh"),
        // 要らない REX と、無視されるビット
        ("4089d8", "空の REX"),
        ("400f94c0", "al には要らない REX"),
        ("40c3", "ret の REX"),
        ("40b800000000", "mov の空の REX"),
        ("4289d8", "使われない REX.X"),
        ("42ffe0", "jmp rax の REX.X"),
        ("44f7d8", "命令の種類に付いた REX.R"),
        ("4483c001", "add eax, 1 の REX.R"),
        ("48ffe0", "jmp rax の REX.W"),
        ("480f94c0", "sete の REX.W"),
        ("48e900000000", "jmp の REX.W"),
        ("480fb60411", "movzx の REX.W"),
        ("42b800000000", "mov の REX.X"),
        ("4499", "cdq の REX.R"),
        // 接頭辞
        ("6689d8", "mov ax, bx"),
        ("6648890411", "66 と REX.W"),
        ("486689 0411", "REX の後の 66"),
        ("66668904 11", "二重の 66"),
        ("4848 89d8", "二重の REX"),
        ("f348 89d8", "rep"),
        ("f0480111", "lock add"),
        ("64488b01", "fs:"),
        ("67488b01", "32 ビットの番地"),
        ("2e0f8400000000", "分岐の予測の指定"),
        ("660f1f440000", "長い nop"),
        // 長い方の符号
        ("8b8000000000", "変位 0 の 32 ビット"),
        ("8b8001000000", "変位 1 の 32 ビット"),
        ("8b4000", "変位 0 の 8 ビット"),
        ("8b0421", "index なしで、要らない SIB"),
        ("8b0464", "index なしで scale 2"),
        ("4881c001000000", "add rax, 1 の 32 ビット"),
        ("48b80100000000000000", "mov rax, 1 の 64 ビット"),
        ("48b8ffffffffffffffff", "mov rax, -1 の 64 ビット"),
        (
            "48b8ffffffff00000000",
            "32 ビットに収まる最大の値の 64 ビット",
        ),
        (
            "48b800000080ffffffff",
            "符号拡張で書ける最小の値の 64 ビット",
        ),
        ("48c7c001000000", "mov rax, 1 の符号拡張"),
        ("c7c001000000", "mov eax, 1 の C7"),
        ("488bc3", "mov rax, rbx の 8B"),
        ("4803c1", "add rax, rcx の 03"),
        ("4805ffffff7f", "add rax, imm の短い形"),
        ("eb00", "8 ビットの jmp"),
        ("7400", "8 ビットの je"),
        ("c1e000", "shl eax, 0"),
        ("48c1c800", "ror rax, 0"),
        ("0facc800", "shrd eax, ecx, 0"),
        ("c1e020", "shl eax, 32"),
        ("48c1e040", "shl rax, 64"),
        ("480fbae040", "bt rax, 64"),
        ("0facc820", "shrd eax, ecx, 32"),
        // 番地の形
        ("8b0451", "scale 2"),
        ("8b0491", "scale 4"),
        ("8b042500000000", "base なし"),
        ("8b04c500000000", "base なしで index あり"),
        ("8b0500000000", "RIP 相対の mov"),
        ("ff2500000000", "RIP 相対の jmp"),
        ("493b0500000000", "RIP 相対の cmp と REX.B"),
        ("498d0500000000", "RIP 相対の lea の REX.B"),
        ("488dc0", "レジスタの lea"),
        ("8d4110", "lea eax"),
        // 使わない命令
        ("013411", "メモリへの add"),
        ("483301", "メモリからの xor"),
        ("3b01", "32 ビットの cmp とメモリ"),
        ("f7c800000000", "test の別の番号"),
        ("c1f001", "shl の別の番号"),
        ("ffd0", "call"),
        ("e800000000", "call"),
        ("50", "push"),
        ("0f05", "syscall"),
        ("40cc", "int3 の REX"),
        ("cd03", "int 3"),
        ("0f0b", "ud2"),
        ("90", "nop"),
        ("0fba e801", "bts"),
        ("6348c1", "REX の位置"),
        ("63c1", "REX.W のない movsxd"),
        ("0fae01", "fxsave"),
        ("c5f877", "vzeroupper"),
        // XMM とメモリの間、使わないレジスタ、幅、演算
        ("660f6f0439", "movdqa xmm0, [rcx + rdi]"),
        ("f30f6f0439", "movdqu xmm0, [rcx + rdi]"),
        ("f30f7f0439", "movdqu [rcx + rdi], xmm0"),
        ("660f7f0439", "movdqa [rcx + rdi], xmm0"),
        ("0f100439", "movups xmm0, [rcx + rdi]"),
        ("f20f1000", "movsd xmm0, [rax]"),
        ("f20f5800", "addsd xmm0, [rax]"),
        ("c4e2f1b900", "vfmadd231sd xmm0, xmm1, [rax]"),
        ("c4e3791d0804", "vcvtps2ph [rax], xmm1, 4"),
        ("660f6ed8", "movd xmm3, eax"),
        ("66440f6ec0", "movd xmm8, eax"),
        ("660f7e00", "movd [rax], xmm0"),
        ("0f57db", "xorps xmm3, xmm3"),
        ("f20f58c3", "addsd xmm0, xmm3"),
        ("f2410f58c0", "addsd xmm0, xmm8"),
        ("c4e2e1b9c2", "vfmadd231sd xmm0, xmm3, xmm2"),
        ("c4e2b1b9c2", "vfmadd231sd xmm0, xmm9, xmm2"),
        ("c462f1b9c2", "vfmadd231sd xmm8, xmm1, xmm2"),
        ("c4c2f1b9c2", "vfmadd231sd xmm0, xmm1, xmm10"),
        ("0f57c1", "xorps xmm0, xmm1"),
        ("660f57c0", "xorpd xmm0, xmm0"),
        ("0f28c1", "movaps xmm0, xmm1"),
        ("660f58c1", "addpd xmm0, xmm1"),
        ("0f58c1", "addps xmm0, xmm1"),
        ("f20f5dc1", "minsd xmm0, xmm1"),
        ("f2480f58c1", "addsd の REX.W"),
        ("66480f2ec1", "ucomisd の REX.W"),
        ("f20f2ac0", "cvtsi2sd xmm0, eax"),
        ("f30f2cc0", "cvttss2si eax, xmm0"),
        ("f20f2dc0", "cvtsd2si eax, xmm0"),
        ("660f3a0bc010", "roundsd の、使わないビット"),
        ("660f3a09c008", "roundpd"),
        ("c4e2f1a9c2", "vfmadd213sd"),
        ("c4e2f1b8c2", "vfmadd231pd"),
        ("c4e2f5b9c2", "vfmadd231sd の L"),
        ("c4e2f0b9c2", "vfmadd231sd の接頭辞なし"),
        ("c4e27d13c1", "vcvtph2ps ymm0, xmm1"),
        ("c4e27113c1", "vcvtph2ps の、使わないレジスタの欄"),
        ("c4e2f913c1", "vcvtph2ps の W"),
        ("c4e3791dc800", "vcvtps2ph の、決まった丸め"),
        ("c4e3791dc805", "vcvtps2ph の、要らないビットの付いた丸め"),
        ("48c4e2f1b9c2", "VEX の前の REX"),
        ("66c4e2f1b9c2", "VEX の前の 66"),
        ("c5f358c2", "vaddsd"),
        ("410fae5768", "ldmxcsr [r15 + 104]"),
        ("410f ae6768", "xsave [r15 + 104]"),
        ("490fae5f68", "stmxcsr の REX.W"),
        ("0faed8", "stmxcsr のレジスタ"),
        ("660fd60439", "movq [rcx + rdi], xmm0"),
        ("0fae0439", "fxsave [rcx + rdi]"),
        // 並べ替え
        ("660f600439", "punpcklbw xmm0, [rcx + rdi]"),
        ("660f6c00", "punpcklqdq xmm0, [rax]"),
        ("660f380000", "pshufb xmm0, [rax]"),
        ("0f60c1", "punpcklbw mm0, mm1"),
        // 整数の計算
        ("660ffc0439", "paddb xmm0, [rcx + rdi]"),
        ("660f383c00", "pmaxsb xmm0, [rax]"),
        ("660f383000", "pmovzxbw xmm0, [rax]"),
        ("0ffcc1", "paddb mm0, mm1"),
        ("660ffcd8", "paddb xmm3, xmm0"),
        ("66410ffcc1", "paddb xmm0, xmm9"),
        ("66480ffcc1", "paddb の REX.W"),
        ("66480f3830c1", "pmovzxbw の REX.W"),
        ("c5f1fcc2", "vpaddb xmm0, xmm1, xmm2"),
        ("660fd4c1", "paddq xmm0, xmm1"),
        ("660fecc1", "paddsb xmm0, xmm1"),
        ("660ff1c1", "psllw xmm0, xmm1"),
        ("660ff4c1", "pmuludq xmm0, xmm1"),
        ("660f3829c1", "pcmpeqq xmm0, xmm1"),
        ("660f3821c1", "pmovsxbd xmm0, xmm1"),
        ("660f3835c1", "pmovzxdq xmm0, xmm1"),
        ("0f3800c1", "pshufb mm0, mm1"),
        ("660f68c1", "punpckhbw xmm0, xmm1"),
        ("660f67c1", "packuswb xmm0, xmm1"),
        ("660f70c100", "pshufd xmm0, xmm1, 0"),
        ("660f3801c1", "phaddw xmm0, xmm1"),
        ("660f6cc3", "punpcklqdq xmm0, xmm3"),
        ("66440f3800c0", "pshufb xmm8, xmm0"),
        ("66480f60c1", "punpcklbw の REX.W"),
        ("66480f3800c1", "pshufb の REX.W"),
        ("f30f60c1", "punpcklbw の F3"),
        ("c4e27900c1", "vpshufb xmm0, xmm0, xmm1"),
        // 暗号
        ("660f38dc00", "aesenc xmm0, [rax]"),
        ("660f38db0439", "aesimc xmm0, [rcx + rdi]"),
        ("660f38dcd8", "aesenc xmm3, xmm0"),
        ("66480f38dcc1", "aesenc の REX.W"),
        ("660f38dec1", "aesdec xmm0, xmm1"),
        ("660f3adfc100", "aeskeygenassist xmm0, xmm1, 0"),
        ("0f38dcc1", "aesenc の接頭辞なし"),
        ("660f3a440000", "pclmulqdq xmm0, [rax], 0"),
        ("660f3a44c101", "pclmulqdq xmm0, xmm1, 1"),
        ("660f3a44c110", "pclmulqdq xmm0, xmm1, 16"),
        ("660f3a44c102", "pclmulqdq の、使わないビット"),
        ("0f38cb00", "sha256rnds2 xmm0, [rax]"),
        ("0f38ccd8", "sha256msg1 xmm3, xmm0"),
        ("410f38cdc1", "sha256msg2 xmm0, xmm9"),
        ("480f38cbc1", "sha256rnds2 の REX.W"),
        ("660f38cbc1", "sha256rnds2 の 66"),
        ("0f38c8c1", "sha1nexte xmm0, xmm1"),
        ("0f38c9c1", "sha1msg1 xmm0, xmm1"),
        ("0f38cac1", "sha1msg2 xmm0, xmm1"),
        ("0f3accc100", "sha1rnds4 xmm0, xmm1, 0"),
        ("c4e271dcc2", "vaesenc xmm0, xmm1, xmm2"),
        ("c4e37144c200", "vpclmulqdq xmm0, xmm1, xmm2, 0"),
        // STLR には使わない
        ("87040f", "xchg [rdi + rcx], eax"),
        ("4887040f", "xchg [rdi + rcx], rax"),
    ] {
        assert_eq!(decode(&from_hex(hex), 0), None, "{what}");
    }
}

/// 受け付けたなら、読んだ分だけのバイト列に戻る。
fn accepted(code: &[u8]) -> bool {
    let Some(decoded) = decode(code, 0) else {
        return false;
    };
    assert_eq!(bytes(decoded.inst), code[..decoded.end], "{decoded:?}");
    true
}

/// 途中で切れた物を拒否し、後ろに続く物に左右されず、1 バイト変えても一意なままになる。
#[test]
fn damaged_instructions_are_refused_or_exact() {
    let mut seen = 0;
    let mut survived = 0;
    all_forms(|inst| {
        seen += 1;
        let mut code = bytes(inst);
        for end in 0..code.len() {
            assert_eq!(decode(&code[..end], 0), None, "{inst:?}");
        }
        if seen % 997 != 0 {
            return;
        }
        let length = code.len();
        code.extend([0x90; 8]); // 変えた結果、長くなる物のため
        assert_eq!(decode(&code, 0).unwrap().end, length);
        for at in 0..length {
            let original = code[at];
            for value in 0..=u8::MAX {
                code[at] = value;
                survived += usize::from(accepted(&code));
            }
            code[at] = original;
        }
    });
    assert!(survived > 10_000, "{survived}");
}

/// 似た番号の命令を取り違えない。乱数では、3 バイトの opcode にほとんど当たらない。
#[test]
fn every_opcode_is_refused_or_exact() {
    let mut count = 0;
    for start in [
        &[0x0f][..],
        &[0x66, 0x0f],
        &[0xf2, 0x0f],
        &[0xf3, 0x0f],
        &[0x66, 0x0f, 0x38],
        &[0x66, 0x0f, 0x3a],
        &[0x0f, 0x38],
        &[0x0f, 0x3a],
    ] {
        for opcode in 0..=u8::MAX {
            for modrm in 0..=u8::MAX {
                let code = [start, &[opcode, modrm], &[0; 8]].concat();
                count += usize::from(accepted(&code));
            }
        }
    }
    assert!(count > 500, "{count}");
}

#[test]
fn random_bytes_are_refused_or_exact() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut count = 0;
    for _ in 0..1_000_000 {
        let mut code = [random().to_le_bytes(), random().to_le_bytes()].concat();
        code.truncate(random() as usize % 16);
        count += usize::from(accepted(&code));
    }
    assert!(count > 10_000, "{count}");
    assert_eq!(decode(&[0xc3], 1), None);
    assert_eq!(decode(&[0xc3], 2), None);
}

#[test]
#[should_panic = "RSP"]
fn rsp_is_not_an_index() {
    bytes(Address {
        dst: Rax,
        mem: mem(Rax, Some((Rsp, One)), 0),
    });
}

#[test]
fn operands_outside_the_forms_are_refused() {
    let extend = |size, extend| ExtendRegister {
        size,
        extend,
        dst: Rax,
        src: Rcx,
    };
    for inst in [
        extend(B4, Zero),
        extend(B4, Sign32),
        extend(B8, Sign64),
        Load {
            size: B8,
            extend: Sign32,
            dst: Rax,
            mem: mem(Rcx, None, 0),
        },
        Shift {
            width: W32,
            op: ShiftOp::Left,
            dst: Rax,
            count: 32,
        },
        Shift {
            width: W64,
            op: ShiftOp::RotateLeft,
            dst: Rax,
            count: 0,
        },
        ShiftRightDouble {
            width: W32,
            dst: Rax,
            high: Rcx,
            count: 0,
        },
        BitTest { reg: Rax, bit: 64 },
    ] {
        assert!(
            std::panic::catch_unwind(|| bytes(inst)).is_err(),
            "{inst:?}"
        );
    }
}

const FLAGS: [(char, Flags); 6] = [
    ('O', Flags::OF),
    ('S', Flags::SF),
    ('Z', Flags::ZF),
    ('A', Flags::AF),
    ('P', Flags::PF),
    ('C', Flags::CF),
];

/// アセンブラの書き方のレジスタ名。大きさも表す
fn names(operands: impl Iterator<Item = Operand>) -> String {
    let name = |operand: Operand| {
        let name = format!("{:?}", operand.reg).to_lowercase();
        let numbered = name[1..].starts_with(|c: char| c.is_ascii_digit());
        let short = &name[1..];
        match operand.part {
            Part::Full => name,
            Part::Low32 if numbered => format!("{name}d"),
            Part::Low32 => format!("e{short}"),
            Part::Low16 => short.to_owned(),
            Part::Low8 => format!("{}l", &short[..1]),
            Part::High8 => format!("{}h", &short[..1]),
        }
    };
    operands.map(name).collect::<Vec<_>>().join(" ")
}

fn flag_reads(inst: Inst) -> String {
    let reads = inst.flags().reads;
    let read = FLAGS.iter().filter(|(_, flag)| reads.contains(*flag));
    read.map(|(name, _)| name).collect()
}

/// OF、SF、ZF、AF、PF、CF の順に、決まる物を D、不定か残りうる物を ?、変わらない物を - で表す
fn flag_writes(inst: Inst) -> String {
    let FlagEffect {
        defined, unknown, ..
    } = inst.flags();
    let effect = |flag| match (defined.contains(flag), unknown.contains(flag)) {
        (true, false) => 'D',
        (false, true) => '?',
        (false, false) => '-',
        (true, true) => '!',
    };
    FLAGS.iter().map(|(_, flag)| effect(*flag)).collect()
}

/// 検証器の前提。期待値は CPU の仕様による。実装から写さない。
///
/// 列は、値として読むレジスタ、書くレジスタ、メモリ、読むフラグ、フラグへの影響。
#[test]
fn effects_match_the_processor() {
    use AccessKind::{Read, Write};
    let at = mem(Rdi, Some((R8, One)), 8);
    #[rustfmt::skip]
    let expected = [
        (Move { width: W32, dst: Rbx, src: Rcx }, "ecx", "ebx", None, "", "------"),
        (Alu { width: W32, op: Add, dst: Rbx, src: Rcx }, "ebx ecx", "ebx", None, "", "DDDDDD"),
        (AluImmediate { width: W32, op: Add, dst: Rbx, imm: 1 }, "ebx", "ebx", None, "", "DDDDDD"),
        (Alu { width: W32, op: Or, dst: Rbx, src: Rcx }, "ebx ecx", "ebx", None, "", "DDD?DD"),
        (AluImmediate { width: W32, op: Or, dst: Rbx, imm: 1 }, "ebx", "ebx", None, "", "DDD?DD"),
        (Alu { width: W32, op: Adc, dst: Rbx, src: Rcx }, "ebx ecx", "ebx", None, "C", "DDDDDD"),
        (AluImmediate { width: W32, op: Adc, dst: Rbx, imm: 1 }, "ebx", "ebx", None, "C", "DDDDDD"),
        (Alu { width: W32, op: Sbb, dst: Rbx, src: Rcx }, "ebx ecx", "ebx", None, "C", "DDDDDD"),
        (AluImmediate { width: W32, op: Sbb, dst: Rbx, imm: 1 }, "ebx", "ebx", None, "C", "DDDDDD"),
        (Alu { width: W32, op: And, dst: Rbx, src: Rcx }, "ebx ecx", "ebx", None, "", "DDD?DD"),
        (AluImmediate { width: W32, op: And, dst: Rbx, imm: 1 }, "ebx", "ebx", None, "", "DDD?DD"),
        (Alu { width: W32, op: Sub, dst: Rbx, src: Rcx }, "ebx ecx", "ebx", None, "", "DDDDDD"),
        (AluImmediate { width: W32, op: Sub, dst: Rbx, imm: 1 }, "ebx", "ebx", None, "", "DDDDDD"),
        (Alu { width: W32, op: Xor, dst: Rbx, src: Rcx }, "ebx ecx", "ebx", None, "", "DDD?DD"),
        (AluImmediate { width: W32, op: Xor, dst: Rbx, imm: 1 }, "ebx", "ebx", None, "", "DDD?DD"),
        (Alu { width: W32, op: Cmp, dst: Rbx, src: Rcx }, "ebx ecx", "", None, "", "DDDDDD"),
        (AluImmediate { width: W32, op: Cmp, dst: Rbx, imm: 1 }, "ebx", "", None, "", "DDDDDD"),
        (Test { width: W32, a: Rbx, b: Rcx }, "ebx ecx", "", None, "", "DDD?DD"),
        (TestImmediate { width: W32, reg: Rbx, imm: 1 }, "ebx", "", None, "", "DDD?DD"),
        (Shift { width: W32, op: ShiftOp::RotateLeft, dst: Rbx, count: 1 }, "ebx", "ebx", None, "", "D----D"),
        (Shift { width: W32, op: ShiftOp::RotateLeft, dst: Rbx, count: 2 }, "ebx", "ebx", None, "", "?----D"),
        (Shift { width: W32, op: ShiftOp::RotateLeft, dst: Rbx, count: 31 }, "ebx", "ebx", None, "", "?----D"),
        (ShiftByCl { width: W32, op: ShiftOp::RotateLeft, dst: Rbx }, "ebx cl", "ebx", None, "", "?----?"),
        (Shift { width: W32, op: ShiftOp::RotateRight, dst: Rbx, count: 1 }, "ebx", "ebx", None, "", "D----D"),
        (Shift { width: W32, op: ShiftOp::RotateRight, dst: Rbx, count: 2 }, "ebx", "ebx", None, "", "?----D"),
        (Shift { width: W32, op: ShiftOp::RotateRight, dst: Rbx, count: 31 }, "ebx", "ebx", None, "", "?----D"),
        (ShiftByCl { width: W32, op: ShiftOp::RotateRight, dst: Rbx }, "ebx cl", "ebx", None, "", "?----?"),
        (Shift { width: W32, op: ShiftOp::Left, dst: Rbx, count: 1 }, "ebx", "ebx", None, "", "DDD?DD"),
        (Shift { width: W32, op: ShiftOp::Left, dst: Rbx, count: 2 }, "ebx", "ebx", None, "", "?DD?DD"),
        (Shift { width: W32, op: ShiftOp::Left, dst: Rbx, count: 31 }, "ebx", "ebx", None, "", "?DD?DD"),
        (ShiftByCl { width: W32, op: ShiftOp::Left, dst: Rbx }, "ebx cl", "ebx", None, "", "??????"),
        (Shift { width: W32, op: ShiftOp::LogicalRight, dst: Rbx, count: 1 }, "ebx", "ebx", None, "", "DDD?DD"),
        (Shift { width: W32, op: ShiftOp::LogicalRight, dst: Rbx, count: 2 }, "ebx", "ebx", None, "", "?DD?DD"),
        (Shift { width: W32, op: ShiftOp::LogicalRight, dst: Rbx, count: 31 }, "ebx", "ebx", None, "", "?DD?DD"),
        (ShiftByCl { width: W32, op: ShiftOp::LogicalRight, dst: Rbx }, "ebx cl", "ebx", None, "", "??????"),
        (Shift { width: W32, op: ShiftOp::ArithmeticRight, dst: Rbx, count: 1 }, "ebx", "ebx", None, "", "DDD?DD"),
        (Shift { width: W32, op: ShiftOp::ArithmeticRight, dst: Rbx, count: 2 }, "ebx", "ebx", None, "", "?DD?DD"),
        (Shift { width: W32, op: ShiftOp::ArithmeticRight, dst: Rbx, count: 31 }, "ebx", "ebx", None, "", "?DD?DD"),
        (ShiftByCl { width: W32, op: ShiftOp::ArithmeticRight, dst: Rbx }, "ebx cl", "ebx", None, "", "??????"),
        (ShiftRightDouble { width: W32, dst: Rbx, high: Rcx, count: 1 }, "ebx ecx", "ebx", None, "", "DDD?DD"),
        (ShiftRightDouble { width: W32, dst: Rbx, high: Rcx, count: 2 }, "ebx ecx", "ebx", None, "", "?DD?DD"),
        (Unary { width: W32, op: UnaryOp::Not, reg: Rbx }, "ebx", "ebx", None, "", "------"),
        (Unary { width: W32, op: UnaryOp::Neg, reg: Rbx }, "ebx", "ebx", None, "", "DDDDDD"),
        (Wide { width: W32, op: WideOp::Mul, operand: R9 }, "eax r9d", "eax edx", None, "", "D????D"),
        (Wide { width: W32, op: WideOp::Imul, operand: R9 }, "eax r9d", "eax edx", None, "", "D????D"),
        (Wide { width: W32, op: WideOp::Div, operand: R9 }, "eax r9d edx", "eax edx", None, "", "??????"),
        (Wide { width: W32, op: WideOp::Idiv, operand: R9 }, "eax r9d edx", "eax edx", None, "", "??????"),
        (Multiply { width: W32, dst: Rbx, src: Rcx }, "ebx ecx", "ebx", None, "", "D????D"),
        (SignOfRax { width: W32 }, "eax", "edx", None, "", "------"),
        (ReverseBytes { width: W32, reg: Rbx }, "ebx", "ebx", None, "", "------"),
        // 元が 0 なら dst の 64 ビットが残るため、32 ビットでも全体を読み書きする
        (HighestBit { width: W32, dst: Rbx, src: Rcx }, "ecx rbx", "rbx", None, "", "??D???"),
        (Move { width: W64, dst: Rbx, src: Rcx }, "rcx", "rbx", None, "", "------"),
        (Alu { width: W64, op: Add, dst: Rbx, src: Rcx }, "rbx rcx", "rbx", None, "", "DDDDDD"),
        (AluImmediate { width: W64, op: Add, dst: Rbx, imm: 1 }, "rbx", "rbx", None, "", "DDDDDD"),
        (Alu { width: W64, op: Or, dst: Rbx, src: Rcx }, "rbx rcx", "rbx", None, "", "DDD?DD"),
        (AluImmediate { width: W64, op: Or, dst: Rbx, imm: 1 }, "rbx", "rbx", None, "", "DDD?DD"),
        (Alu { width: W64, op: Adc, dst: Rbx, src: Rcx }, "rbx rcx", "rbx", None, "C", "DDDDDD"),
        (AluImmediate { width: W64, op: Adc, dst: Rbx, imm: 1 }, "rbx", "rbx", None, "C", "DDDDDD"),
        (Alu { width: W64, op: Sbb, dst: Rbx, src: Rcx }, "rbx rcx", "rbx", None, "C", "DDDDDD"),
        (AluImmediate { width: W64, op: Sbb, dst: Rbx, imm: 1 }, "rbx", "rbx", None, "C", "DDDDDD"),
        (Alu { width: W64, op: And, dst: Rbx, src: Rcx }, "rbx rcx", "rbx", None, "", "DDD?DD"),
        (AluImmediate { width: W64, op: And, dst: Rbx, imm: 1 }, "rbx", "rbx", None, "", "DDD?DD"),
        (Alu { width: W64, op: Sub, dst: Rbx, src: Rcx }, "rbx rcx", "rbx", None, "", "DDDDDD"),
        (AluImmediate { width: W64, op: Sub, dst: Rbx, imm: 1 }, "rbx", "rbx", None, "", "DDDDDD"),
        (Alu { width: W64, op: Xor, dst: Rbx, src: Rcx }, "rbx rcx", "rbx", None, "", "DDD?DD"),
        (AluImmediate { width: W64, op: Xor, dst: Rbx, imm: 1 }, "rbx", "rbx", None, "", "DDD?DD"),
        (Alu { width: W64, op: Cmp, dst: Rbx, src: Rcx }, "rbx rcx", "", None, "", "DDDDDD"),
        (AluImmediate { width: W64, op: Cmp, dst: Rbx, imm: 1 }, "rbx", "", None, "", "DDDDDD"),
        (Test { width: W64, a: Rbx, b: Rcx }, "rbx rcx", "", None, "", "DDD?DD"),
        (TestImmediate { width: W64, reg: Rbx, imm: 1 }, "rbx", "", None, "", "DDD?DD"),
        (Shift { width: W64, op: ShiftOp::RotateLeft, dst: Rbx, count: 1 }, "rbx", "rbx", None, "", "D----D"),
        (Shift { width: W64, op: ShiftOp::RotateLeft, dst: Rbx, count: 2 }, "rbx", "rbx", None, "", "?----D"),
        (Shift { width: W64, op: ShiftOp::RotateLeft, dst: Rbx, count: 63 }, "rbx", "rbx", None, "", "?----D"),
        (ShiftByCl { width: W64, op: ShiftOp::RotateLeft, dst: Rbx }, "rbx cl", "rbx", None, "", "?----?"),
        (Shift { width: W64, op: ShiftOp::RotateRight, dst: Rbx, count: 1 }, "rbx", "rbx", None, "", "D----D"),
        (Shift { width: W64, op: ShiftOp::RotateRight, dst: Rbx, count: 2 }, "rbx", "rbx", None, "", "?----D"),
        (Shift { width: W64, op: ShiftOp::RotateRight, dst: Rbx, count: 63 }, "rbx", "rbx", None, "", "?----D"),
        (ShiftByCl { width: W64, op: ShiftOp::RotateRight, dst: Rbx }, "rbx cl", "rbx", None, "", "?----?"),
        (Shift { width: W64, op: ShiftOp::Left, dst: Rbx, count: 1 }, "rbx", "rbx", None, "", "DDD?DD"),
        (Shift { width: W64, op: ShiftOp::Left, dst: Rbx, count: 2 }, "rbx", "rbx", None, "", "?DD?DD"),
        (Shift { width: W64, op: ShiftOp::Left, dst: Rbx, count: 63 }, "rbx", "rbx", None, "", "?DD?DD"),
        (ShiftByCl { width: W64, op: ShiftOp::Left, dst: Rbx }, "rbx cl", "rbx", None, "", "??????"),
        (Shift { width: W64, op: ShiftOp::LogicalRight, dst: Rbx, count: 1 }, "rbx", "rbx", None, "", "DDD?DD"),
        (Shift { width: W64, op: ShiftOp::LogicalRight, dst: Rbx, count: 2 }, "rbx", "rbx", None, "", "?DD?DD"),
        (Shift { width: W64, op: ShiftOp::LogicalRight, dst: Rbx, count: 63 }, "rbx", "rbx", None, "", "?DD?DD"),
        (ShiftByCl { width: W64, op: ShiftOp::LogicalRight, dst: Rbx }, "rbx cl", "rbx", None, "", "??????"),
        (Shift { width: W64, op: ShiftOp::ArithmeticRight, dst: Rbx, count: 1 }, "rbx", "rbx", None, "", "DDD?DD"),
        (Shift { width: W64, op: ShiftOp::ArithmeticRight, dst: Rbx, count: 2 }, "rbx", "rbx", None, "", "?DD?DD"),
        (Shift { width: W64, op: ShiftOp::ArithmeticRight, dst: Rbx, count: 63 }, "rbx", "rbx", None, "", "?DD?DD"),
        (ShiftByCl { width: W64, op: ShiftOp::ArithmeticRight, dst: Rbx }, "rbx cl", "rbx", None, "", "??????"),
        (ShiftRightDouble { width: W64, dst: Rbx, high: Rcx, count: 1 }, "rbx rcx", "rbx", None, "", "DDD?DD"),
        (ShiftRightDouble { width: W64, dst: Rbx, high: Rcx, count: 2 }, "rbx rcx", "rbx", None, "", "?DD?DD"),
        (Unary { width: W64, op: UnaryOp::Not, reg: Rbx }, "rbx", "rbx", None, "", "------"),
        (Unary { width: W64, op: UnaryOp::Neg, reg: Rbx }, "rbx", "rbx", None, "", "DDDDDD"),
        (Wide { width: W64, op: WideOp::Mul, operand: R9 }, "rax r9", "rax rdx", None, "", "D????D"),
        (Wide { width: W64, op: WideOp::Imul, operand: R9 }, "rax r9", "rax rdx", None, "", "D????D"),
        (Wide { width: W64, op: WideOp::Div, operand: R9 }, "rax r9 rdx", "rax rdx", None, "", "??????"),
        (Wide { width: W64, op: WideOp::Idiv, operand: R9 }, "rax r9 rdx", "rax rdx", None, "", "??????"),
        (Multiply { width: W64, dst: Rbx, src: Rcx }, "rbx rcx", "rbx", None, "", "D????D"),
        (SignOfRax { width: W64 }, "rax", "rdx", None, "", "------"),
        (ReverseBytes { width: W64, reg: Rbx }, "rbx", "rbx", None, "", "------"),
        // 元が 0 なら dst の 64 ビットが残るため、32 ビットでも全体を読み書きする
        (HighestBit { width: W64, dst: Rbx, src: Rcx }, "rcx rbx", "rbx", None, "", "??D???"),
        (MoveImmediate { dst: Rbx, value: 1 }, "", "rbx", None, "", "------"),
        (Load { size: B1, extend: Zero, dst: Rbx, mem: at }, "", "ebx", Some((Read, B1)), "", "------"),
        (ExtendRegister { size: B1, extend: Zero, dst: Rbx, src: Rcx }, "cl", "ebx", None, "", "------"),
        (Load { size: B2, extend: Zero, dst: Rbx, mem: at }, "", "ebx", Some((Read, B2)), "", "------"),
        (ExtendRegister { size: B2, extend: Zero, dst: Rbx, src: Rcx }, "cx", "ebx", None, "", "------"),
        (Load { size: B4, extend: Zero, dst: Rbx, mem: at }, "", "ebx", Some((Read, B4)), "", "------"),
        (Load { size: B8, extend: Zero, dst: Rbx, mem: at }, "", "rbx", Some((Read, B8)), "", "------"),
        (Load { size: B1, extend: Sign32, dst: Rbx, mem: at }, "", "ebx", Some((Read, B1)), "", "------"),
        (ExtendRegister { size: B1, extend: Sign32, dst: Rbx, src: Rcx }, "cl", "ebx", None, "", "------"),
        (Load { size: B2, extend: Sign32, dst: Rbx, mem: at }, "", "ebx", Some((Read, B2)), "", "------"),
        (ExtendRegister { size: B2, extend: Sign32, dst: Rbx, src: Rcx }, "cx", "ebx", None, "", "------"),
        (Load { size: B1, extend: Sign64, dst: Rbx, mem: at }, "", "rbx", Some((Read, B1)), "", "------"),
        (ExtendRegister { size: B1, extend: Sign64, dst: Rbx, src: Rcx }, "cl", "rbx", None, "", "------"),
        (Load { size: B2, extend: Sign64, dst: Rbx, mem: at }, "", "rbx", Some((Read, B2)), "", "------"),
        (ExtendRegister { size: B2, extend: Sign64, dst: Rbx, src: Rcx }, "cx", "rbx", None, "", "------"),
        (Load { size: B4, extend: Sign64, dst: Rbx, mem: at }, "", "rbx", Some((Read, B4)), "", "------"),
        (ExtendRegister { size: B4, extend: Sign64, dst: Rbx, src: Rcx }, "ecx", "rbx", None, "", "------"),
        (Store { size: B1, mem: at, src: Rcx }, "cl", "", Some((Write, B1)), "", "------"),
        (Store { size: B2, mem: at, src: Rcx }, "cx", "", Some((Write, B2)), "", "------"),
        (Store { size: B4, mem: at, src: Rcx }, "ecx", "", Some((Write, B4)), "", "------"),
        (Store { size: B8, mem: at, src: Rcx }, "rcx", "", Some((Write, B8)), "", "------"),
        (Address { dst: Rbx, mem: at }, "rdi r8", "rbx", None, "", "------"),
        (CodeAddress { dst: Rbx, relative: 0 }, "", "rbx", None, "", "------"),
        (CompareMemory { reg: Rbx, mem: at }, "rbx", "", Some((Read, B8)), "", "DDDDDD"),
        (BitTest { reg: Rbx, bit: 1 }, "rbx", "", None, "", "??-??D"),
        (ComplementCarry, "", "", None, "C", "-----D"),
        (FlagsToAh, "", "ah", None, "SZAPC", "------"),
        (AhToFlags, "ah", "", None, "", "-DDDDD"),
        (AddAl { imm: 1 }, "al", "al", None, "", "DDDDDD"),
        (GprToXmm { width: W32, dst: Xmm0, src: Rcx }, "ecx", "", None, "", "------"),
        (GprToXmm { width: W64, dst: Xmm0, src: Rcx }, "rcx", "", None, "", "------"),
        (XmmToGpr { width: W32, dst: Rbx, src: Xmm0 }, "", "ebx", None, "", "------"),
        (XmmToGpr { width: W64, dst: Rbx, src: Xmm0 }, "", "rbx", None, "", "------"),
        (ClearXmm { reg: Xmm0 }, "", "", None, "", "------"),
        (Float { precision: Double, op: FloatOp::Add, dst: Xmm0, src: Xmm1 }, "", "", None, "", "------"),
        (
            MultiplyAdd { precision: Double, negate_product: false, negate_addend: false, dst: Xmm0, a: Xmm1, b: Xmm2 },
            "", "", None, "", "------",
        ),
        (CompareFloat { precision: Double, signal: false, a: Xmm0, b: Xmm1 }, "", "", None, "", "DDDDDD"),
        (CompareFloat { precision: Single, signal: true, a: Xmm0, b: Xmm1 }, "", "", None, "", "DDDDDD"),
        (ConvertFloat { from: Double, dst: Xmm0, src: Xmm1 }, "", "", None, "", "------"),
        (
            RoundFloat { precision: Double, to: RoundTo::Zero, inexact: true, dst: Xmm0, src: Xmm1 },
            "", "", None, "", "------",
        ),
        (DoubleToInteger { width: W32, dst: Rbx, src: Xmm0 }, "", "ebx", None, "", "------"),
        (DoubleToInteger { width: W64, dst: Rbx, src: Xmm0 }, "", "rbx", None, "", "------"),
        (IntegerToFloat { precision: Double, dst: Xmm0, src: Rcx }, "rcx", "", None, "", "------"),
        (HalfToSingle { dst: Xmm0, src: Xmm1 }, "", "", None, "", "------"),
        (SingleToHalf { dst: Xmm0, src: Xmm1 }, "", "", None, "", "------"),
        (Shuffle { op: ShuffleOp::Bytes, dst: Xmm0, src: Xmm1 }, "", "", None, "", "------"),
        (Packed { op: PackedOp::Add, lane: Lane::Byte, dst: Xmm0, src: Xmm1 }, "", "", None, "", "------"),
        (WidenPacked { signed: true, from: Lane::Byte, dst: Xmm0, src: Xmm1 }, "", "", None, "", "------"),
        (Aes { op: AesOp::Encrypt, dst: Xmm0, src: Xmm1 }, "", "", None, "", "------"),
        (CarrylessMultiply { dst: Xmm0, src: Xmm1 }, "", "", None, "", "------"),
        (Sha256 { op: Sha256Op::Rounds, dst: Xmm1, src: Xmm2 }, "", "", None, "", "------"),
        (StoreControl { mem: at }, "", "", Some((Write, B4)), "", "------"),
        (Jump { relative: 0 }, "", "", None, "", "------"),
        (Breakpoint, "", "", None, "", "------"),
        (JumpRegister { reg: Rbx }, "rbx", "", None, "", "------"),
        (JumpMemory { mem: at }, "", "", Some((Read, B8)), "", "------"),
    ];
    let conditions = [
        (Cond::Overflow, "O"),
        (Cond::NotOverflow, "O"),
        (Cond::Below, "C"),
        (Cond::AboveOrEqual, "C"),
        (Cond::Equal, "Z"),
        (Cond::NotEqual, "Z"),
        (Cond::BelowOrEqual, "ZC"),
        (Cond::Above, "ZC"),
        (Cond::Sign, "S"),
        (Cond::NotSign, "S"),
        (Cond::Parity, "P"),
        (Cond::NotParity, "P"),
        (Cond::Less, "OS"),
        (Cond::GreaterOrEqual, "OS"),
        (Cond::LessOrEqual, "OSZ"),
        (Cond::Greater, "OSZ"),
    ];

    let mut seen = Vec::new();
    let mut check = |inst: Inst, reads, writes, memory: Option<Access>, flags_read, flags| {
        seen.push(std::mem::discriminant(&inst));
        assert_eq!(names(inst.value_reads()), reads, "{inst:?}");
        assert_eq!(names(inst.writes()), writes, "{inst:?}");
        assert_eq!(inst.memory(), memory, "{inst:?}");
        assert_eq!(flag_reads(inst), flags_read, "{inst:?}");
        assert_eq!(flag_writes(inst), flags, "{inst:?}");
    };
    for (inst, reads, writes, memory, flags_read, flags) in expected {
        let memory = memory.map(|(kind, size)| Access {
            mem: at,
            size,
            kind,
        });
        check(inst, reads, writes, memory, flags_read, flags);
    }
    // 番地 RSP から読み、RSP を進める
    let top = Some(Access {
        mem: mem(Rsp, None, 0),
        size: B8,
        kind: Read,
    });
    check(Return, "rsp", "rsp", top, "", "------");
    assert_eq!(conditions.map(|(cond, _)| cond), CONDITIONS);
    for (cond, read) in conditions {
        for (width, reads, writes) in [(W32, "ebx ecx", "ebx"), (W64, "rbx rcx", "rbx")] {
            let inst = MoveIf {
                width,
                cond,
                dst: Rbx,
                src: Rcx,
            };
            check(inst, reads, writes, None, read, "------");
        }
        let set = SetIf { cond, dst: Rbx };
        check(set, "", "bl", None, read, "------");
        let jump = JumpIf { cond, relative: 0 };
        check(jump, "", "", None, read, "------");
    }
    all_forms(|inst| {
        let kind = std::mem::discriminant(&inst);
        assert!(seen.contains(&kind), "表にない: {inst:?}");
    });
}

/// 下位だけを書く命令は、元の値も読む。消すか全体を書く命令だけが、読まずに書く。
#[test]
fn xmm_effects_include_the_kept_parts() {
    all_forms(|inst| {
        let reads: Vec<_> = inst.xmm_reads().collect();
        let (expected, written) = match inst {
            GprToXmm { dst, .. } | ClearXmm { reg: dst } => (vec![], Some(dst)),
            XmmToGpr { src, .. } | DoubleToInteger { src, .. } => (vec![src], None),
            HalfToSingle { dst, src }
            | SingleToHalf { dst, src }
            | WidenPacked { dst, src, .. }
            | Aes {
                op: AesOp::InverseMix,
                dst,
                src,
            } => (vec![src], Some(dst)),
            IntegerToFloat { dst, .. } => (vec![dst], Some(dst)),
            Float { dst, src, .. }
            | Shuffle { dst, src, .. }
            | Packed { dst, src, .. }
            | Aes { dst, src, .. }
            | CarrylessMultiply { dst, src }
            | ConvertFloat { dst, src, .. }
            | RoundFloat { dst, src, .. } => (vec![dst, src], Some(dst)),
            Sha256 {
                op: Sha256Op::Rounds,
                dst,
                src,
            } => (vec![dst, src, Xmm0], Some(dst)),
            Sha256 { dst, src, .. } => (vec![dst, src], Some(dst)),
            MultiplyAdd { dst, a, b, .. } => (vec![dst, a, b], Some(dst)),
            CompareFloat { a, b, .. } => (vec![a, b], None),
            _ => (vec![], None),
        };
        assert_eq!((reads, inst.xmm_writes()), (expected, written), "{inst:?}");
    });
}

/// `reads` は、`value_reads` に番地のレジスタを足した物になる。
#[test]
fn addresses_are_among_the_reads() {
    let at = mem(Rdi, Some((R8, Eight)), 0);
    let store = |mem| Store {
        size: B1,
        mem,
        src: Rcx,
    };
    for (inst, reads) in [
        (store(at), "cl rdi r8"),
        (store(mem(R9, None, 0)), "cl r9"),
        (CompareMemory { reg: Rbx, mem: at }, "rbx rdi r8"),
        (JumpMemory { mem: at }, "rdi r8"),
        (Address { dst: Rbx, mem: at }, "rdi r8"),
        (
            Move {
                width: W32,
                dst: Rbx,
                src: Rcx,
            },
            "ecx",
        ),
        (Return, "rsp rsp"),
    ] {
        assert_eq!(names(inst.reads()), reads, "{inst:?}");
    }
}

/// 整数の計算のうち、0F 38 で始まる符号の物は SSE4.1、他は SSE2。
#[test]
fn packed_instructions_need_the_processor_that_has_them() {
    let old = Processor {
        sse4_1: false,
        ..Processor::ALL
    };
    let mut newer = 0;
    all_forms(|inst| {
        if matches!(inst, Packed { .. } | WidenPacked { .. }) {
            let extended = bytes(inst)[2] == 0x38;
            assert_eq!(old.runs(&inst), !extended, "{inst:?}");
            newer += u32::from(extended);
        }
    });
    // XMM の 9 組ずつ
    assert_eq!(newer, 9 * (9 + 4));
}

/// 次の命令へ進まない物と、除算の例外を起こしうる物は、他にない。
#[test]
fn only_known_instructions_leave_or_divide() {
    all_forms(|inst| {
        let code = bytes(inst);
        let flow = decode(&code, 0).unwrap().flow();
        let end = code.len() as i64;
        let expected = match inst {
            Jump { relative } => Flow::Jump(end + i64::from(relative)),
            JumpIf { relative, .. } => Flow::Branch(end + i64::from(relative)),
            JumpRegister { .. } | JumpMemory { .. } | Return => Flow::Indirect,
            Breakpoint => Flow::Stop,
            _ => Flow::Next,
        };
        assert_eq!(flow, expected, "{inst:?}");
        let divides = matches!(
            inst,
            Wide {
                op: WideOp::Div | WideOp::Idiv,
                ..
            }
        );
        assert_eq!(inst.can_raise_divide_error(), divides, "{inst:?}");
    });
}
