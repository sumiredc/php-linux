use super::Extend;
use super::asm::Assembler;
use super::decode::{Decoded, decode};
use super::*;

use AluOp::{Adc, Add, And, Cmp, Or, Sbb, Sub, Xor};
use Extend::{Sign32, Sign64, Zero};
use Gpr::*;
use Inst::*;
use Scale::{Eight, One};
use Size::{B1, B2, B4, B8};
use Width::{W32, W64};

const REGISTERS: [Gpr; 16] = [
    Rax, Rcx, Rdx, Rbx, Rsp, Rbp, Rsi, Rdi, R8, R9, R10, R11, R12, R13, R14, R15,
];
const WIDTHS: [Width; 2] = [W32, W64];
const ALU: [AluOp; 8] = [Add, Or, Adc, Sbb, And, Sub, Xor, Cmp];
const SHIFTS: [ShiftOp; 5] = [
    ShiftOp::RotateLeft,
    ShiftOp::RotateRight,
    ShiftOp::Left,
    ShiftOp::LogicalRight,
    ShiftOp::ArithmeticRight,
];
const WIDE: [WideOp; 4] = [WideOp::Mul, WideOp::Imul, WideOp::Div, WideOp::Idiv];
const CONDITIONS: [Cond; 14] = [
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
                for count in 0..bits(width) {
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
    for inst in [ComplementCarry, FlagsToAh, AhToFlags, Return] {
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
    for count in [0, 1, bits(width) - 1] {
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
        // ret
        (Return, "c3"),
    ];
    for (inst, hex) in expected {
        assert_eq!(bytes(inst), from_hex(hex), "{inst:?}");
        assert_eq!(decode(&from_hex(hex), 0).unwrap().inst, inst);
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
    assert_eq!((back, forward, address), (2, 8, 15));
    let code = asm.finish();
    assert_eq!(code, from_hex("0f85faffffff f5 e900000000 488d05 edffffff"));

    let target = |start| decode(&code, start).unwrap().target();
    assert_eq!(target(0), Some(0));
    assert_eq!(target(6), None);
    assert_eq!(target(7), Some(12));
    assert_eq!(target(12), Some(0));

    // 32 ビットを超えても負に変わらない
    let far = [
        &[0xf5; 8][..],
        &bytes(Jump { relative: i32::MAX }),
        &bytes(Jump { relative: i32::MIN }),
    ]
    .concat();
    let target = |start| decode(&far, start).unwrap().target();
    assert_eq!(target(8), Some(13 + i64::from(i32::MAX)));
    assert_eq!(target(13), Some(18 + i64::from(i32::MIN)));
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
        ("cc", "int3"),
        ("0f0b", "ud2"),
        ("90", "nop"),
        ("0f8a00000000", "jp"),
        ("0f9ac0", "setp al"),
        ("480f4bc1", "cmovnp"),
        ("0fba e801", "bts"),
        ("6348c1", "REX の位置"),
        ("63c1", "REX.W のない movsxd"),
        ("0fae01", "fxsave"),
        ("c5f877", "vzeroupper"),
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
        BitTest { reg: Rax, bit: 64 },
    ] {
        assert!(
            std::panic::catch_unwind(|| bytes(inst)).is_err(),
            "{inst:?}"
        );
    }
}

/// 名前に出ないレジスタと、一部だけの書き込み。検証器の前提になる
#[test]
fn effects_name_what_an_instruction_touches() {
    use Part::{Full, High8, Low8, Low16, Low32};
    let reads = |inst: Inst| inst.reads().map(|o| (o.reg, o.part)).collect::<Vec<_>>();
    let writes = |inst: Inst| inst.writes().map(|o| (o.reg, o.part)).collect::<Vec<_>>();
    let at = mem(Rdi, Some((R8, One)), 8);

    let wide = |op| Wide {
        width: W64,
        op,
        operand: R9,
    };
    assert_eq!(reads(wide(WideOp::Mul)), [(Rax, Full), (R9, Full)]);
    assert_eq!(
        reads(wide(WideOp::Idiv)),
        [(Rax, Full), (R9, Full), (Rdx, Full)]
    );
    assert_eq!(writes(wide(WideOp::Div)), [(Rax, Full), (Rdx, Full)]);
    let sign = SignOfRax { width: W32 };
    assert_eq!(
        (reads(sign), writes(sign)),
        (vec![(Rax, Low32)], vec![(Rdx, Low32)])
    );
    let by_cl = ShiftByCl {
        width: W32,
        op: ShiftOp::Left,
        dst: Rbx,
    };
    assert_eq!(reads(by_cl), [(Rbx, Low32), (Rcx, Low8)]);

    let set = SetIf {
        cond: Cond::Equal,
        dst: Rsi,
    };
    assert_eq!((reads(set), writes(set)), (vec![], vec![(Rsi, Low8)]));
    assert_eq!(writes(FlagsToAh), [(Rax, High8)]);
    assert_eq!(reads(AhToFlags), [(Rax, High8)]);
    let compare = Alu {
        width: W64,
        op: Cmp,
        dst: Rax,
        src: Rcx,
    };
    assert_eq!((reads(compare).len(), writes(compare)), (2, vec![]));
    let highest = HighestBit {
        width: W32,
        dst: Rax,
        src: Rcx,
    };
    assert_eq!(reads(highest), [(Rcx, Low32), (Rax, Full)]);

    // 番地のレジスタは、メモリに触る命令では reads に出ない
    let store = Store {
        size: B2,
        mem: at,
        src: Rdx,
    };
    assert_eq!((reads(store), writes(store)), (vec![(Rdx, Low16)], vec![]));
    let access = |size, write| {
        Some(Access {
            mem: at,
            size,
            write,
        })
    };
    assert_eq!(store.memory(), access(B2, true));
    let address = Address { dst: Rax, mem: at };
    assert_eq!(reads(address), [(Rdi, Full), (R8, Full)]);
    assert_eq!(address.memory(), None);
    assert_eq!(JumpMemory { mem: at }.memory(), access(B8, false));
    let compare = CompareMemory { reg: Rdx, mem: at };
    assert_eq!(compare.memory(), access(B8, false));

    for (extend, size, part) in [
        (Zero, B1, Low32),
        (Zero, B8, Full),
        (Sign32, B1, Low32),
        (Sign64, B1, Full),
    ] {
        let load = Load {
            size,
            extend,
            dst: Rax,
            mem: at,
        };
        assert_eq!(writes(load), [(Rax, part)]);
    }
}

#[test]
fn flags_that_may_survive_are_not_defined() {
    let effect = |reads, defined, unknown| FlagEffect {
        reads,
        defined,
        unknown,
    };
    const NONE: Flags = Flags::NONE;
    const CF_OF: Flags = Flags::CF.with(Flags::OF);
    let shift = |op, count| {
        Shift {
            width: W64,
            op,
            dst: Rax,
            count,
        }
        .flags()
    };
    assert_eq!(shift(ShiftOp::Left, 0), FlagEffect::default());
    assert_eq!(
        shift(ShiftOp::Left, 1),
        effect(NONE, Flags::ALL.without(Flags::AF), Flags::AF)
    );
    assert_eq!(shift(ShiftOp::Left, 2).unknown, Flags::AF.with(Flags::OF));
    // 残りは変わらない
    assert_eq!(
        shift(ShiftOp::RotateRight, 2),
        effect(NONE, Flags::CF, Flags::OF)
    );
    let by_cl = |op| {
        ShiftByCl {
            width: W64,
            op,
            dst: Rax,
        }
        .flags()
    };
    assert_eq!(by_cl(ShiftOp::Left), effect(NONE, NONE, Flags::ALL));
    assert_eq!(by_cl(ShiftOp::RotateLeft), effect(NONE, NONE, CF_OF));

    let bit = BitTest { reg: Rax, bit: 1 }.flags();
    assert_eq!(bit.defined, Flags::CF);
    assert!(!bit.unknown.contains(Flags::ZF)); // ZF は残る
    assert_eq!(ComplementCarry.flags(), effect(Flags::CF, Flags::CF, NONE));
    assert_eq!(
        AhToFlags.flags(),
        effect(NONE, Flags::ALL.without(Flags::OF), NONE)
    );
    let add = |op| {
        Alu {
            width: W32,
            op,
            dst: Rax,
            src: Rcx,
        }
        .flags()
    };
    assert_eq!(add(Adc), effect(Flags::CF, Flags::ALL, NONE));
    assert_eq!(add(Xor).unknown, Flags::AF);

    // 定まる物と不定の物は重ならず、条件は、使うフラグだけを読む
    all_forms(|inst| {
        let flags = inst.flags();
        assert_eq!(flags.defined.without(flags.unknown), flags.defined);
    });
    let below = JumpIf {
        cond: Cond::BelowOrEqual,
        relative: 0,
    };
    assert_eq!(below.flags(), effect(Flags::CF.with(Flags::ZF), NONE, NONE));
}
