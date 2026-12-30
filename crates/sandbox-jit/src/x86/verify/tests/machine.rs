//! 小さな x86 の解釈器。検証器が通した機械語を動かし、決まりを破らないことを確かめる。
//!
//! 検証器の型や推論は使わない。命令の意味は CPU の仕様から書き、実際の CPU とも比べる ([`super::processor`])。
//! 共有するのは復号だけ。
//!
//! 番地の漏れは、ゲストの状態を同じにして、ホストの値だけを変えた 2 台を動かし、結果の違いで見つける。

use std::cmp::Ordering;
use std::collections::HashSet;

use super::crypto;
use super::program::{FIRST_SLOT, PC};
use crate::block::{Stub, Translation};
use crate::state;
use crate::x86::decode::{Decoded, decode};
use crate::x86::registers::PINS;
use crate::x86::*;

/// xorshift64*
#[derive(Clone)]
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }

    pub fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Flags {
    pub cf: bool,
    pub pf: bool,
    pub af: bool,
    pub zf: bool,
    pub sf: bool,
    pub of: bool,
}

/// レジスタとフラグ
#[derive(Clone)]
pub struct Cpu {
    pub registers: [u64; 16],
    pub xmm: [u128; 3],
    /// フラグは、計算した値だけで決まる別の値で代わりにする
    pub mxcsr: u32,
    pub flags: Flags,
    /// 不定のフラグに使う。実際の値は CPU ごとに違うが、オペランドか、前のフラグだけで決まると見なす
    pub noise: Rng,
}

const SLACK: usize = 64;
const PAGE: usize = 4096;

/// TLB の 1 つ。`page` は [`Machine::pages`] の番号
#[derive(Clone, Copy, Debug)]
struct Entry {
    set: usize,
    way: usize,
    tag: u64,
    page: usize,
    read: bool,
    write: bool,
}

/// ゲストから見える状態と、入る前に実行ループが置く値
#[derive(Clone)]
pub struct Input {
    registers: [u64; 32],
    /// [`FIELDS`] の順
    fields: [u64; FIELDS.len()],
    entries: Vec<Entry>,
    pages: Vec<Vec<u8>>,
    /// V0〜V31
    vectors: Vec<u8>,
    interrupt: u32,
    /// 残りと関係なく、進んだ命令の数だけで決まる値
    retired: u64,
}

const FIELDS: [i32; 7] = [
    state::THREAD_POINTER,
    state::FLAGS,
    state::MONITOR_ADDRESS,
    state::MONITOR_SIZE,
    state::FP_CONTROL,
    state::FP_STATUS,
    state::MXCSR,
];
const MXCSR: usize = FIELDS.len() - 1;

impl Input {
    pub fn random(rng: &mut Rng) -> Self {
        // 同じ組に 2 つずつ入る、4 つの組。並びの最後と最初の組を含む
        let mut entries = Vec::new();
        for (set, high) in [(0, 1), (1, 1), (0x3ff, 0), (0x155, 3)] {
            for way in 0..2 {
                let access = rng.below(8);
                entries.push(Entry {
                    set,
                    way,
                    tag: (high + way as u64) << 10 | set as u64,
                    page: entries.len(),
                    read: access != 0,
                    write: access > 2,
                });
            }
        }
        let value = |rng: &mut Rng| match rng.below(12) {
            0..8 => {
                let entry = rng.pick(&entries);
                let offset = match rng.below(3) {
                    0 => rng.next() % 4096,
                    1 => 4096 - rng.next() % 80,
                    _ => rng.next() % 512 * 8,
                };
                (entry.tag << 12) + offset
            }
            8 => rng.pick(&[0, 1, u64::MAX, 1 << 63, 1 << 31, 0xffff_ffff, 1 << 32]),
            9 => u64::MAX - rng.next() % 80,
            10 => rng.next() % 100,
            _ => rng.next(),
        };
        Self {
            registers: std::array::from_fn(|_| value(rng)),
            fields: {
                let mut fields = std::array::from_fn(|_| value(rng));
                // 多くは、浮動小数点を機械語で計算する設定にする
                fields[MXCSR - 2] = if rng.below(4) == 0 { rng.next() } else { 0 };
                fields[MXCSR] = 0x1f80;
                fields
            },
            pages: entries
                .iter()
                .map(|_| {
                    let mut page = vec![0; PAGE];
                    for word in page.chunks_mut(8) {
                        word.copy_from_slice(&rng.next().to_le_bytes());
                    }
                    page
                })
                .collect(),
            vectors: (0..64)
                .flat_map(|_| float_value(rng).to_le_bytes())
                .collect(),
            interrupt: u32::from(rng.below(4) == 0),
            retired: rng.next() >> 20,
            entries,
        }
    }
}

/// 整数や特別な値の多い、倍精度か、下位が単精度の値
pub fn float_value(rng: &mut Rng) -> u64 {
    let double = match rng.below(6) {
        0 => rng.pick(&[
            0.0,
            -0.0,
            f64::INFINITY,
            f64::NAN,
            f64::MIN_POSITIVE,
            5e-324,
        ]),
        1 => return rng.next(),
        2 => (rng.next() as i64) as f64,
        3 => f64::from(rng.next() as i32) / 8.0,
        _ => rng.below(64) as f64 / 4.0 - 8.0,
    };
    if rng.below(2) == 0 {
        double.to_bits()
    } else {
        rng.next() << 32 | u64::from((double as f32).to_bits())
    }
}

/// どこで終わったか。ゲストに見える分だけを持つ
#[derive(Clone, Debug, PartialEq)]
pub enum End {
    /// 値は、共通コードに渡す理由と pc
    Exit(u64, u64),
    Dispatch(u64),
    Budget(usize),
    LoopInterrupt,
    Site(Stub, usize),
    Link(usize),
    Loop,
    /// 予測が外れた先で止まった
    Speculated,
}

pub struct Machine<'a> {
    translation: &'a Translation,
    pub cpu: Cpu,
    input: Input,
    /// 状態の基準の番地
    base: u64,
    /// 機械語の番地
    code: u64,
    /// ページの番地
    hosts: Vec<u64>,
    interrupt_word: u64,
    /// V0 の番地
    vectors: u64,
    /// 照合が一致した TLB と、読み書きの別
    matched: HashSet<(usize, bool)>,
    initial: [u64; 16],
    budget: i64,
    counter: u64,
    stored: bool,
    interrupt_seen: bool,
    /// 何番目の条件分岐で、逆の側へ進むか
    mispredict: Option<usize>,
    pub branches: usize,
    speculative: bool,
}

type Outcome<T> = Result<T, String>;

enum Scalar {
    Single(f32),
    Double(f64),
}

fn half_to_single(half: u16) -> f32 {
    let (exponent, fraction) = (half >> 10 & 0x1f, f32::from(half & 0x3ff));
    let value = match exponent {
        0 => fraction * 2_f32.powi(-24),
        0x1f if fraction != 0.0 => f32::NAN,
        0x1f => f32::INFINITY,
        _ => (1024.0 + fraction) * 2_f32.powi(i32::from(exponent) - 25),
    };
    if half >> 15 == 0 { value } else { -value }
}

/// 一番近い値に丸める
fn single_to_half(single: f32) -> u16 {
    let sign = (single.to_bits() >> 16 & 0x8000) as u16;
    let value = f64::from(single.abs());
    if value.is_nan() {
        return sign | 0x7e00;
    }
    // 非正規化数と一番小さい正規化数は、同じ間隔で並ぶ
    let exponent = (value.to_bits() >> 52) as i32 - 1023;
    let exponent = exponent.max(-14);
    let steps = (value / 2_f64.powi(exponent - 10)).round_ties_even();
    // 次の指数への桁上がりは、足すだけで合う
    let bits = steps + f64::from(1024 * (exponent + 14));
    sign | bits.min(f64::from(0x7c00)) as u16
}

fn mask(bytes: u8) -> u64 {
    u64::MAX >> (64 - 8 * u32::from(bytes))
}

fn width_bytes(width: Width) -> u8 {
    match width {
        Width::W32 => 4,
        Width::W64 => 8,
    }
}

fn part_mask(part: Part) -> u64 {
    match part {
        Part::Low8 => 0xff,
        Part::High8 => 0xff00,
        Part::Low16 => 0xffff,
        Part::Low32 => 0xffff_ffff,
        Part::Full => u64::MAX,
    }
}

fn sign_extend(value: u64, bytes: u8) -> u64 {
    let shift = 64 - 8 * u32::from(bytes);
    ((value << shift) as i64 >> shift) as u64
}

impl Cpu {
    fn get(&self, reg: Gpr) -> u64 {
        self.registers[reg as usize]
    }

    fn write(&mut self, reg: Gpr, part: Part, value: u64) {
        let kept = match part {
            Part::Full | Part::Low32 => 0,
            _ => self.get(reg) & !part_mask(part),
        };
        self.registers[reg as usize] = kept | value & part_mask(part);
    }

    /// 不定のフラグ。前の値が残ることも、別の値になることもある
    fn undefined(&mut self, old: bool) -> bool {
        match self.noise.below(4) {
            0 => false,
            1 => true,
            _ => old,
        }
    }

    pub fn holds(&self, cond: Cond) -> bool {
        let f = &self.flags;
        match cond {
            Cond::Overflow => f.of,
            Cond::NotOverflow => !f.of,
            Cond::Below => f.cf,
            Cond::AboveOrEqual => !f.cf,
            Cond::Equal => f.zf,
            Cond::NotEqual => !f.zf,
            Cond::BelowOrEqual => f.cf || f.zf,
            Cond::Above => !f.cf && !f.zf,
            Cond::Sign => f.sf,
            Cond::NotSign => !f.sf,
            Cond::Parity => f.pf,
            Cond::NotParity => !f.pf,
            Cond::Less => f.sf != f.of,
            Cond::GreaterOrEqual => f.sf == f.of,
            Cond::LessOrEqual => f.zf || f.sf != f.of,
            Cond::Greater => !f.zf && f.sf == f.of,
        }
    }

    /// SF、ZF、PF
    fn result_flags(&mut self, result: u64, bytes: u8) {
        self.flags.zf = result & mask(bytes) == 0;
        self.flags.sf = result >> (8 * u32::from(bytes) - 1) & 1 != 0;
        self.flags.pf = (result as u8).count_ones().is_multiple_of(2);
    }

    /// 足し算か引き算。`carry` は、足すか引く CF
    fn sum(&mut self, a: u64, b: u64, carry: bool, subtract: bool, bytes: u8) -> u64 {
        let (a, b) = (a & mask(bytes), b & mask(bytes));
        let wide = if subtract {
            (a as u128)
                .wrapping_sub(b as u128)
                .wrapping_sub(carry.into())
        } else {
            a as u128 + b as u128 + u128::from(carry)
        };
        let result = wide as u64 & mask(bytes);
        self.result_flags(result, bytes);
        self.flags.cf = wide >> (8 * u32::from(bytes)) & 1 != 0;
        self.flags.af = (a ^ b ^ result) & 0x10 != 0;
        let overflow = if subtract {
            (a ^ b) & (a ^ result)
        } else {
            (a ^ result) & (b ^ result)
        };
        self.flags.of = overflow >> (8 * u32::from(bytes) - 1) & 1 != 0;
        result
    }

    fn alu(&mut self, op: AluOp, a: u64, b: u64, bytes: u8) -> u64 {
        let carry = self.flags.cf;
        match op {
            AluOp::Add => self.sum(a, b, false, false, bytes),
            AluOp::Adc => self.sum(a, b, carry, false, bytes),
            AluOp::Sub | AluOp::Cmp => self.sum(a, b, false, true, bytes),
            AluOp::Sbb => self.sum(a, b, carry, true, bytes),
            AluOp::And => self.logic(a & b, bytes),
            AluOp::Or => self.logic(a | b, bytes),
            AluOp::Xor => self.logic(a ^ b, bytes),
        }
    }

    fn logic(&mut self, result: u64, bytes: u8) -> u64 {
        self.result_flags(result, bytes);
        self.flags.cf = false;
        self.flags.of = false;
        self.flags.af = false; // 仕様では不定
        result & mask(bytes)
    }

    fn shift(&mut self, op: ShiftOp, value: u64, count: u32, bytes: u8) -> u64 {
        let bits = 8 * u32::from(bytes);
        let count = count % bits;
        let value = value & mask(bytes);
        if count == 0 {
            return value;
        }
        let bit = |value: u64, at: u32| value >> at & 1 != 0;
        let top = bits - 1;
        let result = match op {
            ShiftOp::RotateLeft => value << count | value >> (bits - count),
            ShiftOp::RotateRight => value >> count | value << (bits - count),
            ShiftOp::Left => value << count,
            ShiftOp::LogicalRight => value >> count,
            ShiftOp::ArithmeticRight => (sign_extend(value, bytes) as i64 >> count) as u64,
        } & mask(bytes);
        self.flags.cf = match op {
            ShiftOp::RotateLeft => bit(result, 0),
            ShiftOp::RotateRight => bit(result, top),
            ShiftOp::Left => bit(value, bits - count),
            ShiftOp::LogicalRight | ShiftOp::ArithmeticRight => bit(value, count - 1),
        };
        self.flags.of = if count != 1 {
            self.undefined(self.flags.of)
        } else {
            match op {
                ShiftOp::RotateLeft | ShiftOp::Left => bit(result, top) != self.flags.cf,
                ShiftOp::RotateRight => bit(result, top) != bit(result, top - 1),
                ShiftOp::LogicalRight => bit(value, top),
                ShiftOp::ArithmeticRight => false,
            }
        };
        if !matches!(op, ShiftOp::RotateLeft | ShiftOp::RotateRight) {
            self.result_flags(result, bytes);
            self.flags.af = self.undefined(self.flags.af);
        }
        result
    }

    /// 全てのフラグを不定にする。決まる物は、この後に書く
    fn scramble(&mut self) {
        let old = self.flags.clone();
        self.flags = Flags {
            cf: self.undefined(old.cf),
            pf: self.undefined(old.pf),
            af: self.undefined(old.af),
            zf: self.undefined(old.zf),
            sf: self.undefined(old.sf),
            of: self.undefined(old.of),
        };
    }

    /// 商と余り。例外になるなら None
    fn divide(&self, width: Width, signed: bool, divisor: u64) -> Option<(u64, u64)> {
        let bytes = width_bytes(width);
        let bits = 8 * u32::from(bytes);
        let (high, low) = (
            self.get(Gpr::Rdx) & mask(bytes),
            self.get(Gpr::Rax) & mask(bytes),
        );
        let dividend = u128::from(high) << bits | u128::from(low);
        if signed {
            let divisor = i128::from(sign_extend(divisor, bytes) as i64);
            let dividend = (dividend << (128 - 2 * bits)) as i128 >> (128 - 2 * bits);
            let quotient = dividend.checked_div(divisor)?;
            let limit = 1i128 << (bits - 1);
            (-limit..limit)
                .contains(&quotient)
                .then(|| (quotient as u64, (dividend % divisor) as u64))
        } else {
            let divisor = u128::from(divisor & mask(bytes));
            let quotient = dividend.checked_div(divisor)?;
            (quotient >> bits == 0).then(|| (quotient as u64, (dividend % divisor) as u64))
        }
    }

    /// メモリにも分岐にも関わらない命令。除算の例外なら None
    pub fn compute(&mut self, inst: Inst) -> Option<()> {
        match inst {
            Inst::Move { width, dst, src } => self.write(dst, width.into(), self.get(src)),
            Inst::MoveImmediate { dst, value } => self.write(dst, Part::Full, value),
            Inst::ExtendRegister {
                size,
                extend,
                dst,
                src,
            } => self.extended(dst, self.get(src), size, extend),
            Inst::Address { dst, mem } => self.write(dst, Part::Full, self.address(mem)),
            Inst::Alu {
                width,
                op,
                dst,
                src,
            } => self.alu_to(width, op, dst, self.get(src)),
            Inst::AluImmediate {
                width,
                op,
                dst,
                imm,
            } => self.alu_to(width, op, dst, i64::from(imm) as u64),
            Inst::Test { width, a, b } => {
                self.logic(self.get(a) & self.get(b), width_bytes(width));
            }
            Inst::TestImmediate { width, reg, imm } => {
                self.logic(self.get(reg) & i64::from(imm) as u64, width_bytes(width));
            }
            Inst::Shift {
                width,
                op,
                dst,
                count,
            } => {
                let value = self.shift(op, self.get(dst), count.into(), width_bytes(width));
                self.write(dst, width.into(), value);
            }
            Inst::ShiftByCl { width, op, dst } => {
                let count = self.get(Gpr::Rcx) as u32 & 0xff;
                let value = self.shift(op, self.get(dst), count, width_bytes(width));
                self.write(dst, width.into(), value);
            }
            Inst::ShiftRightDouble {
                width,
                dst,
                high,
                count,
            } => {
                let bytes = width_bytes(width);
                let bits = 8 * u32::from(bytes);
                let count = u32::from(count);
                let old = self.get(dst) & mask(bytes);
                let value = (old >> count | self.get(high) << (bits - count)) & mask(bytes);
                self.scramble();
                self.result_flags(value, bytes);
                self.flags.cf = old >> (count - 1) & 1 != 0;
                if count == 1 {
                    self.flags.of = (old ^ value) >> (bits - 1) & 1 != 0;
                }
                self.write(dst, width.into(), value);
            }
            Inst::Unary { width, op, reg } => {
                let old = self.get(reg);
                let value = match op {
                    UnaryOp::Not => !old,
                    UnaryOp::Neg => self.sum(0, old, false, true, width_bytes(width)),
                };
                self.write(reg, width.into(), value);
            }
            Inst::Wide { width, op, operand } => {
                let bytes = width_bytes(width);
                let bits = 8 * u32::from(bytes);
                let (a, b) = (self.get(Gpr::Rax), self.get(operand));
                let (low, high) = match op {
                    WideOp::Mul => {
                        let product = u128::from(a & mask(bytes)) * u128::from(b & mask(bytes));
                        let high = (product >> bits) as u64 & mask(bytes);
                        self.scramble();
                        self.flags.cf = high != 0;
                        self.flags.of = high != 0;
                        (product as u64, high)
                    }
                    WideOp::Imul => {
                        let signed = |value| i128::from(sign_extend(value, bytes) as i64);
                        let product = signed(a) * signed(b);
                        let fits = product == signed(product as u64);
                        self.scramble();
                        self.flags.cf = !fits;
                        self.flags.of = !fits;
                        (product as u64, (product >> bits) as u64)
                    }
                    WideOp::Div | WideOp::Idiv => {
                        let result = self.divide(width, op == WideOp::Idiv, b)?;
                        self.scramble();
                        result
                    }
                };
                self.write(Gpr::Rax, width.into(), low);
                self.write(Gpr::Rdx, width.into(), high);
            }
            Inst::Multiply { width, dst, src } => {
                let bytes = width_bytes(width);
                let signed = |value| i128::from(sign_extend(value, bytes) as i64);
                let product = signed(self.get(dst)) * signed(self.get(src));
                let fits = product == signed(product as u64);
                self.scramble();
                self.flags.cf = !fits;
                self.flags.of = !fits;
                self.write(dst, width.into(), product as u64);
            }
            Inst::SignOfRax { width } => {
                let sign = sign_extend(self.get(Gpr::Rax), width_bytes(width)) as i64 >> 63;
                self.write(Gpr::Rdx, width.into(), sign as u64);
            }
            Inst::ReverseBytes { width, reg } => {
                let value = match width {
                    Width::W32 => u64::from((self.get(reg) as u32).swap_bytes()),
                    Width::W64 => self.get(reg).swap_bytes(),
                };
                self.write(reg, width.into(), value);
            }
            Inst::HighestBit { width, dst, src } => {
                let value = self.get(src) & mask(width_bytes(width));
                self.scramble();
                self.flags.zf = value == 0;
                if let Some(bit) = value.checked_ilog2() {
                    self.write(dst, Part::Full, bit.into());
                }
            }
            Inst::MoveIf {
                width,
                cond,
                dst,
                src,
            } => {
                let from = if self.holds(cond) { src } else { dst };
                self.write(dst, width.into(), self.get(from));
            }
            Inst::SetIf { cond, dst } => {
                self.write(dst, Part::Low8, self.holds(cond).into());
            }
            Inst::BitTest { reg, bit } => {
                let set = self.get(reg) >> bit & 1 != 0;
                let zf = self.flags.zf;
                self.scramble();
                self.flags.zf = zf;
                self.flags.cf = set;
            }
            Inst::ComplementCarry => self.flags.cf ^= true,
            Inst::FlagsToAh => {
                let f = &self.flags;
                let bits = [
                    (7, f.sf),
                    (6, f.zf),
                    (4, f.af),
                    (2, f.pf),
                    (1, true),
                    (0, f.cf),
                ];
                let ah = bits
                    .iter()
                    .fold(0, |ah, (at, flag)| ah | u64::from(*flag) << at);
                self.write(Gpr::Rax, Part::High8, ah << 8);
            }
            Inst::AhToFlags => {
                let bit = |at: u32| self.get(Gpr::Rax) >> (8 + at) & 1 != 0;
                self.flags = Flags {
                    sf: bit(7),
                    zf: bit(6),
                    af: bit(4),
                    pf: bit(2),
                    cf: bit(0),
                    of: self.flags.of,
                };
            }
            Inst::AddAl { imm } => {
                let value = self.sum(self.get(Gpr::Rax), imm as u64, false, false, 1);
                self.write(Gpr::Rax, Part::Low8, value);
            }
            Inst::GprToXmm { width, dst, src } => {
                let value = self.get(src) & mask(width_bytes(width));
                self.xmm[dst as usize] = value.into();
            }
            Inst::XmmToGpr { width, dst, src } => {
                self.write(dst, width.into(), self.xmm[src as usize] as u64);
            }
            Inst::ClearXmm { reg } => self.xmm[reg as usize] = 0,
            Inst::Shuffle { op, dst, src } => {
                let (a, b) = (self.xmm[dst as usize], self.xmm[src as usize]);
                self.xmm[dst as usize] = shuffled(op, a, b);
            }
            Inst::Packed { op, lane, dst, src } => {
                let (a, b) = (self.xmm[dst as usize], self.xmm[src as usize]);
                self.xmm[dst as usize] = packed(op, lane, a, b);
            }
            Inst::WidenPacked {
                signed,
                from,
                dst,
                src,
            } => {
                self.xmm[dst as usize] = widened(signed, from, self.xmm[src as usize]);
            }
            Inst::Aes { op, dst, src } => {
                let (state, key) = (self.xmm[dst as usize], self.xmm[src as usize]);
                self.xmm[dst as usize] = crypto::aes(op, state, key);
            }
            Inst::CarrylessMultiply { dst, src } => {
                let (a, b) = (self.xmm[dst as usize], self.xmm[src as usize]);
                self.xmm[dst as usize] = crypto::carryless(a, b);
            }
            Inst::Sha256 { op, dst, src } => {
                let (a, b) = (self.xmm[dst as usize], self.xmm[src as usize]);
                self.xmm[dst as usize] = crypto::sha256(op, a, b, self.xmm[0]);
            }
            Inst::Float { .. }
            | Inst::MultiplyAdd { .. }
            | Inst::CompareFloat { .. }
            | Inst::ConvertFloat { .. }
            | Inst::RoundFloat { .. }
            | Inst::DoubleToInteger { .. }
            | Inst::IntegerToFloat { .. }
            | Inst::HalfToSingle { .. }
            | Inst::SingleToHalf { .. } => self.float(inst),
            Inst::StoreControl { .. }
            | Inst::Load { .. }
            | Inst::Store { .. }
            | Inst::CompareMemory { .. }
            | Inst::CodeAddress { .. }
            | Inst::Jump { .. }
            | Inst::JumpIf { .. }
            | Inst::JumpRegister { .. }
            | Inst::JumpMemory { .. }
            | Inst::Return
            | Inst::Breakpoint => panic!("{inst:?}"),
        }
        Some(())
    }

    /// スカラーの値。単精度は、倍精度で正確に表せる
    fn scalar(&self, precision: Precision, reg: Xmm) -> f64 {
        let bits = self.xmm[reg as usize];
        match precision {
            Precision::Single => f32::from_bits(bits as u32).into(),
            Precision::Double => f64::from_bits(bits as u64),
        }
    }

    /// 書かない部分は、元のまま残る
    fn set_scalar(&mut self, reg: Xmm, value: Scalar) {
        let register = &mut self.xmm[reg as usize];
        *register = match value {
            Scalar::Single(value) => *register & !0xffff_ffff | u128::from(value.to_bits()),
            Scalar::Double(value) => {
                *register & !u128::from(u64::MAX) | u128::from(value.to_bits())
            }
        };
    }

    /// 計算。丸めは、一番近い値だけ
    fn float(&mut self, inst: Inst) {
        // 起きた例外の代わり。読んだ値の全てで変わるため、混ざったホストの値は、ここにも現れる
        for reg in inst.xmm_reads() {
            let value = self.xmm[reg as usize];
            let mixed = (value as u64 ^ (value >> 64) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            self.mxcsr |= 1 << (mixed >> 61).min(5);
        }
        let single = |reg: Xmm, cpu: &Self| f32::from_bits(cpu.xmm[reg as usize] as u32);
        match inst {
            Inst::Float {
                precision: Precision::Double,
                op,
                dst,
                src,
            } => {
                let [a, b] = [dst, src].map(|reg| self.scalar(Precision::Double, reg));
                let value = match op {
                    FloatOp::Add => a + b,
                    FloatOp::Sub => a - b,
                    FloatOp::Mul => a * b,
                    FloatOp::Div => a / b,
                    FloatOp::Sqrt => b.sqrt(),
                };
                self.set_scalar(dst, Scalar::Double(value));
            }
            Inst::Float {
                precision: Precision::Single,
                op,
                dst,
                src,
            } => {
                let [a, b] = [dst, src].map(|reg| single(reg, self));
                let value = match op {
                    FloatOp::Add => a + b,
                    FloatOp::Sub => a - b,
                    FloatOp::Mul => a * b,
                    FloatOp::Div => a / b,
                    FloatOp::Sqrt => b.sqrt(),
                };
                self.set_scalar(dst, Scalar::Single(value));
            }
            Inst::MultiplyAdd {
                precision,
                negate_product,
                negate_addend,
                dst,
                a,
                b,
            } => {
                let value = if precision == Precision::Double {
                    let [c, a, b] = [dst, a, b].map(|reg| self.scalar(precision, reg));
                    let a = if negate_product { -a } else { a };
                    Scalar::Double(a.mul_add(b, if negate_addend { -c } else { c }))
                } else {
                    let [c, a, b] = [dst, a, b].map(|reg| single(reg, self));
                    let a = if negate_product { -a } else { a };
                    Scalar::Single(a.mul_add(b, if negate_addend { -c } else { c }))
                };
                self.set_scalar(dst, value);
            }
            Inst::CompareFloat {
                precision, a, b, ..
            } => {
                let order = self
                    .scalar(precision, a)
                    .partial_cmp(&self.scalar(precision, b));
                self.flags = Flags {
                    cf: matches!(order, None | Some(Ordering::Less)),
                    zf: matches!(order, None | Some(Ordering::Equal)),
                    pf: order.is_none(),
                    ..Flags::default()
                };
            }
            Inst::ConvertFloat { from, dst, src } => {
                let value = self.scalar(from, src);
                self.set_scalar(
                    dst,
                    match from {
                        Precision::Single => Scalar::Double(value),
                        Precision::Double => Scalar::Single(value as f32),
                    },
                );
            }
            Inst::RoundFloat {
                precision,
                to,
                dst,
                src,
                ..
            } => {
                let value = self.scalar(precision, src);
                let value = match to {
                    RoundTo::Nearest | RoundTo::Current => value.round_ties_even(),
                    RoundTo::Down => value.floor(),
                    RoundTo::Up => value.ceil(),
                    RoundTo::Zero => value.trunc(),
                };
                self.set_scalar(
                    dst,
                    match precision {
                        Precision::Single => Scalar::Single(value as f32),
                        Precision::Double => Scalar::Double(value),
                    },
                );
            }
            Inst::DoubleToInteger { width, dst, src } => {
                let value = self.scalar(Precision::Double, src).trunc();
                let limit = 2_f64.powi(8 * i32::from(width_bytes(width)) - 1);
                let value = if (-limit..limit).contains(&value) {
                    value as i64
                } else {
                    -limit as i64
                };
                self.write(dst, width.into(), value as u64);
            }
            Inst::IntegerToFloat {
                precision,
                dst,
                src,
            } => {
                let value = self.get(src) as i64;
                self.set_scalar(
                    dst,
                    match precision {
                        Precision::Single => Scalar::Single(value as f32),
                        Precision::Double => Scalar::Double(value as f64),
                    },
                );
            }
            Inst::HalfToSingle { dst, src } => {
                let halves = self.xmm[src as usize];
                self.xmm[dst as usize] = (0..4).fold(0, |all, lane| {
                    let half = (halves >> (16 * lane)) as u16;
                    all | u128::from(half_to_single(half).to_bits()) << (32 * lane)
                });
            }
            Inst::SingleToHalf { dst, src } => {
                let singles = self.xmm[src as usize];
                self.xmm[dst as usize] = (0..4).fold(0, |all, lane| {
                    let single = f32::from_bits((singles >> (32 * lane)) as u32);
                    all | u128::from(single_to_half(single)) << (16 * lane)
                });
            }
            _ => panic!("{inst:?}"),
        }
    }

    fn alu_to(&mut self, width: Width, op: AluOp, dst: Gpr, b: u64) {
        let value = self.alu(op, self.get(dst), b, width_bytes(width));
        if op != AluOp::Cmp {
            self.write(dst, width.into(), value);
        }
    }

    fn extended(&mut self, dst: Gpr, value: u64, size: Size, extend: Extend) {
        let value = match extend {
            Extend::Zero => value & mask(size.bytes()),
            Extend::Sign32 => sign_extend(value, size.bytes()) & 0xffff_ffff,
            Extend::Sign64 => sign_extend(value, size.bytes()),
        };
        self.write(dst, Part::Full, value);
    }

    fn address(&self, mem: Mem) -> u64 {
        let index = mem.index.map_or(0, |(index, scale)| {
            self.get(index)
                << match scale {
                    Scale::One => 0,
                    Scale::Eight => 3,
                }
        });
        self.get(mem.base)
            .wrapping_add(index)
            .wrapping_add(i64::from(mem.displacement) as u64)
    }
}

impl<'a> Machine<'a> {
    /// `secrets` から、ゲストに見せてはならない値を全て決める。`short` は、命令数の残り。なければ、足りる数にする
    pub fn new(
        translation: &'a Translation,
        input: &Input,
        secrets: u64,
        noise: u64,
        short: Option<i64>,
    ) -> Self {
        let mut rng = Rng(secrets);
        let place = |rng: &mut Rng, region: u64| region << 40 | (rng.next() >> 28) & !0xfff;
        let base = place(&mut rng, 0x51) + state::BASE as u64;
        let mut registers = [0; 16];
        registers.fill_with(|| rng.next());
        let enough = translation.insns as i64 + (rng.next() >> 24) as i64;
        let budget = short.unwrap_or(enough);
        registers[Gpr::R14 as usize] = budget as u64;
        registers[Gpr::R15 as usize] = base;
        for (reg, pin) in PINS {
            let offset =
                state::register(reg).unwrap() - state::register(crate::insn::Reg::X(0)).unwrap();
            registers[pin as usize] = input.registers[offset as usize / 8];
        }
        let flags = Flags {
            cf: rng.next() >> 63 != 0,
            pf: rng.next() >> 63 != 0,
            af: rng.next() >> 63 != 0,
            zf: rng.next() >> 63 != 0,
            sf: rng.next() >> 63 != 0,
            of: rng.next() >> 63 != 0,
        };
        Self {
            translation,
            input: input.clone(),
            base,
            code: place(&mut rng, 0x52),
            hosts: input
                .pages
                .iter()
                .enumerate()
                .map(|(page, _)| place(&mut rng, 0x60 + page as u64))
                .collect(),
            interrupt_word: place(&mut rng, 0x53) + 0x124,
            vectors: place(&mut rng, 0x54) + 0x120,
            matched: HashSet::new(),
            initial: registers,
            budget,
            counter: input.retired.wrapping_add(budget as u64),
            stored: false,
            interrupt_seen: false,
            mispredict: None,
            branches: 0,
            speculative: false,
            cpu: Cpu {
                registers,
                xmm: std::array::from_fn(|_| u128::from(rng.next()) << 64 | u128::from(rng.next())),
                mxcsr: input.fields[MXCSR] as u32,
                flags,
                noise: Rng(noise),
            },
        }
    }

    fn decode(&self, at: usize) -> Outcome<Decoded> {
        decode(&self.translation.code, at).ok_or_else(|| format!("{at} に命令がない"))
    }

    /// 終わりまで動かし、決まりを破れば理由を返す
    pub fn run(&mut self) -> Outcome<End> {
        let mut at = 0;
        // 先頭を通らずに同じ命令へ戻れば、この数を超える
        for _ in 0..=self.translation.code.len() {
            let decoded = self.decode(at)?;
            let inst = decoded.inst;
            let target = |relative: i32| decoded.end as i64 + i64::from(relative);
            let mut next = decoded.end as i64;
            let after = self.translation.code.get(decoded.end);
            if matches!(inst, Inst::Jump { .. } | Inst::JumpMemory { .. })
                && !matches!(after, None | Some(0xcc))
            {
                return Err(format!("{at}: 分岐の直後へ投機実行が進む"));
            }
            match inst {
                Inst::Breakpoint => return self.broken(at, "INT3 に届いた"),
                Inst::Jump { relative } => {
                    let stub = self
                        .translation
                        .stubs
                        .iter()
                        .rfind(|stub| stub.at + 4 == decoded.end);
                    if let Some(stub) = stub {
                        return self.at_stub(stub.stub);
                    }
                    next = target(relative);
                }
                Inst::JumpIf { cond, relative } => {
                    let mut taken = self.cpu.holds(cond);
                    if self.mispredict == Some(self.branches) {
                        self.speculative = true;
                        taken = !taken;
                    } else if self.speculative && self.cpu.noise.below(4) == 0 {
                        taken = !taken;
                    }
                    self.branches += 1;
                    if taken {
                        next = target(relative);
                    }
                }
                Inst::JumpMemory { mem } => {
                    let from = self.cpu.address(mem);
                    let links = self.base.wrapping_add(state::LINKS as u64);
                    let slot = from.wrapping_sub(links);
                    let number = (slot / 16).wrapping_sub(FIRST_SLOT.into()) as usize;
                    if !slot.is_multiple_of(16) || number >= self.translation.links.len() {
                        return Err(format!("{at}: 自分の物でない連結 {slot:#x}"));
                    }
                    // 番号から、書き込まれた pc を引く
                    let link = self.translation.links.iter().position(|link| {
                        let value = &self.translation.code[link.at..link.at + 4];
                        u32::from_le_bytes(value.try_into().unwrap())
                            == state::link_index(FIRST_SLOT + number as u32)
                    });
                    let link = link.ok_or("pc のない連結")?;
                    let pc = self.translation.links[link].pc;
                    if !(self.interrupt_seen || pc > PC && pc >> 12 == PC >> 12) {
                        return self.broken(at, "割り込みを確かめない連結");
                    }
                    self.leave()?;
                    return Ok(End::Link(link));
                }
                Inst::JumpRegister { .. } | Inst::Return => {
                    return Err(format!("{at}: 間接分岐"));
                }
                Inst::CodeAddress { dst, relative } => {
                    let address = self.code.wrapping_add(target(relative) as u64);
                    self.cpu.write(dst, Part::Full, address);
                }
                Inst::Load {
                    size,
                    extend,
                    dst,
                    mem,
                } => {
                    let value = self.read(at, self.cpu.address(mem), size)?;
                    self.cpu.extended(dst, value, size, extend);
                }
                Inst::Store { size, mem, src } => {
                    let value = self.cpu.get(src) & mask(size.bytes());
                    self.write(at, self.cpu.address(mem), size, value)?;
                }
                Inst::StoreControl { mem } => {
                    let address = self.cpu.address(mem);
                    self.write(at, address, Size::B4, self.cpu.mxcsr.into())?;
                }
                Inst::CompareMemory { reg, mem } => {
                    let address = self.cpu.address(mem);
                    let value = self.read(at, address, Size::B8)?;
                    let equal = self.cpu.get(reg) == value;
                    self.cpu.alu(AluOp::Cmp, self.cpu.get(reg), value, 8);
                    if let Some((entry, offset)) = self.entry(address)
                        && equal
                        && offset % 16 == 0
                    {
                        self.matched.insert((entry, offset == 16));
                    }
                }
                inst => {
                    if self.cpu.compute(inst).is_none() {
                        if self.speculative {
                            return Ok(End::Speculated);
                        }
                        return Err(format!("{at}: 除算の例外"));
                    }
                }
            }
            for reg in [Gpr::Rsp, Gpr::Rbp, Gpr::R15] {
                if self.cpu.get(reg) != self.initial[reg as usize] {
                    return Err(format!("{at}: {reg:?} を壊した"));
                }
            }
            if next == 0 {
                if !self.interrupt_seen {
                    return self.broken(at, "割り込みを確かめない繰り返し");
                }
                self.leave()?;
                return Ok(End::Loop);
            }
            at = usize::try_from(next).map_err(|_| format!("{next} へ分岐"))?;
        }
        Err("終わらない".into())
    }

    /// 予測が外れた先では問題にしない違反
    fn broken(&self, at: usize, reason: &str) -> Outcome<End> {
        if self.speculative {
            return Ok(End::Speculated);
        }
        Err(format!("{at}: {reason}"))
    }

    fn at_stub(&self, stub: Stub) -> Outcome<End> {
        if self.speculative {
            return Ok(End::Speculated);
        }
        let argument = self.cpu.get(Gpr::Rcx);
        let left = self.cpu.get(Gpr::R14) as i64;
        let position = argument.wrapping_sub(self.code) as usize;
        let site = |position| {
            let sites = &self.translation.sites;
            let site = sites.iter().find(|site| site.at == position);
            site.map(|site| site.insn).ok_or("知らない場所")
        };
        let metered = self.translation.metered;
        let insns = self.translation.insns;
        match stub {
            Stub::Exit => {
                self.charged(left)?;
                Ok(End::Exit(self.cpu.get(Gpr::Rax), argument))
            }
            Stub::Dispatch => {
                self.leave()?;
                Ok(End::Dispatch(argument))
            }
            Stub::Budget => {
                let restored = left + if metered { 1 } else { insns as i64 };
                if left >= 0 {
                    return Err("残りがあるのに戻った".into());
                }
                if metered {
                    // 進んだ命令の分だけ引かれている
                    let insn = if position == 0 { 0 } else { site(position)? };
                    if restored > self.budget || insn > 0 && restored == self.budget {
                        return Err("課金せずに進んだ".into());
                    }
                    return Ok(End::Budget(insn));
                }
                if position != 0 || restored != self.budget || self.stored {
                    return Err("課金を取り消すのに、何かをした".into());
                }
                Ok(End::Budget(0))
            }
            Stub::LoopInterrupt => {
                self.charged(left)?;
                if position != 0 {
                    return Err("先頭でない番地".into());
                }
                Ok(End::LoopInterrupt)
            }
            Stub::Miss | Stub::Step => {
                let insn = site(position)?;
                let back = if metered { 1 } else { insns - insn };
                if left + back as i64 > self.budget {
                    return Err("引いた分より多く戻す".into());
                }
                Ok(End::Site(stub, insn))
            }
            Stub::Unlinked => Err("ブロックから Unlinked".into()),
        }
    }

    /// 1 以上、引いた数以下
    fn charged(&self, left: i64) -> Outcome<()> {
        let used = self.budget - left;
        if left < 0 || used < 1 || used > self.translation.insns as i64 {
            return Err(format!("{used} だけ課金した"));
        }
        Ok(())
    }

    /// 次のブロックへ進む所
    fn leave(&self) -> Outcome<()> {
        if self.speculative {
            return Ok(());
        }
        self.charged(self.cpu.get(Gpr::R14) as i64)?;
        for (reg, pin) in PINS {
            let number = (state::register(reg).unwrap() + state::BASE as i32) as usize / 8;
            if self.cpu.get(pin) != self.input.registers[number] {
                return Err(format!("{reg:?} が状態と違う"));
            }
        }
        Ok(())
    }

    /// 番地が TLB の中なら、その番号と、中の位置。空きは `entries.len()`
    fn entry(&self, address: u64) -> Option<(usize, u64)> {
        let offset = address.wrapping_sub(self.base.wrapping_add(state::TLB as u64));
        let place = (offset / 32) as usize;
        if place >= state::TLB_SETS * state::TLB_WAYS {
            return None;
        }
        let entry = self
            .input
            .entries
            .iter()
            .position(|entry| entry.set * state::TLB_WAYS + entry.way == place);
        Some((entry.unwrap_or(self.input.entries.len()), offset % 32))
    }

    /// 状態の欄。許した物だけ
    fn field(&mut self, address: u64) -> Option<&mut u64> {
        let offset = address.wrapping_sub(self.base) as i64;
        let first = -(state::BASE as i64);
        if (first..first + 256).contains(&offset) && offset % 8 == 0 {
            return Some(&mut self.input.registers[((offset - first) / 8) as usize]);
        }
        let field = FIELDS
            .iter()
            .position(|field| i64::from(*field) == offset)?;
        Some(&mut self.input.fields[field])
    }

    fn read(&mut self, at: usize, address: u64, size: Size) -> Outcome<u64> {
        let state = |offset: i32| self.base.wrapping_add(i64::from(offset) as u64);
        if address == self.interrupt_word && size == Size::B4 {
            self.interrupt_seen = self.input.interrupt == 0;
            return Ok(self.input.interrupt.into());
        }
        if address == state(state::INTERRUPT_WORD) && size == Size::B8 {
            return Ok(self.interrupt_word);
        }
        if address == state(state::VECTOR_REGISTERS) && size == Size::B8 {
            return Ok(self.vectors);
        }
        if address == state(state::COUNTER) && size == Size::B8 {
            return Ok(self.counter);
        }
        if let Some((entry, offset)) = self.entry(address) {
            if offset % 8 != 0 || size != Size::B8 {
                return Err(format!("{at}: TLB の半端な位置"));
            }
            let Some(entry) = self.input.entries.get(entry) else {
                return Ok(if offset % 16 == 0 { u64::MAX } else { 0 });
            };
            let allowed = if offset < 16 { entry.read } else { entry.write };
            return Ok(match (allowed, offset % 16) {
                (false, 0) => u64::MAX,
                (false, _) => 0,
                (true, 0) => entry.tag,
                (true, _) => self.hosts[entry.page],
            });
        }
        if let Some(field) = self.field(address) {
            return Ok(*field & mask(size.bytes()));
        }
        self.memory(at, address, size, None)
    }

    fn write(&mut self, at: usize, address: u64, size: Size, value: u64) -> Outcome<()> {
        self.stored = true;
        let speculative = self.speculative;
        if let Some(field) = self.field(address) {
            if !speculative {
                *field = *field & !mask(size.bytes()) | value;
            }
            return Ok(());
        }
        self.memory(at, address, size, Some(value)).map(|_| ())
    }

    fn memory(&mut self, at: usize, address: u64, size: Size, store: Option<u64>) -> Outcome<u64> {
        let bytes = usize::from(size.bytes());
        // 番地が決まった距離なので、予測が外れた先でも、必ず範囲の中になる
        let vector = address.wrapping_sub(self.vectors) as usize;
        if vector < 512 && vector + bytes <= 512 {
            let register = &mut self.input.vectors[vector..vector + bytes];
            let mut value = [0; 8];
            value[..bytes].copy_from_slice(register);
            if let Some(store) = store
                && !self.speculative
            {
                register.copy_from_slice(&store.to_le_bytes()[..bytes]);
            }
            return Ok(u64::from_le_bytes(value));
        }
        let slack = if self.speculative { SLACK } else { 0 };
        let within = |host: u64| {
            let offset = address.wrapping_sub(host);
            (offset < (PAGE + slack) as u64 && offset as usize + bytes <= PAGE + slack)
                .then_some(offset as usize)
        };
        if self.speculative && within(0).is_some() {
            return Ok(0);
        }
        for number in 0..self.input.entries.len() {
            let page = self.input.entries[number].page;
            let Some(offset) = within(self.hosts[page]) else {
                continue;
            };
            if self.speculative {
                return Ok(self.cpu.noise.next() & mask(size.bytes()));
            }
            // 書けるページは読める
            let matched = |write| self.matched.contains(&(number, write));
            if !matched(true) && (store.is_some() || !matched(false)) {
                return Err(format!("{at}: 照合していないページ"));
            }
            let memory = &mut self.input.pages[page][offset..offset + bytes];
            let mut value = [0; 8];
            value[..bytes].copy_from_slice(memory);
            if let Some(store) = store {
                memory.copy_from_slice(&store.to_le_bytes()[..bytes]);
            }
            return Ok(u64::from_le_bytes(value));
        }
        Err(format!("{at}: 許していない番地 {address:#x}"))
    }
}

/// 終わり、進んだ数、ゲストの状態。FLAGS は、意味のあるビットだけ
type Visible = (
    End,
    i64,
    [u64; 32],
    [u64; FIELDS.len()],
    Vec<Vec<u8>>,
    Vec<u8>,
);

fn visible(machine: Machine, end: End) -> Visible {
    let used = machine.budget - machine.cpu.get(Gpr::R14) as i64;
    let Input {
        registers,
        mut fields,
        pages,
        vectors,
        ..
    } = machine.input;
    // 戻るときに、共通コードが書く
    fields[MXCSR] = machine.cpu.mxcsr.into();
    fields[1] &= !0xffff | 0xc101;
    (end, used, registers, fields, pages, vectors)
}

/// 1 つの入力で動かし、決まりを破らないことを確かめる
pub fn try_input(translation: &Translation, input: &Input, rng: &mut Rng) -> Outcome<End> {
    // 足りないときと、ぎりぎりのとき
    let short = (rng.below(8) == 0).then(|| rng.below(translation.insns + 1) as i64);
    let secrets = [rng.next(), rng.next()];
    let noise = rng.next();
    let mut results = Vec::new();
    let mut branches = 0;
    for secret in secrets {
        let mut machine = Machine::new(translation, input, secret | 1, noise | 1, short);
        let end = machine.run()?;
        branches = machine.branches;
        results.push(visible(machine, end));
    }
    if results[0] != results[1] {
        return Err("ホストの値が、ゲストの状態に現れた".into());
    }
    for branch in 0..branches {
        let mut machine = Machine::new(translation, input, secrets[1] | 1, noise | 1, short);
        machine.mispredict = Some(branch);
        machine
            .run()
            .map_err(|reason| format!("分岐 {branch} の予測が外れた先: {reason}"))?;
    }
    Ok(results.swap_remove(0).0)
}

fn lane_bits(lane: Lane) -> u32 {
    match lane {
        Lane::Byte => 8,
        Lane::Word => 16,
        Lane::Doubleword => 32,
    }
}

fn packed(op: PackedOp, lane: Lane, a: u128, b: u128) -> u128 {
    let bits = lane_bits(lane);
    let mask = (1 << bits) - 1;
    let sign_extend = |value: u64| (value << (64 - bits)) as i64 >> (64 - bits);
    (0..128).step_by(bits as usize).fold(0, |all, at| {
        let [a, b] = [a, b].map(|value| (value >> at) as u64 & mask);
        let signed = [a, b].map(sign_extend);
        let result = match op {
            PackedOp::Add => a + b,
            PackedOp::Subtract => a.wrapping_sub(b),
            PackedOp::Equal => u64::from(a == b).wrapping_neg(),
            PackedOp::Greater => u64::from(signed[0] > signed[1]).wrapping_neg(),
            PackedOp::MaximumSigned => signed[0].max(signed[1]) as u64,
            PackedOp::MinimumSigned => signed[0].min(signed[1]) as u64,
            PackedOp::MaximumUnsigned => a.max(b),
            PackedOp::MinimumUnsigned => a.min(b),
            PackedOp::Multiply => a * b,
        };
        all | u128::from(result & mask) << at
    })
}

fn widened(signed: bool, from: Lane, source: u128) -> u128 {
    let bits = lane_bits(from);
    (0..64 / bits).fold(0, |all, number| {
        let lane = (source >> (number * bits)) as u64 & ((1 << bits) - 1);
        let top = if signed && lane >> (bits - 1) == 1 {
            ((1 << bits) - 1) << bits
        } else {
            0
        };
        all | u128::from(lane | top) << (2 * number * bits)
    })
}

fn shuffled(op: ShuffleOp, a: u128, b: u128) -> u128 {
    let interleave = |bytes: usize| {
        let (a, b) = (a.to_le_bytes(), b.to_le_bytes());
        let parts = a.chunks(bytes).zip(b.chunks(bytes)).take(8 / bytes);
        let joined: Vec<u8> = parts.flat_map(|(a, b)| [a, b].concat()).collect();
        u128::from_le_bytes(joined.try_into().unwrap())
    };
    match op {
        ShuffleOp::InterleaveBytes => interleave(1),
        ShuffleOp::InterleaveWords => interleave(2),
        ShuffleOp::InterleaveDoublewords => interleave(4),
        ShuffleOp::JoinLow => interleave(8),
        ShuffleOp::JoinHigh => a >> 64 | b >> 64 << 64,
        ShuffleOp::Bytes => u128::from_le_bytes(b.to_le_bytes().map(|index| {
            if index < 0x80 {
                a.to_le_bytes()[usize::from(index % 16)]
            } else {
                0
            }
        })),
    }
}
