//! 解釈器の命令の意味を、実際の CPU と比べる。検証器が通した語を、そのまま動かす。

use sandbox_jit::fuzzing::Rng;

use super::super::native::{Code, value};
use super::*;

const LEN: usize = 256;

#[repr(C)]
#[derive(Clone, Debug)]
struct Registers {
    general: [u64; 32],
    vectors: [u128; 32],
    nzcv: u64,
    fpsr: u64,
}

const VECTORS_AT: u32 = std::mem::offset_of!(Registers, vectors) as u32;
const NZCV_AT: u32 = std::mem::offset_of!(Registers, nzcv) as u32;
const FPSR_AT: u32 = std::mem::offset_of!(Registers, fpsr) as u32;

/// 全てのレジスタを X0 の指す所から読み、1 語を動かし、同じ所へ書く関数
fn wrapped(word: u32) -> Vec<u8> {
    // 64 ビットと 128 ビットの、LDR と STR
    let x = |load: u32, reg: u32, base: u32, at: u32| {
        0xf900_0000 | load << 22 | at / 8 << 10 | base << 5 | reg
    };
    let q = |load: u32, reg: u32, base: u32, at: u32| {
        0x3d80_0000 | load << 22 | at / 16 << 10 | base << 5 | reg
    };
    const SP: u32 = 31;
    let others = || (1..31).filter(|reg| *reg != PLATFORM as u32);
    // 呼び出し側のために残す物
    let saved = |load| {
        let general = (19..31).map(move |reg| x(load, reg, SP, 8 * (reg - 19)));
        general.chain((8..16).map(move |reg| q(load, reg, SP, 96 + 16 * (reg - 8))))
    };
    let vectors = |load| (0..32).map(move |reg| q(load, reg, 0, VECTORS_AT + 16 * reg));
    let general = |load| others().map(move |reg| x(load, reg, 0, 8 * reg));
    let mut words = vec![0xd104_03ff]; // SUB SP, SP, #256
    words.extend(saved(0));
    words.push(x(0, 0, SP, 232));
    words.extend(vectors(1));
    words.extend([
        x(1, 1, 0, NZCV_AT),
        0xd51b_4201,
        x(1, 1, 0, FPSR_AT),
        0xd51b_4421,
    ]);
    words.extend(general(1));
    words.push(x(1, 0, 0, 0));
    words.push(word);
    words.extend([x(0, 0, SP, 240), x(1, 0, SP, 232)]);
    words.extend(general(0));
    words.extend([x(1, 1, SP, 240), x(0, 1, 0, 0)]);
    words.extend(vectors(0));
    words.extend([
        0xd53b_4201,
        x(0, 1, 0, NZCV_AT),
        0xd53b_4421,
        x(0, 1, 0, FPSR_AT),
    ]);
    words.extend(saved(1));
    words.extend([0x9104_03ff, 0xd65f_03c0]); // ADD SP と RET
    words.into_iter().flat_map(u32::to_le_bytes).collect()
}

/// この CPU にない拡張
fn missing() -> u64 {
    use std::arch::is_aarch64_feature_detected as has;
    let has = [
        (AES, has!("aes")),
        (PMULL, has!("pmull")),
        (SHA1, has!("sha2")),
        (SHA2, has!("sha2")),
        (CRC32, has!("crc")),
        (SHA512, has!("sha3")),
        (SHA3, has!("sha3")),
        (JSCVT, has!("jsconv")),
        (DOTPROD, has!("dotprod")),
    ];
    has.iter()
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

    fn native(&self, word: u32, cpu: &Cpu) -> Registers {
        let mut registers = Registers {
            general: cpu.general,
            vectors: cpu.vectors,
            nzcv: u64::from(cpu.flags) << 28,
            fpsr: 0,
        };
        // SAFETY: SP と X18 を使わない 1 語を、レジスタの読み書きで挟んだ関数。メモリは呼び出し側が決める
        unsafe { self.code.run(&wrapped(word), &mut registers) };
        registers
    }

    /// ブロックの中の分岐でない命令を比べ、比べた行を返す
    pub fn compare(&mut self, program: &Program, _: &[u8]) -> Vec<String> {
        let mut compared = Vec::new();
        for inst in &program.insts {
            let absent =
                needs(inst.word, inst.kind).is_some_and(|bit| self.missing >> bit & 1 != 0);
            if absent || Machine::check_registers(*inst).is_err() {
                continue;
            }
            let rng = &mut self.rng;
            let mut cpu = Cpu {
                general: std::array::from_fn(|_| value(rng)),
                vectors: std::array::from_fn(|_| {
                    u128::from(value(rng)) << 64 | u128::from(value(rng))
                }),
                flags: rng.next() as u32 & 15,
                status: 0,
            };
            // 桁上がりのある命令で、境目の値の組が出るようにする
            if rng.below(4) == 0 {
                cpu.general[register(inst.word, 16)] = cpu.get(register(inst.word, 5));
            }
            let done = match inst.kind {
                Kind::Integer(Integer::CodeAddress) => false,
                Kind::Integer(kind) => self.integer(*inst, kind, &cpu),
                Kind::Vector(_) => self.vector(*inst, &cpu),
                Kind::Memory(kind) => self.memory(inst.word, kind, cpu),
                Kind::ReadFlags => {
                    let rd = register(inst.word, 0);
                    let mut after = cpu;
                    after.set(rd, u64::from(cpu.flags) << 28);
                    self.same(inst.word, &cpu, &after)
                }
                Kind::WriteFlags => {
                    let mut after = cpu;
                    after.flags = (cpu.get(register(inst.word, 0)) >> 28) as u32 & 15;
                    self.same(inst.word, &cpu, &after)
                }
                _ => false,
            };
            if done {
                compared.push(name(inst.word));
            }
        }
        compared
    }

    /// 結果が、全て同じ
    fn same(&self, word: u32, before: &Cpu, after: &Cpu) -> bool {
        let real = self.native(word, before);
        for at in (0..31).filter(|at| *at != PLATFORM) {
            assert_eq!(
                real.general[at], after.general[at],
                "{word:#010x} X{at}\n{before:x?}"
            );
        }
        assert_eq!(real.vectors, after.vectors, "{word:#010x}\n{before:x?}");
        assert_eq!(
            real.nzcv >> 28,
            u64::from(after.flags),
            "{word:#010x}\n{before:x?}"
        );
        true
    }

    fn integer(&self, inst: Inst, kind: Integer, before: &Cpu) -> bool {
        let mut after = *before;
        after.integer(inst.word, kind);
        if kind == Integer::Crc32 {
            // 中身を持たないので、書く所と、読む所だけを比べる
            let real = self.native(inst.word, before);
            let rd = register(inst.word, 0);
            let mut other = *before;
            let size = 8 << bits(inst.word, 10, 2);
            let [n, m] = [5, 16].map(|from| register(inst.word, from));
            if size < 64 && n != m && m != 31 {
                other.general[m] ^= u64::MAX << size;
                let again = self.native(inst.word, &other);
                assert!(rd == 31 || again.general[rd] == real.general[rd]);
            }
            after.set(rd, real.general[rd]);
        }
        self.same(inst.word, before, &after)
    }

    fn vector(&mut self, inst: Inst, before: &Cpu) -> bool {
        let word = inst.word;
        let Kind::Vector(form) = inst.kind else {
            return false;
        };
        let shape = refine(word, form).unwrap();
        let rd = register(word, 0);
        let real = self.native(word, before);
        let mut first = *before;
        first.vector(word, shape);
        // 書く所の他は、変わらない
        let mut expected = *before;
        match shape.form {
            Vector::Compare | Vector::CompareIf => expected.flags = (real.nzcv >> 28) as u32,
            Vector::ToGeneral => {
                expected.set(rd, real.general[rd]);
                if shape.needs == Some(JSCVT) {
                    expected.flags = (real.nzcv >> 28) as u32;
                }
            }
            _ => expected.vectors[rd] = real.vectors[rd],
        }
        self.same(word, before, &expected);
        // 読まないとした所を変えても、結果は変わらない
        for _ in 0..12 {
            let rng = &mut self.rng;
            let at = match rng.below(4) {
                0 => rd,
                1 => register(word, 16),
                2 => register(word, 10),
                _ => rng.below(32),
            };
            let rn = register(word, 5);
            let (general, shift) = (rng.below(4) == 0 && rn != 31, rng.pick(&[0, 64]));
            let mut changed = || {
                let mut other = *before;
                if general {
                    other.general[rn] ^= rng.next() << 32;
                } else {
                    other.vectors[at] ^= u128::from(rng.next()) << shift;
                }
                other
            };
            let result = |cpu: &Cpu| match shape.form {
                Vector::Compare | Vector::CompareIf => cpu.flags.into(),
                Vector::ToGeneral => cpu.get(rd).into(),
                _ => cpu.vectors[rd],
            };
            // フラグだけの結果は偶然に同じになるので、何度か変えても同じなら、読まないとみなす
            let mut reads = || {
                let mut after = changed();
                after.vector(word, shape);
                result(&after) != result(&first) || after.status != first.status
            };
            if (0..8).any(|_| reads()) {
                continue;
            }
            let other = changed();
            let again = self.native(word, &other);
            let context = format!("{word:#010x} {shape:?}\n{before:x?}\n{other:x?}");
            match shape.form {
                Vector::Compare | Vector::CompareIf => {
                    assert_eq!(again.nzcv, real.nzcv, "{context}")
                }
                Vector::ToGeneral if rd == 31 => {}
                Vector::ToGeneral => assert_eq!(again.general[rd], real.general[rd], "{context}"),
                _ => assert_eq!(again.vectors[rd], real.vectors[rd], "{context}"),
            }
        }
        true
    }

    fn memory(&mut self, word: u32, kind: Memory, mut before: Cpu) -> bool {
        let [rd, rn, rm, second] = [0, 5, 16, 10].map(|from| register(word, from));
        if kind == Memory::Indexed && rn == rm {
            return false;
        }
        let mut memory = [0_u8; LEN];
        memory.fill_with(|| self.rng.next() as u8);
        let old = memory;
        let at = std::ptr::from_mut(&mut memory).expose_provenance() as u64;
        let off = (at + 100).wrapping_sub(before.address(word, kind).address);
        before.general[rn] = before.general[rn].wrapping_add(off);
        let Access { bytes, load, .. } = before.address(word, kind);
        let real = self.native(word, &before);
        // SAFETY: 上の配列。機械語が書いたので、読み直す
        let written = unsafe { std::ptr::from_ref(&memory).read_volatile() };
        let is_vector = word >> 26 & 1 == 1;
        let one = one_structure(word).filter(|_| kind == Memory::OneStructure);
        let (count, plain) = match kind {
            Memory::Structures => (structures(word).unwrap(), false),
            Memory::OneStructure => (one.unwrap().0, false),
            Memory::Pair => (2, true),
            _ => (1, true),
        };
        let register = |at: usize| match (plain, at) {
            (false, at) => (rd + at) % 32,
            (true, 0) => rd,
            _ => second,
        };
        let mut after = before;
        let mut expected = old;
        for index in 0..count {
            let place = 100 + index * bytes..100 + (index + 1) * bytes;
            let reg = register(index);
            if load {
                let mut value = [0; 16];
                value[..bytes].copy_from_slice(&old[place]);
                let value = u128::from_le_bytes(value);
                match (plain, is_vector) {
                    (true, true) => after.vectors[reg] = value,
                    (true, false) => after.set(reg, Machine::extended(word, kind, value as u64)),
                    // 中身は比べない
                    (false, _) => after.vectors[reg] = real.vectors[reg],
                }
            } else if plain {
                let value = if is_vector {
                    before.vectors[reg]
                } else {
                    before.get(reg).into()
                };
                expected[place].copy_from_slice(&value.to_le_bytes()[..bytes]);
            } else {
                expected[place.clone()].copy_from_slice(&written[place]);
            }
        }
        assert_eq!(written, expected, "{word:#010x}\n{before:x?}");
        self.same(word, &before, &after)
    }
}
