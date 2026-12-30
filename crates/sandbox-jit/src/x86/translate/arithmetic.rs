//! ベクトルの整数の計算。
//!
//! go-linux の `internal/translate` の `x86adv.go` と `x86advgen.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 結果の 64 ビット (半分) ずつ、RAX に作る。1 つ目は RSI に取っておき、全部できてから書くため、書き込み先が元と
//! 重なってもよい。要素が 8 バイトなら汎用レジスタで、小さければ、XMM の下位 64 ビットか、要素をまたぐ桁上がりが
//! 起きない形の 64 ビットの計算でまとめて計算する。広げる演算と狭める演算では、狭い方の 32 ビットずつを「一片」と
//! 呼ぶ。
//!
//! スカラーの形では、使わない要素を 0 にして読む。1〜4 バイトの形がある演算はどれも、0 からは 0 ができ、飽和もしない。
//!
//! 作業用のレジスタ:
//!
//! - RAX、RCX: 計算の元。結果は RAX
//! - RDX、RDI、XMM0〜XMM2: 計算の途中。使う物は、それぞれの関数に書く
//! - RSI: 1 つ目の半分
//! - R8: 飽和したら 0 でなくなる
//! - R9: V0 の番地

use super::float::vector as half_of;
use super::vector::repeated;
use super::*;
use crate::insn::{
    AcrossOp, Arithmetic, Element, Extend as GuestExtend, LaneCompare, LaneOp, LaneOperand,
    LaneShift, LaneUnary, Lanes, NarrowOp, PairOp, Part, WidenOp, ZeroCompare,
};
use Gpr::{R8, R9, Rax, Rcx, Rdi, Rdx, Rsi};
use Xmm::{Xmm0, Xmm1, Xmm2};

/// FPSR の QC
const SATURATED: u8 = 27;

/// 要素のビット数
fn bits(size: u8) -> u8 {
    8 << size
}

/// 要素の全てのビット
fn ones(size: u8) -> u64 {
    u64::MAX >> (64 - bits(size))
}

/// 要素の符号のビット
fn sign(size: u8) -> u64 {
    1 << (bits(size) - 1)
}

/// `size` の要素を並べた 64 ビット。`value` の、要素に入らないビットは捨てる
fn splat(size: u8, value: u64) -> u64 {
    (value & ones(size)) * repeated(size)
}

/// `size` の範囲の、一番小さい値と一番大きい値を、もっと広い幅で見た物
fn range(size: u8, signed: bool) -> (u64, u64) {
    if signed {
        (sign(size).wrapping_neg(), sign(size) - 1)
    } else {
        (0, ones(size))
    }
}

/// XMM で計算する要素の大きさ。8 バイトの要素は、汎用レジスタで計算する
fn lane(size: u8) -> Option<Lane> {
    match size {
        0 => Some(Lane::Byte),
        1 => Some(Lane::Word),
        2 => Some(Lane::Doubleword),
        _ => None,
    }
}

fn extend(size: u8, signed: bool) -> GuestExtend {
    GuestExtend { signed, size }
}

impl Processor {
    /// この計算の変換に要る物があるか
    pub(super) fn supports_arithmetic(self, arithmetic: &Arithmetic) -> bool {
        if self.ssse3 && self.sse4_1 {
            return true;
        }
        // どちらかがない CPU はほとんどない。要る命令の表を別に持たず、作ってみて確かめる
        let mut builder = Builder::new(0, 1, false);
        builder.asm.load(R9, field(state::VECTOR_REGISTERS));
        builder.lane_arithmetic(*arithmetic);
        let code = builder.asm.finish();
        let mut at = 0;
        while let Some(decoded) = crate::x86::decode::decode(&code, at) {
            if !self.runs(&decoded.inst) {
                return false;
            }
            at = decoded.end;
        }
        at == code.len()
    }
}

/// 計算の元の 64 ビット
#[derive(Clone, Copy)]
struct Source {
    register: u8,
    lanes: Lanes,
    size: u8,
}

impl Builder {
    pub(super) fn lane_arithmetic(&mut self, arithmetic: Arithmetic) {
        if arithmetic.saturates() {
            self.asm.set(R8, 0);
        }
        match arithmetic {
            Arithmetic::Binary {
                lanes,
                size,
                op:
                    LaneOp::ShiftBy {
                        signed,
                        round,
                        saturate,
                    },
                rd,
                rn,
                rm: LaneOperand::Register(rm),
            } if size >= 2 => {
                let shift = (signed, round, saturate);
                self.shift_elements(lanes, size, shift, (rd, rn, rm));
            }
            Arithmetic::Binary {
                lanes,
                size,
                op,
                rd,
                rn,
                rm,
            } => {
                let source = |register| Source {
                    register,
                    lanes,
                    size,
                };
                self.halves(lanes, rd, |builder, half| match op {
                    LaneOp::DoublingHigh { round } => {
                        builder.pieces(lanes == Lanes::One, |builder, piece| {
                            let part = (lanes, 2 * half + piece);
                            builder.doubling_high(size, round, part, rn, rm);
                        });
                    }
                    LaneOp::ShiftBy {
                        signed,
                        round,
                        saturate,
                    } => {
                        let LaneOperand::Register(rm) = rm else {
                            panic!("要素を指定するシフトはない");
                        };
                        let shift = (signed, round, saturate);
                        builder.shift_small(source(rn), source(rm), half, size, shift);
                    }
                    _ => {
                        match rm {
                            LaneOperand::Register(rm) => builder.half(Rcx, source(rm), half),
                            LaneOperand::Element(at) => {
                                builder.broadcast(at);
                                builder.asm.copy(Rcx, Rax);
                            }
                        }
                        builder.half(Rax, source(rn), half);
                        builder.binary_lanes(size, op, half_of(rd, half));
                    }
                });
            }
            Arithmetic::Pairwise {
                q,
                size,
                op,
                rd,
                rn,
                rm,
            } => self.pairwise(q, size, op, (rd, rn, rm)),
            Arithmetic::Unary {
                lanes,
                size,
                op: op @ (LaneUnary::LeadingSigns | LaneUnary::LeadingZeros),
                rd,
                rn,
            } => {
                self.leading(lanes, size, op == LaneUnary::LeadingSigns, rd, rn);
            }
            Arithmetic::Unary {
                lanes,
                size,
                op,
                rd,
                rn,
            } => self.halves(lanes, rd, |builder, half| {
                let source = |register| Source {
                    register,
                    lanes,
                    size,
                };
                builder.half(Rax, source(rn), half);
                if let LaneUnary::Accumulate { signed } = op {
                    builder.asm.copy(Rcx, Rax);
                    builder.half(Rax, source(rd), half);
                    builder.accumulate_other(size, signed);
                } else {
                    builder.unary_lanes(size, op);
                }
            }),
            Arithmetic::Shift {
                lanes,
                size,
                op,
                amount,
                rd,
                rn,
            } => self.halves(lanes, rd, |builder, half| {
                let source = Source {
                    register: rn,
                    lanes,
                    size,
                };
                builder.half(Rax, source, half);
                builder.shift(size, op, amount, half_of(rd, half));
            }),
            Arithmetic::AddPairs {
                q,
                size,
                signed,
                accumulate,
                rd,
                rn,
            } => {
                let lanes = if q { Lanes::Full } else { Lanes::Half };
                self.halves(lanes, rd, |builder, half| {
                    builder.asm.load(Rax, half_of(rn, half));
                    builder.add_pairs(size, signed);
                    if accumulate {
                        builder.asm.load(Rcx, half_of(rd, half));
                        builder.add_lanes(size + 1);
                    }
                });
            }
            Arithmetic::Across {
                q,
                size,
                op,
                rd,
                rn,
            } => {
                self.across(q, size, op, rn);
                self.fill(false, rd, Rax);
            }
            Arithmetic::Widen {
                source,
                size,
                signed,
                op,
                rd,
                rn,
                rm,
            } => {
                let lanes = if source == Part::One {
                    Lanes::One
                } else {
                    Lanes::Full
                };
                self.halves(lanes, rd, |builder, half| {
                    builder.widened(source, size, signed, op, half, (rn, rm));
                    let old = Source {
                        register: rd,
                        lanes,
                        size: size + 1,
                    };
                    builder.widen(size + 1, op, old, half);
                });
            }
            Arithmetic::WidenShift {
                high,
                size,
                signed,
                amount,
                rd,
                rn,
            } => self.halves(Lanes::Full, rd, |builder, half| {
                let part = if high { Part::High } else { Part::Low };
                builder.piece(Rax, rn, part, size, half);
                builder.widen_piece(size, signed, Rax);
                builder.shift_left(size + 1, amount);
            }),
            Arithmetic::Narrow {
                result,
                size,
                amount,
                round,
                op,
                rd,
                rn,
            } => {
                let lanes = if result == Part::One {
                    Lanes::One
                } else {
                    Lanes::Full
                };
                self.pieces(result == Part::One, |builder, piece| {
                    let source = Source {
                        register: rn,
                        lanes,
                        size: size + 1,
                    };
                    builder.half(Rax, source, piece);
                    builder.narrow(size, amount, round, op);
                });
                self.store_narrow(result == Part::High, rd);
            }
            Arithmetic::NarrowHigh {
                high,
                size,
                sub,
                round,
                rd,
                rn,
                rm,
            } => {
                self.pieces(false, |builder, piece| {
                    builder.asm.load(Rax, half_of(rn, piece));
                    builder.asm.load(Rcx, half_of(rm, piece));
                    if sub {
                        builder.subtract_lanes(size + 1);
                    } else {
                        builder.add_lanes(size + 1);
                    }
                    if round {
                        builder.asm.set(Rcx, splat(size + 1, sign(size)));
                        builder.add_lanes(size + 1);
                    }
                    let asm = &mut builder.asm;
                    asm.shift_by(Width::W64, ShiftOp::LogicalRight, Rax, bits(size));
                    builder.compact(size);
                });
                self.store_narrow(high, rd);
            }
            Arithmetic::Dot {
                q,
                signed,
                rd,
                rn,
                rm,
            } => {
                let lanes = if q { Lanes::Full } else { Lanes::Half };
                self.halves(lanes, rd, |builder, half| {
                    builder.pieces(false, |builder, piece| {
                        builder.dot(signed, 2 * half + piece, (rd, rn), rm);
                    });
                });
            }
        }
        if arithmetic.saturates() {
            self.record_saturation();
        }
    }

    /// 結果の半分ずつを `value` が RAX に作り、全部できたら `rd` に書く。残りの上位は 0 にする
    fn halves(&mut self, lanes: Lanes, rd: u8, value: impl Fn(&mut Self, i32)) {
        value(self, 0);
        if lanes == Lanes::Full {
            self.asm.copy(Rsi, Rax);
            value(self, 1);
            self.asm.store(half_of(rd, 0), Rsi);
            self.asm.store(half_of(rd, 1), Rax);
        } else {
            self.fill(false, rd, Rax);
        }
    }

    /// `value` が RAX の下位に作った 2 つの 32 ビット (上位は 0) を、RAX につなぐ。`one` なら 1 つだけ。
    /// RDI を使うため、`value` は使わない
    fn pieces(&mut self, one: bool, value: impl Fn(&mut Self, i32)) {
        value(self, 0);
        if !one {
            self.asm.copy(Rdi, Rax);
            value(self, 1);
            self.asm.shift_by(Width::W64, ShiftOp::Left, Rax, 32);
            self.asm.alu(AluOp::Or, Rax, Rdi);
        }
    }

    /// 狭めた結果の RAX を書く。上位に書くなら、下位は残る
    fn store_narrow(&mut self, high: bool, rd: u8) {
        if high {
            self.asm.store(half_of(rd, 1), Rax);
        } else {
            self.fill(false, rd, Rax);
        }
    }

    /// R8 が 0 でなければ、FPSR の QC を 1 にする
    fn record_saturation(&mut self) {
        let status = field(state::FP_STATUS);
        self.asm.set(Rax, 0);
        self.asm.emit(Inst::Test {
            width: Width::W64,
            a: R8,
            b: R8,
        });
        self.asm.emit(Inst::SetIf {
            cond: Cond::NotEqual,
            dst: Rax,
        });
        self.asm.shift_by(Width::W64, ShiftOp::Left, Rax, SATURATED);
        self.asm.load(Rcx, status);
        self.asm.alu(AluOp::Or, Rax, Rcx);
        self.asm.store(status, Rax);
    }

    /// 1 つだけ使うときは、残りを 0 にする
    fn half(&mut self, dst: Gpr, source: Source, half: i32) {
        self.asm.emit(Inst::Load {
            size: match source.lanes {
                Lanes::One => memory::size_of_log2(source.size),
                Lanes::Half | Lanes::Full => Size::B8,
            },
            extend: Extend::Zero,
            dst,
            mem: half_of(source.register, half),
        });
    }

    /// 狭い要素の一片を、ゼロ拡張して読む
    fn piece(&mut self, dst: Gpr, register: u8, part: Part, size: u8, piece: i32) {
        let start = 16 * i32::from(register);
        let (size, offset) = match part {
            Part::One => (memory::size_of_log2(size), 0),
            Part::Low => (Size::B4, 4 * piece),
            Part::High => (Size::B4, 8 + 4 * piece),
        };
        self.asm.emit(Inst::Load {
            size,
            extend: Extend::Zero,
            dst,
            mem: pointed(R9, start + offset),
        });
    }

    /// RAX の全ての要素を `at` にする。RCX を使う
    fn broadcast(&mut self, at: Element) {
        self.load_element(at);
        self.repeat(at.size, Rax);
    }

    /// RAX = RAX `op` RCX を XMM で計算する。XMM0 と XMM1 を使う
    fn packed(&mut self, op: PackedOp, lane: Lane) {
        self.put_xmm(Xmm0, Rax);
        self.put_xmm(Xmm1, Rcx);
        self.combine(op, lane, Xmm0, Xmm1);
        self.take_xmm(Rax, Xmm0);
    }

    /// 上位と下位を、どちらも `value` にする。RAX を使う
    fn fill_xmm(&mut self, dst: Xmm, value: u64) {
        self.asm.set(Rax, value);
        self.put_xmm(dst, Rax);
        self.shuffle(ShuffleOp::JoinLow, dst, dst);
    }

    fn combine(&mut self, op: PackedOp, lane: Lane, dst: Xmm, src: Xmm) {
        self.asm.emit(Inst::Packed { op, lane, dst, src });
    }

    // 次の関数は、RAX と RCX の要素どうしを計算し、断りがなければ RAX、XMM0、XMM1 だけを変える

    fn add_lanes(&mut self, size: u8) {
        match lane(size) {
            Some(lane) => self.packed(PackedOp::Add, lane),
            None => self.asm.alu(AluOp::Add, Rax, Rcx),
        }
    }

    fn subtract_lanes(&mut self, size: u8) {
        match lane(size) {
            Some(lane) => self.packed(PackedOp::Subtract, lane),
            None => self.asm.alu(AluOp::Sub, Rax, Rcx),
        }
    }

    fn extreme_lanes(&mut self, size: u8, maximum: bool, signed: bool) {
        if let Some(lane) = lane(size) {
            return self.packed(extreme(maximum, signed), lane);
        }
        self.asm.alu(AluOp::Cmp, Rax, Rcx);
        self.asm.emit(Inst::MoveIf {
            width: Width::W64,
            cond: match (maximum, signed) {
                (true, true) => Cond::Less,
                (true, false) => Cond::Below,
                (false, true) => Cond::Greater,
                (false, false) => Cond::Above,
            },
            dst: Rax,
            src: Rcx,
        });
    }

    /// XMM2 も使う
    fn multiply_lanes(&mut self, size: u8) {
        match lane(size) {
            Some(Lane::Byte) => {
                // 2 バイトに広げて掛け、下位のバイトだけを集める
                for (xmm, reg) in [(Xmm0, Rax), (Xmm1, Rcx)] {
                    self.put_xmm(xmm, reg);
                    self.widen_xmm(Lane::Byte, false, xmm);
                }
                self.combine(PackedOp::Multiply, Lane::Word, Xmm0, Xmm1);
                self.asm.set(Rax, even_bytes(0));
                self.put_xmm(Xmm2, Rax);
                self.shuffle(ShuffleOp::Bytes, Xmm0, Xmm2);
                self.take_xmm(Rax, Xmm0);
            }
            Some(lane) => self.packed(PackedOp::Multiply, lane),
            None => self.asm.emit(Inst::Multiply {
                width: Width::W64,
                dst: Rax,
                src: Rcx,
            }),
        }
    }

    /// 符号なしの比較では、RCX と RDX も使う
    fn compare_lanes(&mut self, size: u8, compare: LaneCompare) {
        if compare == LaneCompare::AnyBit {
            self.asm.alu(AluOp::And, Rax, Rcx);
            self.asm.set(Rcx, 0);
            self.compare_lanes(size, LaneCompare::Equal);
            return self.asm.unary(Width::W64, UnaryOp::Not, Rax);
        }
        let Some(lane) = lane(size) else {
            self.asm.alu(AluOp::Cmp, Rax, Rcx);
            self.asm.set(Rax, 0); // フラグは変わらない
            self.asm.emit(Inst::SetIf {
                cond: match compare {
                    LaneCompare::Equal | LaneCompare::AnyBit => Cond::Equal,
                    LaneCompare::Greater { signed: true } => Cond::Greater,
                    LaneCompare::Greater { signed: false } => Cond::Above,
                    LaneCompare::GreaterOrEqual { signed: true } => Cond::GreaterOrEqual,
                    LaneCompare::GreaterOrEqual { signed: false } => Cond::AboveOrEqual,
                },
                dst: Rax,
            });
            return self.asm.unary(Width::W64, UnaryOp::Neg, Rax);
        };
        if let LaneCompare::Greater { signed: false }
        | LaneCompare::GreaterOrEqual { signed: false } = compare
        {
            // 符号のビットを反転すると、符号付きの大小になる
            self.asm.set(Rdx, splat(size, sign(size)));
            self.asm.alu(AluOp::Xor, Rax, Rdx);
            self.asm.alu(AluOp::Xor, Rcx, Rdx);
        }
        match compare {
            LaneCompare::Equal | LaneCompare::AnyBit => self.packed(PackedOp::Equal, lane),
            LaneCompare::Greater { .. } => self.packed(PackedOp::Greater, lane),
            LaneCompare::GreaterOrEqual { .. } => {
                // rm > rn の逆
                self.put_xmm(Xmm0, Rcx);
                self.put_xmm(Xmm1, Rax);
                self.combine(PackedOp::Greater, lane, Xmm0, Xmm1);
                self.take_xmm(Rax, Xmm0);
                self.asm.unary(Width::W64, UnaryOp::Not, Rax);
            }
        }
    }

    /// `reg` の、符号のビットが 1 の要素は全てのビットを 1 に、違えば 0 にする
    fn fill_signs(&mut self, size: u8, reg: Gpr) {
        let Some(lane) = lane(size) else {
            let sign = ShiftOp::ArithmeticRight;
            return self.asm.shift_by(Width::W64, sign, reg, 63);
        };
        self.asm.emit(Inst::ClearXmm { reg: Xmm0 });
        self.put_xmm(Xmm1, reg);
        self.combine(PackedOp::Greater, lane, Xmm0, Xmm1);
        self.take_xmm(reg, Xmm0);
    }

    /// RAX の要素の絶対値。一番小さい値は、そのまま残る。RCX も使う
    fn absolute_lanes(&mut self, size: u8) {
        self.asm.copy(Rcx, Rax);
        self.fill_signs(size, Rcx);
        self.asm.alu(AluOp::Xor, Rax, Rcx);
        self.subtract_lanes(size);
    }

    /// RCX、RDX と、符号付きなら RDI も使う
    fn saturating_lanes(&mut self, size: u8, sub: bool, signed: bool) {
        let combine = |builder: &mut Self| {
            if sub {
                builder.subtract_lanes(size);
            } else {
                builder.add_lanes(size);
            }
        };
        self.asm.copy(Rdx, Rax);
        if !signed {
            // rm を、あふれない一番大きな値までに抑える
            if !sub {
                self.asm.unary(Width::W64, UnaryOp::Not, Rax);
            }
            self.extreme_lanes(size, false, false);
            self.asm.alu(AluOp::Xor, Rcx, Rax);
            self.asm.alu(AluOp::Or, R8, Rcx);
            self.asm.copy(Rcx, Rax);
            self.asm.copy(Rax, Rdx);
            return combine(self);
        }
        combine(self);
        self.asm.copy(Rdi, Rax);
        // あふれるのは、和では、2 つの符号が同じで結果と違うとき。差では、2 つの符号が違い、rn と結果も違うとき
        self.asm.alu(AluOp::Xor, Rcx, if sub { Rdx } else { Rdi });
        self.asm.alu(AluOp::Xor, Rax, Rdx);
        self.asm.alu(AluOp::And, Rcx, Rax);
        self.fill_signs(size, Rcx);
        self.asm.alu(AluOp::Or, R8, Rcx);
        // あふれた先の端は、rn の符号で決まる
        self.asm.copy(Rax, Rdx);
        self.fill_signs(size, Rax);
        self.asm.set(Rdx, splat(size, sign(size) - 1));
        self.asm.alu(AluOp::Xor, Rax, Rdx);
        self.asm.alu(AluOp::Xor, Rax, Rdi);
        self.asm.alu(AluOp::And, Rax, Rcx);
        self.asm.alu(AluOp::Xor, Rax, Rdi);
    }

    /// SHADD、URHADD など。`invert` なら RCX を反転し、結果の一番上のビットも反転する。RCX、RDX、RDI を使う
    fn halving_lanes(&mut self, size: u8, signed: bool, round: bool, invert: bool) {
        let signs = splat(size, sign(size));
        if signed {
            // 符号のビットを反転して符号なしにする。和の半分では、元に戻すのも同じ反転になる
            self.asm.set(Rdx, signs);
            self.asm.alu(AluOp::Xor, Rax, Rdx);
            self.asm.alu(AluOp::Xor, Rcx, Rdx);
        }
        if invert {
            self.asm.unary(Width::W64, UnaryOp::Not, Rcx);
        }
        // 切り捨てなら (a & b) + ((a ^ b) >> 1)、切り上げなら (a | b) - ((a ^ b) >> 1)。どちらも桁が隣に移らない
        self.asm.copy(Rdi, Rax);
        self.asm.alu(AluOp::Xor, Rax, Rcx);
        self.asm.shift_by(Width::W64, ShiftOp::LogicalRight, Rax, 1);
        self.asm.set(Rdx, splat(size, ones(size) >> 1));
        self.asm.alu(AluOp::And, Rax, Rdx);
        if round {
            self.asm.alu(AluOp::Or, Rdi, Rcx);
            self.asm.alu(AluOp::Sub, Rdi, Rax);
            self.asm.copy(Rax, Rdi);
        } else {
            self.asm.alu(AluOp::And, Rdi, Rcx);
            self.asm.alu(AluOp::Add, Rax, Rdi);
        }
        if signed != invert {
            self.asm.set(Rdx, signs);
            self.asm.alu(AluOp::Xor, Rax, Rdx);
        }
    }

    /// RAX (rn) と RCX (rm) から。`old` は rd の前の値
    fn binary_lanes(&mut self, size: u8, op: LaneOp, old: Mem) {
        match op {
            LaneOp::Add => self.add_lanes(size),
            LaneOp::Subtract => self.subtract_lanes(size),
            LaneOp::Multiply => self.multiply_lanes(size),
            LaneOp::MultiplyAdd | LaneOp::MultiplySubtract => {
                self.multiply_lanes(size);
                self.add_to(size, op == LaneOp::MultiplySubtract, old);
            }
            LaneOp::MultiplyPolynomial => self.multiply_polynomial(0),
            LaneOp::HalvingAdd { signed, round } => {
                self.halving_lanes(size, signed, round, false);
            }
            // a - b = a + !b + 1 - 2^n なので、和の半分の切り上げから 2^(n-1) を引いた物になる
            LaneOp::HalvingSubtract { signed } => {
                self.halving_difference(size, signed);
            }
            LaneOp::SaturatingAdd { signed } => self.saturating_lanes(size, false, signed),
            LaneOp::SaturatingSubtract { signed } => self.saturating_lanes(size, true, signed),
            LaneOp::Compare(compare) => self.compare_lanes(size, compare),
            LaneOp::Maximum { signed } => self.extreme_lanes(size, true, signed),
            LaneOp::Minimum { signed } => self.extreme_lanes(size, false, signed),
            LaneOp::Difference { signed, accumulate } => {
                let lane = lane(size).expect("8 バイトの要素の差はない");
                self.put_xmm(Xmm0, Rax);
                self.put_xmm(Xmm1, Rcx);
                self.put_xmm(Xmm2, Rax);
                self.combine(extreme(true, signed), lane, Xmm0, Xmm1);
                self.combine(extreme(false, signed), lane, Xmm2, Xmm1);
                self.combine(PackedOp::Subtract, lane, Xmm0, Xmm2);
                if accumulate {
                    self.asm.load(Rcx, old);
                    self.put_xmm(Xmm1, Rcx);
                    self.combine(PackedOp::Add, lane, Xmm0, Xmm1);
                }
                self.take_xmm(Rax, Xmm0);
            }
            LaneOp::DoublingHigh { .. } | LaneOp::ShiftBy { .. } => {
                panic!("別に計算する: {op:?}")
            }
        }
    }

    fn halving_difference(&mut self, size: u8, signed: bool) {
        // 2 つの符号のビットを両方反転しても、差は変わらない
        if signed {
            self.asm.set(Rdx, splat(size, sign(size)));
            self.asm.alu(AluOp::Xor, Rax, Rdx);
            self.asm.alu(AluOp::Xor, Rcx, Rdx);
        }
        self.halving_lanes(size, false, true, true);
    }

    /// RAX = `old` ± RAX。RCX も使う
    fn add_to(&mut self, size: u8, sub: bool, old: Mem) {
        self.asm.copy(Rcx, Rax);
        self.asm.load(Rax, old);
        if sub {
            self.subtract_lanes(size);
        } else {
            self.add_lanes(size);
        }
    }

    /// RAX と RCX の、桁上がりのない積。要素が 2 バイトなら、元は下位のバイトだけ。RCX、RDX、RDI、R8 を使う
    fn multiply_polynomial(&mut self, size: u8) {
        if size == 1 {
            self.asm.shift_by(Width::W64, ShiftOp::Left, Rcx, 8);
        } else {
            self.asm.set(Rdi, splat(0, 0xfe));
        }
        self.asm.set(Rdx, 0);
        // rm の上のビットから、それまでの積を 2 倍して、1 なら rn を足す
        for number in 0..8 {
            if number > 0 {
                self.asm.shift_by(Width::W64, ShiftOp::Left, Rcx, 1);
                self.asm.shift_by(Width::W64, ShiftOp::Left, Rdx, 1);
                if size == 0 {
                    self.asm.alu(AluOp::And, Rdx, Rdi);
                }
            }
            self.asm.copy(R8, Rcx);
            self.fill_signs(size, R8);
            self.asm.alu(AluOp::And, R8, Rax);
            self.asm.alu(AluOp::Xor, Rdx, R8);
        }
        self.asm.copy(Rax, Rdx);
    }

    fn unary_lanes(&mut self, size: u8, op: LaneUnary) {
        match op {
            LaneUnary::CountOnes => self.count_ones(),
            LaneUnary::Absolute { saturate } => {
                self.absolute_lanes(size);
                if saturate {
                    // 一番小さい値だけが、符号なしで一番大きい値を越える
                    self.clamp(size, false, (0, splat(size, sign(size) - 1)));
                }
            }
            LaneUnary::Negate { saturate } => {
                self.asm.copy(Rcx, Rax);
                self.asm.set(Rax, 0);
                if saturate {
                    self.saturating_lanes(size, true, true);
                } else {
                    self.subtract_lanes(size);
                }
            }
            LaneUnary::CompareZero(compare) => {
                let signed = true;
                let (compare, swap) = match compare {
                    ZeroCompare::Equal => (LaneCompare::Equal, false),
                    ZeroCompare::Greater => (LaneCompare::Greater { signed }, false),
                    ZeroCompare::GreaterOrEqual => (LaneCompare::GreaterOrEqual { signed }, false),
                    ZeroCompare::Less => (LaneCompare::Greater { signed }, true),
                    ZeroCompare::LessOrEqual => (LaneCompare::GreaterOrEqual { signed }, true),
                };
                if swap {
                    self.asm.copy(Rcx, Rax);
                    self.asm.set(Rax, 0);
                } else {
                    self.asm.set(Rcx, 0);
                }
                self.compare_lanes(size, compare);
            }
            LaneUnary::LeadingSigns | LaneUnary::LeadingZeros | LaneUnary::Accumulate { .. } => {
                panic!("別に計算する: {op:?}")
            }
        }
    }

    /// RAX の各バイトの、1 のビットの数。RCX と RDX を使う
    fn count_ones(&mut self) {
        let right = ShiftOp::LogicalRight;
        let asm = &mut self.asm;
        // 2 ビットごとの数は x - (x >> 1 & 01)
        asm.copy(Rcx, Rax);
        asm.shift_by(Width::W64, right, Rcx, 1);
        asm.set(Rdx, splat(0, 0x55));
        asm.alu(AluOp::And, Rcx, Rdx);
        asm.alu(AluOp::Sub, Rax, Rcx);
        asm.set(Rdx, splat(0, 0x33));
        asm.copy(Rcx, Rax);
        asm.shift_by(Width::W64, right, Rcx, 2);
        asm.alu(AluOp::And, Rcx, Rdx);
        asm.alu(AluOp::And, Rax, Rdx);
        asm.alu(AluOp::Add, Rax, Rcx);
        asm.copy(Rcx, Rax);
        asm.shift_by(Width::W64, right, Rcx, 4);
        asm.alu(AluOp::Add, Rax, Rcx);
        asm.set(Rdx, splat(0, 0x0f));
        asm.alu(AluOp::And, Rax, Rdx);
    }

    /// SUQADD (`signed`) と USQADD。RAX は rd、RCX は rn。RCX、RDX、RDI を使う
    fn accumulate_other(&mut self, size: u8, signed: bool) {
        if !signed {
            // rd の符号のビットを反転すると、符号付きの飽和する和になる
            let signs = splat(size, sign(size));
            self.asm.set(Rdx, signs);
            self.asm.alu(AluOp::Xor, Rax, Rdx);
            self.saturating_lanes(size, false, true);
            self.asm.set(Rdx, signs);
            return self.asm.alu(AluOp::Xor, Rax, Rdx);
        }
        // 一番大きい値 - rd (ビットの反転でできる) までなら、足してもあふれない
        self.asm.copy(Rdx, Rax);
        self.asm.set(Rdi, splat(size, sign(size) - 1));
        self.asm.alu(AluOp::Xor, Rax, Rdi);
        self.extreme_lanes(size, false, false);
        self.asm.alu(AluOp::Xor, Rcx, Rax);
        self.asm.alu(AluOp::Or, R8, Rcx);
        self.asm.copy(Rcx, Rdx);
        self.add_lanes(size);
    }

    /// RAX の要素を `range` に収め、変わったら R8 に残す。RCX と RDX を使う。符号なしなら、下は確かめない
    fn clamp(&mut self, size: u8, signed: bool, (least, most): (u64, u64)) {
        self.asm.copy(Rdx, Rax);
        self.asm.set(Rcx, most);
        self.extreme_lanes(size, false, signed);
        if signed {
            self.asm.set(Rcx, least);
            self.extreme_lanes(size, true, signed);
        }
        self.asm.alu(AluOp::Xor, Rdx, Rax);
        self.asm.alu(AluOp::Or, R8, Rdx);
    }

    fn shift(&mut self, size: u8, op: LaneShift, amount: u8, old: Mem) {
        match op {
            LaneShift::Right {
                signed,
                round,
                accumulate,
            } => {
                self.shift_right(size, signed, round, amount);
                if accumulate {
                    self.asm.load(Rcx, old);
                    self.add_lanes(size);
                }
            }
            LaneShift::Left => self.shift_left(size, amount),
            LaneShift::InsertRight | LaneShift::InsertLeft => {
                let (op, kept) = if op == LaneShift::InsertLeft {
                    (ShiftOp::Left, ones(size) << amount)
                } else {
                    let kept = ones(size).checked_shr(amount.into()).unwrap_or(0);
                    (ShiftOp::LogicalRight, kept)
                };
                // 全てのビットをずらすのは SRI だけで、値は 1 ビットも入らない
                if amount < 64 {
                    self.asm.shift_by(Width::W64, op, Rax, amount);
                }
                self.asm.set(Rcx, splat(size, kept));
                self.asm.alu(AluOp::And, Rax, Rcx);
                self.asm.unary(Width::W64, UnaryOp::Not, Rcx);
                self.asm.load(Rdx, old);
                self.asm.alu(AluOp::And, Rcx, Rdx);
                self.asm.alu(AluOp::Or, Rax, Rcx);
            }
            LaneShift::SaturatingLeft { from, to } => {
                self.saturating_left(size, (from, to), amount)
            }
        }
    }

    /// RCX を使う
    fn shift_left(&mut self, size: u8, amount: u8) {
        if amount == 0 {
            return;
        }
        self.asm.shift_by(Width::W64, ShiftOp::Left, Rax, amount);
        if size < 3 {
            self.asm.set(Rcx, splat(size, ones(size) << amount));
            self.asm.alu(AluOp::And, Rax, Rcx);
        }
    }

    /// `amount` は要素のビット数まで。RCX と RDX を使う
    fn shift_right_down(&mut self, size: u8, signed: bool, amount: u8) {
        // 符号付きの一番大きな量は、1 つ少なくしても同じ
        let amount = if signed {
            amount.min(bits(size) - 1)
        } else {
            amount
        };
        if amount == 0 {
            return;
        }
        if amount == bits(size) {
            return self.asm.set(Rax, 0);
        }
        let logical = ShiftOp::LogicalRight;
        if size == 3 {
            let op = if signed {
                ShiftOp::ArithmeticRight
            } else {
                logical
            };
            return self.asm.shift_by(Width::W64, op, Rax, amount);
        }
        if signed {
            self.asm.set(Rcx, splat(size, sign(size)));
            self.asm.alu(AluOp::And, Rcx, Rax);
        }
        self.asm.shift_by(Width::W64, logical, Rax, amount);
        self.asm.set(Rdx, splat(size, ones(size) >> amount));
        self.asm.alu(AluOp::And, Rax, Rdx);
        if signed {
            // 符号のビット s から、空いた上位を埋める (s << 1) - (s >> amount) を作る
            self.asm.copy(Rdx, Rcx);
            self.asm.shift_by(Width::W64, logical, Rdx, amount);
            self.asm.alu(AluOp::Add, Rcx, Rcx);
            self.asm.alu(AluOp::Sub, Rcx, Rdx);
            self.asm.alu(AluOp::Or, Rax, Rcx);
        }
    }

    /// `amount` は 1〜要素のビット数。RCX、RDX と、四捨五入なら XMM0〜XMM2 も使う
    fn shift_right(&mut self, size: u8, signed: bool, round: bool, amount: u8) {
        if !round {
            return self.shift_right_down(size, signed, amount);
        }
        // 1 つ少なくずらした x から、x の半分の切り捨てを引くと、切り上げた半分になる
        self.shift_right_down(size, signed, amount - 1);
        self.put_xmm(Xmm2, Rax);
        self.shift_right_down(size, signed, 1);
        self.asm.copy(Rcx, Rax);
        self.take_xmm(Rax, Xmm2);
        self.subtract_lanes(size);
    }

    /// RCX、RDX、RDI、XMM2 を使う
    fn saturating_left(&mut self, size: u8, (from, to): (bool, bool), amount: u8) {
        let (least, most) = range(size, to);
        if from {
            let least = splat(size, (least as i64 >> amount) as u64);
            self.asm.copy(Rdx, Rax);
            self.asm.set(Rcx, least);
            self.extreme_lanes(size, true, true);
            self.asm.alu(AluOp::Xor, Rdx, Rax);
            self.asm.alu(AluOp::Or, R8, Rdx);
        }
        if amount == 0 {
            return;
        }
        // ずらせる一番大きな値までに抑えてからずらす。抑えた所は、空いた下位も 1 にして、一番大きな値にする
        let most = splat(size, most >> amount);
        self.asm.copy(Rdi, Rax);
        self.asm.set(Rcx, most);
        self.extreme_lanes(size, false, to);
        self.asm.copy(Rdx, Rdi);
        self.asm.alu(AluOp::Xor, Rdx, Rax);
        self.asm.alu(AluOp::Or, R8, Rdx);
        self.shift_left(size, amount);
        self.put_xmm(Xmm2, Rax);
        self.asm.copy(Rax, Rdi);
        self.asm.set(Rcx, most);
        self.compare_lanes(size, LaneCompare::Greater { signed: to });
        self.asm.set(Rcx, splat(size, (1 << amount) - 1));
        self.asm.alu(AluOp::And, Rax, Rcx);
        self.take_xmm(Rcx, Xmm2);
        self.asm.alu(AluOp::Or, Rax, Rcx);
    }

    fn widen_xmm(&mut self, from: Lane, signed: bool, reg: Xmm) {
        self.asm.emit(Inst::WidenPacked {
            signed,
            from,
            dst: reg,
            src: reg,
        });
    }

    /// `reg` の下位 32 ビットの要素を、2 倍の幅に広げる。XMM0 を使う
    fn widen_piece(&mut self, size: u8, signed: bool, reg: Gpr) {
        if size == 2 {
            return self.asm.extend(reg, extend(size, signed));
        }
        let from = if size == 0 { Lane::Byte } else { Lane::Word };
        self.put_xmm(Xmm0, reg);
        self.widen_xmm(from, signed, Xmm0);
        self.take_xmm(reg, Xmm0);
    }

    /// RAX の 2 倍の幅の要素の下位の半分を、RAX の下位 32 ビットに詰め、残りを 0 にする。XMM0 と XMM1 を使う
    fn compact(&mut self, size: u8) {
        if size == 2 {
            return self.asm.extend(Rax, extend(2, false));
        }
        self.put_xmm(Xmm0, Rax);
        self.asm.set(Rax, even_bytes(size));
        self.put_xmm(Xmm1, Rax);
        self.shuffle(ShuffleOp::Bytes, Xmm0, Xmm1);
        self.asm.emit(Inst::XmmToGpr {
            width: Width::W32,
            dst: Rax,
            src: Xmm0,
        });
    }

    /// RAX の 2 倍の幅の要素をずらして狭める。`size` は狭めた後の大きさ。RCX、RDX、XMM2 を使う
    fn narrow(&mut self, size: u8, amount: u8, round: bool, op: NarrowOp) {
        match op {
            NarrowOp::Truncate => {
                if round {
                    self.asm.set(Rcx, splat(size + 1, 1 << (amount - 1)));
                    self.add_lanes(size + 1);
                }
                // 隣から入るビットは、狭めるときに捨てる所に収まる
                let right = ShiftOp::LogicalRight;
                self.asm.shift_by(Width::W64, right, Rax, amount);
            }
            NarrowOp::Saturate { from, to } => {
                if amount > 0 {
                    self.shift_right(size + 1, from, round, amount);
                }
                self.clamp_narrow(size, from, to);
            }
        }
        self.compact(size);
    }

    /// RAX の 2 倍の幅の要素を、`size` の範囲に収める
    fn clamp_narrow(&mut self, size: u8, from: bool, to: bool) {
        let (least, most) = range(size, to);
        let limits = (splat(size + 1, least), splat(size + 1, most));
        self.clamp(size + 1, from, limits);
    }

    /// SQDMULH と SQRDMULH の一片。`number` は、一片の番号
    fn doubling_high(
        &mut self,
        size: u8,
        round: bool,
        (lanes, number): (Lanes, i32),
        rn: u8,
        rm: LaneOperand,
    ) {
        let part = match (lanes, number) {
            (Lanes::One, _) => Part::One,
            (_, 0 | 1) => Part::Low,
            _ => Part::High,
        };
        self.widen_sources(part, size, true, number % 2, (rn, rm));
        self.multiply_lanes(size + 1);
        // (2ab + 2^(n-1)) >> n
        if round {
            self.asm.set(Rcx, splat(size + 1, sign(size) >> 1));
            self.add_lanes(size + 1);
        }
        self.shift_right_down(size + 1, true, bits(size) - 1);
        self.clamp_narrow(size, true, true);
        self.compact(size);
    }

    /// `rn` と `rm` の一片を、2 倍の幅に広げて RAX と RCX に入れる
    fn widen_sources(
        &mut self,
        part: Part,
        size: u8,
        signed: bool,
        piece: i32,
        (rn, rm): (u8, LaneOperand),
    ) {
        match rm {
            LaneOperand::Register(rm) => self.piece(Rcx, rm, part, size, piece),
            LaneOperand::Element(at) => {
                self.broadcast(at);
                self.asm.copy(Rcx, Rax);
            }
        }
        self.widen_piece(size, signed, Rcx);
        self.piece(Rax, rn, part, size, piece);
        self.widen_piece(size, signed, Rax);
    }

    /// [`Builder::widen`] の元を RAX と RCX に入れる
    fn widened(
        &mut self,
        part: Part,
        size: u8,
        signed: bool,
        op: WidenOp,
        half: i32,
        (rn, rm): (u8, LaneOperand),
    ) {
        if let (WidenOp::AddWide | WidenOp::SubtractWide, LaneOperand::Register(rm)) = (op, rm) {
            self.piece(Rcx, rm, part, size, half);
            self.widen_piece(size, signed, Rcx);
            return self.asm.load(Rax, half_of(rn, half));
        }
        self.widen_sources(part, size, signed, half, (rn, rm));
    }

    /// 広げた後の計算。`size` は広げた後の大きさ
    fn widen(&mut self, size: u8, op: WidenOp, old: Source, half: i32) {
        let before = half_of(old.register, half);
        match op {
            WidenOp::Add | WidenOp::AddWide => self.add_lanes(size),
            WidenOp::Subtract | WidenOp::SubtractWide => self.subtract_lanes(size),
            WidenOp::Difference { accumulate } => {
                self.subtract_lanes(size);
                self.absolute_lanes(size);
                if accumulate {
                    self.add_to(size, false, before);
                }
            }
            WidenOp::Multiply => self.multiply_lanes(size),
            WidenOp::MultiplyAdd | WidenOp::MultiplySubtract => {
                self.multiply_lanes(size);
                self.add_to(size, op == WidenOp::MultiplySubtract, before);
            }
            WidenOp::Polynomial => self.multiply_polynomial(size),
            WidenOp::Doubling | WidenOp::DoublingAdd | WidenOp::DoublingSubtract => {
                self.multiply_lanes(size);
                self.asm.copy(Rcx, Rax);
                self.saturating_lanes(size, false, true);
                if op != WidenOp::Doubling {
                    self.asm.copy(Rcx, Rax);
                    self.half(Rax, old, half);
                    self.saturating_lanes(size, op == WidenOp::DoublingSubtract, true);
                }
            }
        }
    }

    /// RAX の隣り合う要素の和を、2 倍の幅で作る。RCX と RDX を使う
    fn add_pairs(&mut self, size: u8, signed: bool) {
        if signed {
            // 符号のビットを反転すると、どの要素も 2^(n-1) 大きい符号なしの値になる
            self.asm.set(Rcx, splat(size, sign(size)));
            self.asm.alu(AluOp::Xor, Rax, Rcx);
        }
        self.asm.set(Rcx, splat(size + 1, ones(size)));
        self.asm.copy(Rdx, Rax);
        let right = ShiftOp::LogicalRight;
        self.asm.shift_by(Width::W64, right, Rdx, bits(size));
        self.asm.alu(AluOp::And, Rax, Rcx);
        self.asm.alu(AluOp::And, Rdx, Rcx);
        self.asm.alu(AluOp::Add, Rax, Rdx);
        if signed {
            self.asm.set(Rcx, splat(size + 1, 1 << bits(size)));
            self.subtract_lanes(size + 1);
        }
    }

    /// 全ての要素の計算を RAX に作り、残りを 0 にする
    fn across(&mut self, q: bool, size: u8, op: AcrossOp, rn: u8) {
        if let AcrossOp::AddLong { signed } = op {
            for half in 0..if q { 2 } else { 1 } {
                if half == 1 {
                    self.asm.copy(Rsi, Rax);
                }
                self.asm.load(Rax, half_of(rn, half));
                if signed {
                    self.asm.set(Rcx, splat(size, sign(size)));
                    self.asm.alu(AluOp::Xor, Rax, Rcx);
                }
                for size in size..3 {
                    self.add_pairs(size, false);
                }
            }
            if q {
                self.asm.alu(AluOp::Add, Rax, Rsi);
            }
            if signed {
                let count = if q { 16 } else { 8 } >> size;
                self.asm.set(Rcx, count * sign(size));
                self.asm.alu(AluOp::Sub, Rax, Rcx);
            }
            return self.asm.extend(Rax, extend(size + 1, false));
        }
        self.asm.load(Rax, half_of(rn, 0));
        let combine = |builder: &mut Self| match op {
            AcrossOp::Add | AcrossOp::AddLong { .. } => builder.add_lanes(size),
            AcrossOp::Maximum { signed } => builder.extreme_lanes(size, true, signed),
            AcrossOp::Minimum { signed } => builder.extreme_lanes(size, false, signed),
        };
        if q {
            self.asm.load(Rcx, half_of(rn, 1));
            combine(self);
        }
        if size == 3 {
            return;
        }
        let right = ShiftOp::LogicalRight;
        for distance in [32, 16, 8] {
            if distance >= bits(size) {
                self.asm.copy(Rcx, Rax);
                self.asm.shift_by(Width::W64, right, Rcx, distance);
                combine(self);
            }
        }
        self.asm.extend(Rax, extend(size, false));
    }

    fn pairwise(&mut self, q: bool, size: u8, op: PairOp, (rd, rn, rm): (u8, u8, u8)) {
        if let Some(lane) = lane(size) {
            // 偶数番の要素を下位に、奇数番を上位に集める番号
            let odd = u64::from(1_u8 << size) * repeated(0);
            self.asm.set(Rax, even_bytes(size));
            self.put_xmm(Xmm2, Rax);
            self.asm.set(Rcx, even_bytes(size) + odd);
            self.put_xmm(Xmm1, Rcx);
            self.shuffle(ShuffleOp::JoinLow, Xmm2, Xmm1);
            let op = match op {
                PairOp::Add => PackedOp::Add,
                PairOp::Maximum { signed } => extreme(true, signed),
                PairOp::Minimum { signed } => extreme(false, signed),
            };
            let pair = |builder: &mut Self, first: Mem, second: Mem| {
                builder.load_xmm(Xmm0, Xmm1, first, second);
                builder.shuffle(ShuffleOp::Bytes, Xmm0, Xmm2);
                builder.take_xmm(Rax, Xmm0);
                builder.shuffle(ShuffleOp::JoinHigh, Xmm0, Xmm0);
                builder.put_xmm(Xmm1, Rax);
                builder.combine(op, lane, Xmm0, Xmm1);
                builder.take_xmm(Rax, Xmm0);
            };
            if !q {
                pair(self, half_of(rn, 0), half_of(rm, 0));
                return self.fill(false, rd, Rax);
            }
            if rn == rm {
                pair(self, half_of(rn, 0), half_of(rn, 1));
                return self.fill(true, rd, Rax);
            }
            return self.halves(Lanes::Full, rd, |builder, half| {
                let from = if half == 0 { rn } else { rm };
                pair(builder, half_of(from, 0), half_of(from, 1));
            });
        }
        // 8 バイトの要素は ADDP だけ
        self.halves(Lanes::Full, rd, |builder, half| {
            let from = if half == 0 { rn } else { rm };
            builder.asm.load(Rax, half_of(from, 0));
            builder.asm.load(Rcx, half_of(from, 1));
            builder.add_lanes(size);
        });
    }

    /// SDOT と UDOT の、`number` 番目の要素を RAX に作る。RCX と RDX を使う
    fn dot(&mut self, signed: bool, number: i32, (rd, rn): (u8, u8), rm: LaneOperand) {
        let byte = |register: u8, element: i32, at: i32| {
            pointed(R9, 16 * i32::from(register) + 4 * element + at)
        };
        let (rm, element) = match rm {
            LaneOperand::Register(rm) => (rm, number),
            LaneOperand::Element(at) => (at.register, at.index.into()),
        };
        self.asm.emit(Inst::Load {
            size: Size::B4,
            extend: Extend::Zero,
            dst: Rax,
            mem: byte(rd, number, 0),
        });
        for at in 0..4 {
            for (dst, mem) in [(Rcx, byte(rn, number, at)), (Rdx, byte(rm, element, at))] {
                self.asm.emit(Inst::Load {
                    size: Size::B1,
                    extend: if signed { Extend::Sign32 } else { Extend::Zero },
                    dst,
                    mem,
                });
            }
            self.asm.emit(Inst::Multiply {
                width: Width::W32,
                dst: Rcx,
                src: Rdx,
            });
            self.asm.alu_width(Width::W32, AluOp::Add, Rax, Rcx);
        }
    }

    /// 1 要素ずつの計算の後で、残りの上位を 0 にする。1 要素なら、RAX にゼロ拡張した結果がある
    fn finish_elements(&mut self, lanes: Lanes, rd: u8) {
        match lanes {
            Lanes::One => self.fill(false, rd, Rax),
            Lanes::Half => self.clear_high(rd),
            Lanes::Full => {}
        }
    }

    /// CLS と CLZ。結果は同じ位置の要素だけで決まるため、1 つずつ書く
    fn leading(&mut self, lanes: Lanes, size: u8, signs: bool, rd: u8, rn: u8) {
        let width = Width::W64;
        self.asm.set(Rcx, 0); // BSR は、前の値も読むと見なされる
        for index in 0..elements(lanes, size) {
            self.asm.emit(Inst::Load {
                size: memory::size_of_log2(size),
                extend: if signs { Extend::Sign64 } else { Extend::Zero },
                dst: Rax,
                mem: element(rn, size, index),
            });
            if signs {
                // 1 つ下と違うビットだけが 1 になる
                self.asm.copy(Rcx, Rax);
                self.asm.shift_by(width, ShiftOp::ArithmeticRight, Rcx, 1);
                self.asm.alu(AluOp::Xor, Rax, Rcx);
            }
            // 0 でも決まるように、下に 1 を足す
            self.asm.alu(AluOp::Add, Rax, Rax);
            self.asm.alu_immediate(AluOp::Or, Rax, 1);
            self.asm.emit(Inst::HighestBit {
                width,
                dst: Rcx,
                src: Rax,
            });
            self.asm.set(Rax, u64::from(bits(size)) - u64::from(signs));
            self.asm.alu(AluOp::Sub, Rax, Rcx);
            self.asm.emit(Inst::Store {
                size: memory::size_of_log2(size),
                mem: element(rd, size, index),
                src: Rax,
            });
        }
        self.finish_elements(lanes, rd);
    }

    /// 1 バイトと 2 バイトの要素の、レジスタの量のシフト。
    ///
    /// 要素を左に A ずらしてから、右に A - 量 だけずらすと、どちらの向きも同じ計算になる。量は、結果が変わらない
    /// 範囲に抑えておく。2 倍の幅なら、左にずらした値も正確に入る
    fn shift_small(
        &mut self,
        source: Source,
        amounts: Source,
        half: i32,
        size: u8,
        (signed, round, saturate): (bool, bool, bool),
    ) {
        let left = bits(size) + 1;
        if half == 0 {
            // 右にずらす量を、両方の半分について XMM2 に作る。四捨五入では、最後の 1 ビットを別にずらす
            let most = u64::from(left - u8::from(round));
            if amounts.lanes == Lanes::Full {
                let register = amounts.register;
                self.load_xmm(Xmm0, Xmm1, half_of(register, 0), half_of(register, 1));
            } else {
                self.half(Rax, amounts, 0);
                self.put_xmm(Xmm0, Rax);
            }
            for (op, limit) in [
                (PackedOp::MaximumSigned, u64::from(left).wrapping_neg()),
                (PackedOp::MinimumSigned, u64::from(left) - 1),
            ] {
                self.fill_xmm(Xmm1, splat(0, limit));
                self.combine(op, Lane::Byte, Xmm0, Xmm1);
            }
            self.fill_xmm(Xmm2, splat(0, most));
            self.combine(PackedOp::Subtract, Lane::Byte, Xmm2, Xmm0);
        } else {
            self.shuffle(ShuffleOp::JoinHigh, Xmm2, Xmm2);
        }
        let per_piece = 4 >> size;
        let extended = if signed { Extend::Sign64 } else { Extend::Zero };
        let right = if signed {
            ShiftOp::ArithmeticRight
        } else {
            ShiftOp::LogicalRight
        };
        let one = source.lanes == Lanes::One;
        // 2 倍の幅の結果を、1 つ目の一片は RDI に、2 つ目は RDX に作る
        for piece in 0..if one { 1 } else { 2 } {
            let asm = &mut self.asm;
            if piece == 1 {
                asm.copy(Rdi, Rdx);
            }
            asm.emit(Inst::XmmToGpr {
                width: Width::W64,
                dst: Rcx,
                src: Xmm2,
            });
            let skipped = piece as u8 * 32;
            asm.shift_by(Width::W64, ShiftOp::LogicalRight, Rcx, skipped);
            for index in 0..if one { 1 } else { per_piece } {
                let place = (8 >> size) * half + piece * per_piece + index;
                asm.emit(Inst::Load {
                    size: memory::size_of_log2(size),
                    extend: extended,
                    dst: Rax,
                    mem: element(source.register, size, place),
                });
                asm.shift_by(Width::W64, ShiftOp::Left, Rax, left);
                // CPU は、量の下位 6 ビットだけを見る
                asm.emit(Inst::ShiftByCl {
                    width: Width::W64,
                    op: right,
                    dst: Rax,
                });
                if round {
                    asm.alu_immediate(AluOp::Add, Rax, 1);
                    asm.shift_by(Width::W64, right, Rax, 1);
                }
                asm.extend(Rax, extend(size + 1, false));
                if index == 0 {
                    asm.copy(Rdx, Rax);
                } else {
                    asm.shift_by(Width::W64, ShiftOp::Left, Rax, index as u8 * bits(size + 1));
                    asm.alu(AluOp::Or, Rdx, Rax);
                }
                if index + 1 < per_piece {
                    asm.shift_by(Width::W64, ShiftOp::LogicalRight, Rcx, bits(size));
                }
            }
        }
        if one {
            self.asm.copy(Rax, Rdx);
            if saturate {
                self.clamp_narrow(size, signed, signed);
            }
            self.compact(size);
        } else {
            self.narrow_both(size, signed, saturate);
        }
    }

    /// RDI と RDX の 2 倍の幅の要素を狭めて、RAX に並べる。飽和では、一片ずつより短い機械語になる
    fn narrow_both(&mut self, size: u8, signed: bool, saturate: bool) {
        self.put_xmm(Xmm0, Rdi);
        self.put_xmm(Xmm1, Rdx);
        self.shuffle(ShuffleOp::JoinLow, Xmm0, Xmm1);
        if saturate {
            let wide = lane(size + 1).expect("元の要素は 2 バイトまで");
            let (least, most) = range(size, signed);
            for (maximum, limit) in [(false, most), (true, least)] {
                if signed || !maximum {
                    self.fill_xmm(Xmm1, splat(size + 1, limit));
                    self.combine(extreme(maximum, signed), wide, Xmm0, Xmm1);
                }
            }
            self.take_xmm(Rax, Xmm0);
            self.asm.alu(AluOp::Xor, Rdi, Rax);
            self.asm.alu(AluOp::Or, R8, Rdi);
            // 上位を XMM1 の下位に移す
            self.shuffle(ShuffleOp::JoinHigh, Xmm1, Xmm0);
            self.shuffle(ShuffleOp::JoinHigh, Xmm1, Xmm1);
            self.take_xmm(Rax, Xmm1);
            self.asm.alu(AluOp::Xor, Rdx, Rax);
            self.asm.alu(AluOp::Or, R8, Rdx);
        }
        self.asm.set(Rax, even_bytes(size));
        self.put_xmm(Xmm1, Rax);
        self.shuffle(ShuffleOp::Bytes, Xmm0, Xmm1);
        self.take_xmm(Rax, Xmm0);
    }

    /// 4 バイトと 8 バイトの要素の、レジスタの量のシフト。結果は同じ位置の要素だけで決まるため、1 つずつ書く
    fn shift_elements(
        &mut self,
        lanes: Lanes,
        size: u8,
        shift: (bool, bool, bool),
        (rd, rn, rm): (u8, u8, u8),
    ) {
        for index in 0..elements(lanes, size) {
            let (value, amount) = (element(rn, size, index), element(rm, size, index));
            self.asm.emit(Inst::Load {
                size: memory::size_of_log2(size),
                extend: if shift.0 && size == 2 {
                    Extend::Sign64
                } else {
                    Extend::Zero
                },
                dst: Rax,
                mem: value,
            });
            self.asm.emit(Inst::Load {
                size: Size::B1,
                extend: Extend::Sign64,
                dst: Rcx,
                mem: amount,
            });
            self.shift_element(size, shift);
            self.asm.extend(Rax, extend(size, false));
            self.asm.emit(Inst::Store {
                size: memory::size_of_log2(size),
                mem: element(rd, size, index),
                src: Rax,
            });
        }
        self.finish_elements(lanes, rd);
    }

    /// 64 ビットに広げた RAX の要素を、RCX (-128〜127) だけずらす。下位だけが結果になる。RCX、RDX、RSI を使う
    fn shift_element(&mut self, size: u8, (signed, round, saturate): (bool, bool, bool)) {
        let width = Width::W64;
        let right = if signed {
            ShiftOp::ArithmeticRight
        } else {
            ShiftOp::LogicalRight
        };
        let by_cl = |op, dst| Inst::ShiftByCl { width, op, dst };
        let test = |reg| Inst::Test {
            width,
            a: reg,
            b: reg,
        };
        let move_if = |cond, src| Inst::MoveIf {
            width,
            cond,
            dst: Rax,
            src,
        };
        let limit = bits(size).into();
        let asm = &mut self.asm;
        asm.emit(test(Rcx));
        let backward = asm.jump_if(Cond::Sign);
        let mut done = Vec::new();
        if saturate {
            // 0 は、いくつずらしても 0
            asm.emit(test(Rax));
            done.push(asm.jump_if(Cond::Equal));
            asm.alu_immediate(AluOp::Cmp, Rcx, limit);
            let far = asm.jump_if(Cond::AboveOrEqual);
            asm.copy(Rdx, Rax);
            asm.emit(by_cl(ShiftOp::Left, Rdx));
            asm.copy(Rsi, Rdx);
            // 4 バイトの要素は、ずらしても 64 ビットに収まる。8 バイトの要素は、戻して確かめる
            let before = if size == 2 {
                asm.extend(Rsi, extend(2, signed));
                Rdx
            } else {
                asm.emit(by_cl(right, Rsi));
                Rax
            };
            asm.alu(AluOp::Cmp, Rsi, before);
            let over = asm.jump_if(Cond::NotEqual);
            asm.copy(Rax, Rdx);
            done.push(asm.jump());
            asm.patch_here(far);
            asm.patch_here(over);
            asm.set(R8, 1);
            if signed {
                asm.shift_by(width, ShiftOp::ArithmeticRight, Rax, 63);
                asm.set(Rdx, sign(size) - 1);
                asm.alu(AluOp::Xor, Rax, Rdx);
            } else {
                asm.set(Rax, ones(size));
            }
        } else {
            asm.set(Rdx, 0);
            asm.emit(by_cl(ShiftOp::Left, Rax));
            asm.alu_immediate(AluOp::Cmp, Rcx, limit);
            asm.emit(move_if(Cond::AboveOrEqual, Rdx));
        }
        done.push(asm.jump());
        asm.patch_here(backward);
        asm.unary(width, UnaryOp::Neg, Rcx);
        if round {
            // 1 つ少なくずらし、最後に切り上げて半分にする
            asm.alu_immediate(AluOp::Sub, Rcx, 1);
        }
        // CPU は量の下位 6 ビットだけを見る。64 以上では、符号付きなら符号だけが、符号なしなら 0 が残る
        asm.copy(Rdx, Rax);
        if signed {
            asm.shift_by(width, right, Rdx, 63);
        } else {
            asm.set(Rdx, 0);
        }
        asm.emit(by_cl(right, Rax));
        asm.alu_immediate(AluOp::Cmp, Rcx, 64);
        asm.emit(move_if(Cond::AboveOrEqual, Rdx));
        if round {
            asm.copy(Rdx, Rax);
            asm.shift_by(width, right, Rdx, 1);
            asm.alu(AluOp::Sub, Rax, Rdx);
        }
        for at in done {
            asm.patch_here(at);
        }
    }
}

fn extreme(maximum: bool, signed: bool) -> PackedOp {
    match (maximum, signed) {
        (true, true) => PackedOp::MaximumSigned,
        (true, false) => PackedOp::MaximumUnsigned,
        (false, true) => PackedOp::MinimumSigned,
        (false, false) => PackedOp::MinimumUnsigned,
    }
}

/// 16 バイトから、偶数番の `1 << size` バイトの要素 (`size` は 2 まで) を集めて 8 バイトにする、PSHUFB の番号
fn even_bytes(size: u8) -> u64 {
    (0..8_u8).fold(0, |all, at| {
        let (number, byte) = (at >> size, at % (1 << size));
        all | u64::from((2 * number) << size | byte) << (8 * at)
    })
}

fn elements(lanes: Lanes, size: u8) -> i32 {
    match lanes {
        Lanes::One => 1,
        Lanes::Half => 8 >> size,
        Lanes::Full => 16 >> size,
    }
}

fn element(register: u8, size: u8, index: i32) -> Mem {
    pointed(R9, 16 * i32::from(register) + (index << size))
}
