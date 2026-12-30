//! ベクトルの移動、並べ替え、論理演算。整数の計算は [`super::arithmetic`] にある。
//!
//! go-linux の `internal/translate` の `x86simd.go` と `x86adv.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 64 ビットずつ、汎用レジスタで計算する。XMM は、要素を細かく並べ替える ZIP、UZP、TBL だけで、その命令の中で全体を
//! 書いてから使う。読むレジスタと書くレジスタは重なりうるため、書いた半分は、その後に読まない。
//!
//! 作業用のレジスタは RAX、RCX、RDX、RSI、RDI、R8、R9 (V0 の番地)。

use super::float::vector as half_of;
use super::*;
use crate::insn::{Element, ElementSource, Extend as GuestExtend, PermuteOp, Vector, VectorLogic};
use Gpr::{R8, R9, Rax, Rcx, Rdi, Rdx, Rsi};
use Xmm::{Xmm0, Xmm1, Xmm2};

impl Processor {
    /// この命令の変換に要る物があるか
    pub fn supports_vector(self, vector: &Vector) -> bool {
        match vector {
            Vector::Permute {
                op: PermuteOp::Unzip,
                size: 0..3,
                ..
            }
            | Vector::Lookup { .. } => self.ssse3,
            Vector::Arithmetic(arithmetic) => self.supports_arithmetic(arithmetic),
            _ => true,
        }
    }
}

/// 変換した物が、ホストのフラグを変えない
pub(super) fn keeps_flags(vector: &Vector) -> bool {
    match vector {
        Vector::Constant { .. }
        | Vector::Scalar { .. }
        | Vector::Insert { .. }
        | Vector::ToGeneral { .. }
        | Vector::Not { .. } => true,
        Vector::Duplicate { size, .. } => *size == 3,
        Vector::Logic { op, rn, rm, .. } => is_copy(*op, *rn, *rm),
        Vector::Permute { op, .. } => *op != PermuteOp::Transpose,
        Vector::ChangeBits { .. }
        | Vector::Reverse { .. }
        | Vector::ReverseBits { .. }
        | Vector::Extract { .. }
        | Vector::Lookup { .. }
        | Vector::Arithmetic(_) => false,
    }
}

/// ORR の別名の MOV
fn is_copy(op: VectorLogic, rn: u8, rm: u8) -> bool {
    op == VectorLogic::Or && rn == rm
}

/// 全ての要素を 1 つ目と同じにする掛け算の数。要素の他の上位が 0 のときに使える
pub(super) fn repeated(size: u8) -> u64 {
    u64::MAX / (u64::MAX >> (64 - (8 << size)))
}

fn bytes(value: u8) -> u64 {
    u64::from(value) * repeated(0)
}

/// 書く半分の数
fn halves(q: bool) -> i32 {
    if q { 2 } else { 1 }
}

fn element(at: Element) -> Mem {
    let offset = i32::from(at.index) << at.size;
    pointed(R9, 16 * i32::from(at.register) + offset)
}

impl Builder {
    pub(super) fn vector(&mut self, vector: Vector) {
        self.asm.load(R9, field(state::VECTOR_REGISTERS));
        match vector {
            Vector::Constant { q, rd, value } => {
                self.asm.set(Rax, value);
                self.fill(q, rd, Rax);
            }
            Vector::ChangeBits {
                q,
                clear,
                rd,
                value,
            } => {
                let (op, value) = if clear {
                    (AluOp::And, !value)
                } else {
                    (AluOp::Or, value)
                };
                self.asm.set(Rcx, value);
                self.each_half(q, rd, |builder, half| {
                    builder.asm.load(Rax, half_of(rd, half));
                    builder.asm.alu(op, Rax, Rcx);
                });
            }
            Vector::Duplicate { q, size, rd, from } => {
                match from {
                    ElementSource::General(rn) => {
                        self.read(Rax, rn);
                        let extend = GuestExtend {
                            signed: false,
                            size,
                        };
                        self.asm.extend(Rax, extend);
                    }
                    ElementSource::Element(from) => self.load_element(from),
                }
                self.repeat(size, Rax);
                self.fill(q, rd, Rax);
            }
            Vector::Scalar { rd, from } => {
                self.load_element(from);
                self.fill(false, rd, Rax);
            }
            Vector::Insert { to, from } => {
                let value = match from {
                    ElementSource::General(rn) => self.held(Rax, rn),
                    ElementSource::Element(from) => {
                        self.load_element(from);
                        Rax
                    }
                };
                self.asm.emit(Inst::Store {
                    size: memory::size_of_log2(to.size),
                    mem: element(to),
                    src: value,
                });
            }
            Vector::ToGeneral {
                signed,
                sf,
                rd,
                from,
            } => {
                let extend = match (signed, sf) {
                    (false, _) => Extend::Zero,
                    (true, false) => Extend::Sign32,
                    (true, true) => Extend::Sign64,
                };
                let result = self.result(Rax, rd);
                self.asm.emit(Inst::Load {
                    size: memory::size_of_log2(from.size),
                    extend,
                    dst: result,
                    mem: element(from),
                });
                self.write(rd, result);
            }
            Vector::Logic { q, op, rd, rn, rm } => {
                self.each_half(q, rd, |builder, half| {
                    builder.asm.load(Rax, half_of(rn, half));
                    if !is_copy(op, rn, rm) {
                        builder.asm.load(Rcx, half_of(rm, half));
                        builder.logic(op, half_of(rd, half));
                    }
                });
            }
            Vector::Not { q, rd, rn } => self.each_half(q, rd, |builder, half| {
                builder.asm.load(Rax, half_of(rn, half));
                builder.asm.unary(Width::W64, UnaryOp::Not, Rax);
            }),
            Vector::Reverse {
                q,
                size,
                container,
                rd,
                rn,
            } => self.each_half(q, rd, |builder, half| {
                builder.asm.load(Rax, half_of(rn, half));
                builder.reverse(size, container);
            }),
            Vector::ReverseBits { q, rd, rn } => self.each_half(q, rd, |builder, half| {
                builder.asm.load(Rax, half_of(rn, half));
                builder.swap_bits(true, 1, bytes(0x55));
                builder.swap_bits(true, 2, bytes(0x33));
                builder.swap_bits(true, 4, bytes(0x0f));
            }),
            Vector::Extract {
                q,
                rd,
                rn,
                rm,
                start,
            } => self.extract(q, rd, (rn, rm), start),
            Vector::Permute {
                q,
                op,
                second,
                size,
                rd,
                rn,
                rm,
            } => {
                let part = i32::from(second);
                match op {
                    // 64 ビットの要素では、どれも同じ
                    _ if size == 3 => {
                        self.asm.load(Rax, half_of(rn, part));
                        self.asm.load(Rcx, half_of(rm, part));
                        self.store_pair(rd, Rax, Rcx);
                    }
                    PermuteOp::Zip => self.zip(q, part, size, (rd, rn, rm)),
                    PermuteOp::Unzip => self.unzip(q, part as u8, size, (rd, rn, rm)),
                    PermuteOp::Transpose => self.transpose(q, second, size, (rd, rn, rm)),
                }
            }
            Vector::Lookup {
                q,
                keep,
                count,
                rd,
                rn,
                rm,
            } => self.lookup(q, keep, count, (rd, rn, rm)),
            Vector::Arithmetic(arithmetic) => self.lane_arithmetic(arithmetic),
        }
    }

    /// `value` の RAX を、`rd` の書く半分ごとに書き、残りを 0 にする
    fn each_half(&mut self, q: bool, rd: u8, value: impl Fn(&mut Self, i32)) {
        for half in 0..halves(q) {
            value(self, half);
            self.asm.store(half_of(rd, half), Rax);
        }
        if !q {
            self.clear_high(rd);
        }
    }

    /// RDX を使い、フラグは変えない
    pub(super) fn clear_high(&mut self, rd: u8) {
        self.asm.set(Rdx, 0);
        self.asm.store(half_of(rd, 1), Rdx);
    }

    /// `src` を `rd` の両方の半分に書く。`q` でなければ、上位は 0 にする
    pub(super) fn fill(&mut self, q: bool, rd: u8, src: Gpr) {
        self.asm.store(half_of(rd, 0), src);
        if q {
            self.asm.store(half_of(rd, 1), src);
        } else {
            self.clear_high(rd);
        }
    }

    fn store_pair(&mut self, rd: u8, low: Gpr, high: Gpr) {
        self.asm.store(half_of(rd, 0), low);
        self.asm.store(half_of(rd, 1), high);
    }

    /// ゼロ拡張した要素を `reg` の全体に並べる。RCX を使う
    pub(super) fn repeat(&mut self, size: u8, reg: Gpr) {
        if size < 3 {
            self.asm.set(Rcx, repeated(size));
            self.asm.emit(Inst::Multiply {
                width: Width::W64,
                dst: reg,
                src: Rcx,
            });
        }
    }

    /// RAX に、ゼロ拡張して読む
    pub(super) fn load_element(&mut self, from: Element) {
        self.asm.emit(Inst::Load {
            size: memory::size_of_log2(from.size),
            extend: Extend::Zero,
            dst: Rax,
            mem: element(from),
        });
    }

    /// RAX = RAX (rn) `op` RCX (rm)。`old` は rd の前の値
    fn logic(&mut self, op: VectorLogic, old: Mem) {
        let asm = &mut self.asm;
        let (combine, invert) = match op {
            VectorLogic::And => (AluOp::And, false),
            VectorLogic::AndNot => (AluOp::And, true),
            VectorLogic::Or => (AluOp::Or, false),
            VectorLogic::OrNot => (AluOp::Or, true),
            VectorLogic::Xor => (AluOp::Xor, false),
            VectorLogic::Select | VectorLogic::InsertTrue | VectorLogic::InsertFalse => {
                asm.load(Rdx, old);
                // base ^ ((base ^ other) & mask) は、mask が 1 のビットだけが other になる
                let (base, other, mask) = match op {
                    VectorLogic::Select => (Rcx, Rax, Rdx),
                    VectorLogic::InsertTrue => (Rdx, Rax, Rcx),
                    _ => (Rax, Rdx, Rcx),
                };
                asm.copy(Rsi, base);
                asm.alu(AluOp::Xor, Rsi, other);
                asm.alu(AluOp::And, Rsi, mask);
                asm.alu(AluOp::Xor, Rsi, base);
                asm.copy(Rax, Rsi);
                return;
            }
        };
        if invert {
            asm.unary(Width::W64, UnaryOp::Not, Rcx);
        }
        asm.alu(combine, Rax, Rcx);
    }

    /// RAX の、`1 << container` バイトごとの要素の順を逆にする
    fn reverse(&mut self, size: u8, container: u8) {
        let bits = 8 << size;
        if container == size + 1 {
            // 隣どうしの入れ替え
            if container == 3 {
                self.asm
                    .shift_by(Width::W64, ShiftOp::RotateLeft, Rax, bits);
            } else {
                self.swap_bits(true, bits, repeated(container) * ((1 << bits) - 1));
            }
            return;
        }
        // 全てのバイトを逆にしてから、入れ替わりすぎた所を戻す
        self.asm.emit(Inst::ReverseBytes {
            width: Width::W64,
            reg: Rax,
        });
        if container == 2 {
            self.asm.shift_by(Width::W64, ShiftOp::RotateLeft, Rax, 32);
        }
        if size == 1 {
            self.swap_bits(true, 8, repeated(1) * 0xff);
        }
    }

    /// EXT。続いた 64 ビットを 2 つずつ並べて、右にずらす
    fn extract(&mut self, q: bool, rd: u8, (rn, rm): (u8, u8), start: u8) {
        let words = if q {
            vec![(rn, 0), (rn, 1), (rm, 0), (rm, 1)]
        } else {
            vec![(rn, 0), (rm, 0)]
        };
        let (first, count) = (usize::from(start / 8), 8 * (start % 8));
        let loaded = [Rax, Rcx, Rdx];
        let used = halves(q) as usize + usize::from(count > 0);
        for (reg, (from, half)) in loaded.into_iter().zip(&words[first..]).take(used) {
            self.asm.load(reg, half_of(*from, *half));
        }
        for half in 0..halves(q) as usize {
            if count > 0 {
                self.asm.emit(Inst::ShiftRightDouble {
                    width: Width::W64,
                    dst: loaded[half],
                    high: loaded[half + 1],
                    count,
                });
            }
        }
        if q {
            self.store_pair(rd, Rax, Rcx);
        } else {
            self.fill(false, rd, Rax);
        }
    }

    pub(super) fn put_xmm(&mut self, dst: Xmm, src: Gpr) {
        self.asm.emit(Inst::GprToXmm {
            width: Width::W64,
            dst,
            src,
        });
    }

    pub(super) fn take_xmm(&mut self, dst: Gpr, src: Xmm) {
        self.asm.emit(Inst::XmmToGpr {
            width: Width::W64,
            dst,
            src,
        });
    }

    pub(super) fn shuffle(&mut self, op: ShuffleOp, dst: Xmm, src: Xmm) {
        self.asm.emit(Inst::Shuffle { op, dst, src });
    }

    /// `low` と `high` の 64 ビットをつないで `dst` に入れる。RAX と `scratch` を使う
    pub(super) fn load_xmm(&mut self, dst: Xmm, scratch: Xmm, low: Mem, high: Mem) {
        self.asm.load(Rax, low);
        self.put_xmm(dst, Rax);
        self.asm.load(Rax, high);
        self.put_xmm(scratch, Rax);
        self.shuffle(ShuffleOp::JoinLow, dst, scratch);
    }

    /// `src` の両方の半分を、`low` と `high` に入れる。`src` は壊れる
    pub(super) fn split_xmm(&mut self, low: Gpr, high: Gpr, src: Xmm) {
        self.take_xmm(low, src);
        self.shuffle(ShuffleOp::JoinHigh, src, src);
        self.take_xmm(high, src);
    }

    /// `part` は、読む半分。`q` でないときは、下位どうしを並べた物の半分になる
    fn zip(&mut self, q: bool, part: i32, size: u8, (rd, rn, rm): (u8, u8, u8)) {
        let half = if q { part } else { 0 };
        self.asm.load(Rax, half_of(rn, half));
        self.put_xmm(Xmm0, Rax);
        self.asm.load(Rax, half_of(rm, half));
        self.put_xmm(Xmm1, Rax);
        let op = match size {
            0 => ShuffleOp::InterleaveBytes,
            1 => ShuffleOp::InterleaveWords,
            _ => ShuffleOp::InterleaveDoublewords,
        };
        self.shuffle(op, Xmm0, Xmm1);
        if q {
            self.split_xmm(Rax, Rcx, Xmm0);
            return self.store_pair(rd, Rax, Rcx);
        }
        if part == 1 {
            self.shuffle(ShuffleOp::JoinHigh, Xmm0, Xmm0);
        }
        self.take_xmm(Rax, Xmm0);
        self.fill(false, rd, Rax);
    }

    fn unzip(&mut self, q: bool, odd: u8, size: u8, (rd, rn, rm): (u8, u8, u8)) {
        // 16 バイトから取り出した要素を、下位の 8 バイトに詰める
        let select = (0..8_u8).fold(0, |all, at| {
            let (number, byte) = (at >> size, at % (1 << size));
            all | u64::from((2 * number + odd) << size | byte) << (8 * at)
        });
        if q {
            self.load_xmm(Xmm0, Xmm2, half_of(rn, 0), half_of(rn, 1));
            self.load_xmm(Xmm1, Xmm2, half_of(rm, 0), half_of(rm, 1));
        } else {
            self.load_xmm(Xmm0, Xmm2, half_of(rn, 0), half_of(rm, 0));
        }
        self.asm.set(Rax, select);
        self.put_xmm(Xmm2, Rax);
        self.shuffle(ShuffleOp::Bytes, Xmm0, Xmm2);
        self.take_xmm(Rax, Xmm0);
        if q {
            self.shuffle(ShuffleOp::Bytes, Xmm1, Xmm2);
            self.take_xmm(Rcx, Xmm1);
            self.store_pair(rd, Rax, Rcx);
        } else {
            self.fill(false, rd, Rax);
        }
    }

    fn transpose(&mut self, q: bool, second: bool, size: u8, (rd, rn, rm): (u8, u8, u8)) {
        let bits = 8 << size;
        let even = repeated(size + 1) * ((1 << bits) - 1);
        self.asm.set(Rdx, even);
        for half in 0..halves(q) {
            self.asm.load(Rax, half_of(rn, half));
            self.asm.load(Rcx, half_of(rm, half));
            if second {
                self.asm
                    .shift_by(Width::W64, ShiftOp::LogicalRight, Rax, bits);
                self.asm
                    .shift_by(Width::W64, ShiftOp::LogicalRight, Rcx, bits);
            }
            self.asm.alu(AluOp::And, Rax, Rdx);
            self.asm.alu(AluOp::And, Rcx, Rdx);
            self.asm.shift_by(Width::W64, ShiftOp::Left, Rcx, bits);
            self.asm.alu(AluOp::Or, Rax, Rcx);
            self.asm.store(half_of(rd, half), Rax);
        }
        if !q {
            self.clear_high(rd);
        }
    }

    /// 表を 1 本ずつ引き、結果を RSI と RDI に集める
    fn lookup(&mut self, q: bool, keep: bool, count: u8, (rd, rn, rm): (u8, u8, u8)) {
        let results = [Rsi, Rdi];
        let selectors = [Xmm0, Xmm1];
        let parts = halves(q) as usize;
        self.asm.set(R8, bytes(0x70));
        for number in 0..count {
            // この表の番号を 0〜15 にする。他の番号は 16 以上になり、ビット 7 を立てて、PSHUFB で 0 にする
            if number > 0 {
                self.asm.set(Rcx, bytes(16 * number));
            }
            for (half, selector) in (0..).zip(selectors).take(parts) {
                self.asm.load(Rax, half_of(rm, half));
                if number > 0 {
                    self.asm.alu(AluOp::Xor, Rax, Rcx);
                }
                self.asm.copy(Rdx, Rax);
                self.asm.alu(AluOp::And, Rdx, R8);
                self.asm.alu(AluOp::Add, Rdx, R8);
                self.asm.alu(AluOp::Or, Rax, Rdx);
                self.put_xmm(selector, Rax);
            }
            if q {
                self.shuffle(ShuffleOp::JoinLow, Xmm0, Xmm1);
            }
            let table = (rn + number) % 32;
            self.load_xmm(Xmm1, Xmm2, half_of(table, 0), half_of(table, 1));
            self.shuffle(ShuffleOp::Bytes, Xmm1, Xmm0);
            for (half, result) in results.into_iter().enumerate().take(parts) {
                if half == 1 {
                    self.shuffle(ShuffleOp::JoinHigh, Xmm1, Xmm1);
                }
                if number == 0 {
                    self.take_xmm(result, Xmm1);
                } else {
                    self.take_xmm(Rax, Xmm1);
                    self.asm.alu(AluOp::Or, result, Rax);
                }
            }
        }
        for (half, result) in (0..).zip(results).take(parts) {
            if keep {
                self.keep_outside(count, half_of(rm, half), half_of(rd, half), result);
            }
            self.asm.store(half_of(rd, half), result);
        }
        if !q {
            self.clear_high(rd);
        }
    }

    /// 番号が `count` 本の表の外にあるバイトを、`old` のバイトにする
    fn keep_outside(&mut self, count: u8, index: Mem, old: Mem, result: Gpr) {
        let asm = &mut self.asm;
        asm.load(Rax, index);
        // ビット 7 は、番号が 16 × count 以上なら 1 になる
        asm.set(Rcx, bytes(0x7f));
        asm.copy(Rdx, Rax);
        asm.alu(AluOp::And, Rdx, Rcx);
        asm.set(Rcx, bytes(0x80 - 16 * count));
        asm.alu(AluOp::Add, Rdx, Rcx);
        asm.alu(AluOp::Or, Rax, Rdx);
        // その 1 ビットを、バイトの全体に広げる
        asm.shift_by(Width::W64, ShiftOp::LogicalRight, Rax, 7);
        asm.set(Rcx, bytes(1));
        asm.alu(AluOp::And, Rax, Rcx);
        asm.copy(Rdx, Rax);
        asm.shift_by(Width::W64, ShiftOp::Left, Rax, 8);
        asm.alu(AluOp::Sub, Rax, Rdx);
        asm.load(Rdx, old);
        asm.alu(AluOp::And, Rax, Rdx);
        asm.alu(AluOp::Or, result, Rax);
    }
}
