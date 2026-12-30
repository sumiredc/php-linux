//! 解釈器の命令の意味を、実際の CPU と比べる。検証器が通した機械語のバイト列を、そのまま動かす。

use super::super::native::{Code, value};
use super::*;

const LEN: usize = 256;

/// 読み書きする所。`at` は、実際の CPU が使う方の番地
struct Buffer {
    at: u64,
    bytes: [u8; LEN],
    noise: Rng,
}

impl Buffer {
    fn new(at: u64, bytes: [u8; LEN], noise: u64) -> Self {
        Self {
            at,
            bytes,
            noise: Rng(noise),
        }
    }
}

impl Memory for Buffer {
    fn load(&mut self, address: u64, bytes: usize) -> Outcome<u128> {
        let from = address.wrapping_sub(self.at) as usize;
        let mut value = [0; 16];
        value[..bytes].copy_from_slice(&self.bytes[from..from + bytes]);
        Ok(u128::from_le_bytes(value))
    }

    fn store(&mut self, address: u64, bytes: usize, value: u128) -> Outcome {
        let from = address.wrapping_sub(self.at) as usize;
        self.bytes[from..from + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
        Ok(())
    }

    fn store_control(&mut self, address: u64, value: u32) -> Outcome {
        self.store(address, 4, value.into())
    }

    fn equal(&mut self, _: u64) {}

    fn noise(&mut self) -> &mut Rng {
        &mut self.noise
    }
}

#[repr(C)]
struct Registers {
    general: [u64; 16],
    vectors: [u128; 16],
    flags: u64,
    control: u32,
    /// 元の MXCSR
    saved: u32,
}

/// 全てのレジスタを RBP の指す所から読み、1 命令を動かし、同じ所へ書く関数
fn wrapped(inst: &[u8]) -> Vec<u8> {
    let control = std::mem::offset_of!(Registers, control) as u32;
    let saved = std::mem::offset_of!(Registers, saved) as u32;
    let flags = std::mem::offset_of!(Registers, flags) as u32;
    let mut code = vec![
        0x53, 0x55, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, // PUSH
        0x48, 0x89, 0xfd, // MOV RBP, RDI
    ];
    // [RBP + disp32] を使う 1 命令
    let field = |code: &mut Vec<u8>, opcode: &[u8], reg: u32, at: u32| {
        code.extend(opcode);
        code.push((0b10 << 6 | (reg & 7) << 3 | 5) as u8);
        code.extend(at.to_le_bytes());
    };
    let everything = |code: &mut Vec<u8>, general: u8, vector: u8| {
        for reg in 0..16 {
            let rex = 0x40 | (reg as u8 >> 3) << 2;
            field(code, &[rex, 0x0f, vector], reg, 128 + 16 * reg);
            if ![RSP, RBP].contains(&(reg as usize)) {
                field(code, &[rex | 8, general], reg, 8 * reg);
            }
        }
    };
    field(&mut code, &[0x0f, 0xae], 3, saved); // STMXCSR
    field(&mut code, &[0x0f, 0xae], 2, control); // LDMXCSR
    field(&mut code, &[0xff], 6, flags); // PUSH
    code.push(0x9d); // POPFQ
    everything(&mut code, 0x8b, 0x10);
    code.extend(inst);
    everything(&mut code, 0x89, 0x11);
    code.push(0x9c); // PUSHFQ
    field(&mut code, &[0x8f], 0, flags); // POP
    field(&mut code, &[0x0f, 0xae], 3, control);
    field(&mut code, &[0x0f, 0xae], 2, saved);
    code.extend([
        0xfc, 0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5d, 0x5b, 0xc3,
    ]);
    code
}

/// この CPU にない拡張
fn missing() -> u64 {
    let has = [
        is_x86_feature_detected!("ssse3"),
        is_x86_feature_detected!("sse4.1"),
        is_x86_feature_detected!("fma"),
        is_x86_feature_detected!("f16c"),
        is_x86_feature_detected!("aes"),
        is_x86_feature_detected!("pclmulqdq"),
        is_x86_feature_detected!("sha"),
    ];
    has.iter()
        .enumerate()
        .fold(0, |all, (at, has)| all | u64::from(!has) << at)
}

pub struct Checker {
    code: Code,
    missing: u64,
    rng: Rng,
}

impl Checker {
    pub fn new() -> Self {
        Self {
            code: Code::new(),
            missing: missing(),
            rng: Rng(11),
        }
    }

    fn state(&mut self) -> Cpu {
        let rng = &mut self.rng;
        let general = std::array::from_fn(|_| value(rng));
        let vectors =
            std::array::from_fn(|_| u128::from(value(rng)) << 64 | u128::from(value(rng)));
        Cpu {
            general,
            vectors,
            flags: Flags::from_word(rng.next()),
            control: 0x1f80,
        }
    }

    fn native(&self, bytes: &[u8], cpu: &Cpu) -> Cpu {
        let mut registers = Registers {
            general: cpu.general,
            vectors: cpu.vectors,
            flags: cpu.flags.word() | 0x200,
            control: cpu.control,
            saved: 0,
        };
        // SAFETY: RSP と RBP を使わない 1 命令を、レジスタの読み書きで挟んだ関数。命令のメモリは `Buffer` の中
        unsafe { self.code.run(&wrapped(bytes), &mut registers) };
        Cpu {
            general: registers.general,
            vectors: registers.vectors,
            flags: Flags::from_word(registers.flags),
            control: registers.control,
        }
    }

    /// ブロックの中の分岐でない命令を比べ、比べた命令の名前を返す
    pub fn compare(&mut self, program: &Program, code: &[u8]) -> Vec<String> {
        let mut compared = Vec::new();
        for inst in &program.insts {
            let raw = &inst.raw;
            let jumps = matches!(
                inst.meaning,
                Meaning::Jump | Meaning::JumpIf(_) | Meaning::JumpMemory | Meaning::Breakpoint
            );
            let absent = extension(raw.mnemonic()).is_some_and(|bit| self.missing >> bit & 1 != 0);
            let registers = (0..raw.op_count()).map(|at| raw.op_register(at));
            let stack = registers
                .chain([raw.memory_base(), raw.memory_index()])
                .any(|reg| {
                    reg.is_gpr()
                        && !is_high(reg)
                        && [RSP, RBP].contains(&reg.full_register().number())
                });
            let unusable = raw.memory_base() == raw.memory_index() && uses_memory(inst);
            if jumps || absent || stack || raw.is_ip_rel_memory_operand() || unusable {
                continue;
            }
            self.compare_one(inst, &code[inst.start..inst.end]);
            compared.push(format!("{:?}", raw.mnemonic()));
        }
        compared
    }

    fn compare_one(&mut self, inst: &Inst, bytes: &[u8]) {
        let opaque = matches!(
            inst.meaning,
            Meaning::Vector { .. }
                | Meaning::ToGeneral
                | Meaning::CompareVector
                | Meaning::Sha256Rounds
        );
        let mut before = self.state();
        let mut real_memory = [0; LEN];
        real_memory.fill_with(|| self.rng.next() as u8);
        // 命令の番地が、使ってよい所の中ほどになるように、基準のレジスタを決める
        let real_at = std::ptr::from_mut(&mut real_memory).expose_provenance() as u64;
        if uses_memory(inst) {
            let base = inst.raw.memory_base().number();
            let off = (real_at + 100).wrapping_sub(before.address(&inst.raw));
            before.general[base] = before.general[base].wrapping_add(off);
        }
        let old_memory = real_memory;
        let run = |seed| {
            let mut after = before.clone();
            let mut memory = Buffer::new(real_at, old_memory, seed);
            let result = after.compute(inst, &mut memory);
            result.ok().map(|()| (after, memory.bytes))
        };
        // None は除算の例外
        let Some((first, memory)) = run(0) else {
            return;
        };
        let native = self.native(bytes, &before);
        let context = || format!("{:?} {bytes:02x?}\n前 {before:x?}\n", inst.raw);
        // SAFETY: 上の配列。機械語が書いたので、読み直す
        let written = unsafe { std::ptr::from_ref(&real_memory).read_volatile() };
        assert_eq!(written, memory, "{}", context());
        // 計算の中身を持たない命令では、書く所の他だけを比べる
        let dst = written_number(inst);
        for at in (0..16).filter(|at| ![RSP, RBP].contains(at)) {
            if inst.meaning != Meaning::ToGeneral || at != dst {
                // 0 の 32 ビットの BSR は、CPU により、上位の 32 ビットを残すか 0 にする
                let either = inst.meaning == Meaning::HighestBit
                    && inst.raw.op0_register().size() == 4
                    && first.flags.zf
                    && at == dst;
                let compared = if either { 0xffff_ffff } else { u64::MAX };
                let [got, expected] = [&native, &first].map(|cpu| cpu.general[at] & compared);
                assert_eq!(got, expected, "{at} {}", context());
            }
        }
        for at in 0..16 {
            let compared = match inst.meaning {
                Meaning::Vector {
                    write: Lane::Low(bytes),
                    ..
                } if at == dst => !mask(bytes),
                Meaning::Vector { .. } | Meaning::Sha256Rounds if at == dst => 0,
                _ => u128::MAX,
            };
            let [got, expected] = [&native, &first].map(|cpu| cpu.vectors[at] & compared);
            assert_eq!(got, expected, "XMM{at} {}", context());
        }
        if inst.meaning != Meaning::CompareVector {
            // 不定のフラグは、CPU が選びうる値のどれか
            let runs = (0..64).filter_map(run);
            let possible: Vec<u64> = runs.map(|(after, _)| after.flags.word()).collect();
            let always = possible.iter().fold(!0, |all, word| all & word);
            let sometimes = possible.iter().fold(0, |all, word| all | word);
            let got = native.flags.word();
            let fits = got & always == always && got & !sometimes == 0;
            assert!(fits, "{got:x} {always:x} {sometimes:x} {}", context());
        }
        if opaque {
            self.compare_reads(inst, bytes, &before, &first, &native);
        }
    }

    /// 解釈器が読まないとした所を変えても、実際の結果は変わらない
    fn compare_reads(&self, inst: &Inst, bytes: &[u8], before: &Cpu, first: &Cpu, native: &Cpu) {
        let mut rng = Rng(self.rng.0);
        let dst = written_number(inst);
        let write = match inst.meaning {
            Meaning::Vector {
                write: Lane::Low(bytes),
                ..
            } => mask(bytes),
            _ => u128::MAX,
        };
        for _ in 0..12 {
            // 8 か 4 バイトずつ、1 つを変える
            let at = match rng.below(3) {
                0 => dst,
                1 => {
                    inst.raw
                        .op_register(inst.raw.op_count().min(2) - 1)
                        .number()
                        % 16
                }
                _ => rng.below(16),
            };
            let part = rng.below(3);
            let mut changed = || {
                let mut other = before.clone();
                let random = u128::from(rng.next());
                match part {
                    0 => other.vectors[at] ^= random << 64,
                    1 => other.vectors[at] ^= random >> 32 << 32,
                    _ => other.general[at] ^= (random << 32) as u64,
                }
                other
            };
            let calculated = |cpu: &Cpu| {
                let mut after = cpu.clone();
                let result = after.compute(inst, &mut Buffer::new(0, [0; LEN], 0));
                result.map(|()| after)
            };
            // フラグだけの結果は偶然に同じになるので、何度か変えても同じなら、読まないとみなす
            let result = |cpu: &Cpu| match inst.meaning {
                Meaning::ToGeneral => cpu.general[dst].into(),
                Meaning::CompareVector => {
                    u128::from(cpu.flags.word()) << 32 | u128::from(cpu.control)
                }
                _ => cpu.vectors[dst] & write,
            };
            let mut reads =
                || !calculated(&changed()).is_ok_and(|after| result(&after) == result(first));
            if (0..8).any(|_| reads()) {
                continue;
            }
            let other = changed();
            let real = self.native(bytes, &other);
            let context = || format!("{:?} {bytes:02x?}\n{before:x?}\n{other:x?}", inst.raw);
            assert_eq!(result(&real), result(native), "{}", context());
            assert_eq!(real.control, native.control, "{}", context());
        }
    }
}

fn uses_memory(inst: &Inst) -> bool {
    let kinds = (0..inst.raw.op_count()).map(|at| inst.raw.op_kind(at));
    inst.meaning != Meaning::Address && kinds.into_iter().any(|kind| kind == OpKind::Memory)
}

/// 書くレジスタの番号
fn written_number(inst: &Inst) -> usize {
    inst.raw.op0_register().number() % 16
}
