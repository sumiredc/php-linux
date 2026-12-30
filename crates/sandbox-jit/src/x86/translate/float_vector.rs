//! ベクトルの浮動小数点の計算。
//!
//! go-linux の `internal/translate` の `x86advfp.go` と `x86fpext.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 要素を 1 つずつ、スカラーの計算 ([`super::float`]) で作る。結果は RDI (下位の 64 ビット) と R8 (上位) に集め、全部
//! できてから書く。どれか 1 つの要素が特別な値なら、書く前に、命令の全体を kwemu に任せる。先に計算した要素が起こした
//! 例外は、kwemu も必ず起こすため、MXCSR に残っていてよい。
//!
//! 書き込み先が元と重なってもよい。1 つの要素の計算には、RAX、RCX、RDX、RSI、XMM0〜XMM2 を使う。

use super::float::{FLUSH_TO_ZERO, vector as half_of};
use super::integer::width;
use super::*;
use crate::insn::{
    BinaryOp, Element, FloatCompare, FloatLaneOp, FloatLaneUnary, FloatVector, Format, LaneOperand,
    Lanes, SignOp, ZeroCompare,
};
use Gpr::{R8, R9, Rax, Rcx, Rdi};
use Xmm::{Xmm0, Xmm1, Xmm2};

impl Processor {
    /// この計算の変換に要る物があるか
    pub(super) fn supports_float_vector(self, float: &FloatVector) -> bool {
        self.fma && self.sse4_1 && self.f16c || self.can_run(|builder| builder.float_vector(*float))
    }

    /// `build` が作る機械語に、この CPU にない命令がない。どれかの拡張がない CPU は少ないため、要る物の表は別に持たず、
    /// 作ってみて確かめる
    pub(super) fn can_run(self, build: impl FnOnce(&mut Builder)) -> bool {
        let mut builder = Builder::new(0, 1, false);
        build(&mut builder);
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

/// `1 << size` バイトの要素
fn element(register: u8, size: u8, index: i32) -> Mem {
    pointed(R9, 16 * i32::from(register) + (index << size))
}

fn count(lanes: Lanes, size: u8) -> i32 {
    match lanes {
        Lanes::One => 1,
        Lanes::Half => 8 >> size,
        Lanes::Full => 16 >> size,
    }
}

fn size_of(format: Format) -> u8 {
    match format {
        Format::Half => 1,
        Format::Single => 2,
        Format::Double => 3,
    }
}

fn whole(q: bool) -> Lanes {
    if q { Lanes::Full } else { Lanes::Half }
}

impl Builder {
    pub(super) fn float_vector(&mut self, float: FloatVector) {
        self.asm.load(R9, field(state::VECTOR_REGISTERS));
        match float {
            FloatVector::Unary {
                lanes,
                op: FloatLaneUnary::Sign(op),
                double,
                rd,
                rn,
            } => self.change_signs(lanes == Lanes::Full, double, op, rd, rn),
            FloatVector::Binary {
                lanes,
                double,
                op,
                rd,
                rn,
                rm,
            } => {
                self.require_clear(FLUSH_TO_ZERO);
                let size = 2 + u8::from(double);
                self.gather(count(lanes, size), size, |builder, index| {
                    let second = match rm {
                        LaneOperand::Register(rm) => element(rm, size, index),
                        LaneOperand::Element(Element {
                            register, index, ..
                        }) => element(register, size, index.into()),
                    };
                    let old = element(rd, size, index);
                    builder.float_lane(double, op, element(rn, size, index), second, old);
                });
                self.store_gathered(lanes == Lanes::Full, rd);
            }
            FloatVector::Pairwise {
                q,
                double,
                op,
                rd,
                rn,
                rm,
            } => {
                self.require_clear(FLUSH_TO_ZERO);
                let size = 2 + u8::from(double);
                let count = count(whole(q), size);
                self.gather(count, size, |builder, index| {
                    let [first, second] = [2 * index, 2 * index + 1].map(|at| {
                        let register = if at < count { rn } else { rm };
                        element(register, size, at % count)
                    });
                    builder.arithmetic(double, op, first, second);
                });
                self.store_gathered(q, rd);
            }
            FloatVector::Across {
                lanes,
                double,
                op,
                rd,
                rn,
            } => {
                self.require_clear(FLUSH_TO_ZERO);
                let size = 2 + u8::from(double);
                let at = |index| element(rn, size, index);
                self.arithmetic(double, op, at(0), at(1));
                if count(lanes, size) == 4 {
                    self.asm.copy(Rdi, Rax);
                    self.arithmetic(double, op, at(2), at(3));
                    self.asm.copy(Rcx, Rax);
                    self.asm.copy(Rax, Rdi);
                    self.extreme(double, op);
                }
                self.fill(false, rd, Rax);
            }
            FloatVector::Unary {
                lanes,
                double,
                op,
                rd,
                rn,
            } => {
                // 整数からの変換は、FZ によらない
                if !matches!(op, FloatLaneUnary::FromInteger { .. }) {
                    self.require_clear(FLUSH_TO_ZERO);
                }
                let size = 2 + u8::from(double);
                self.gather(count(lanes, size), size, |builder, index| {
                    builder.float_lane_unary(double, op, element(rn, size, index));
                });
                self.store_gathered(lanes == Lanes::Full, rd);
            }
            FloatVector::Lengthen { high, from, rd, rn } => {
                let (to, count) = match from {
                    Format::Half => (Format::Single, 4),
                    _ => (Format::Double, 2),
                };
                self.require_convertible(from, to);
                let first = if high { count } else { 0 };
                self.gather(count, size_of(to), |builder, index| {
                    builder.convert(from, to, element(rn, size_of(from), first + index));
                });
                self.store_gathered(true, rd);
            }
            FloatVector::Shorten { high, from, rd, rn } => {
                let (to, count) = match from {
                    Format::Double => (Format::Single, 2),
                    _ => (Format::Half, 4),
                };
                self.require_convertible(from, to);
                self.gather(count, size_of(to), |builder, index| {
                    builder.convert(from, to, element(rn, size_of(from), index));
                });
                if high {
                    self.asm.store(half_of(rd, 1), Rdi);
                } else {
                    self.fill(false, rd, Rdi);
                }
            }
        }
    }

    /// `value` が RAX に作る要素を、RDI と、64 ビットを超える分は R8 に並べる
    fn gather(&mut self, count: i32, size: u8, value: impl Fn(&mut Self, i32)) {
        for index in 0..count {
            value(self, index);
            let at = index << (3 + size);
            let half = if at < 64 { Rdi } else { R8 };
            if at % 64 == 0 {
                self.asm.copy(half, Rax);
            } else {
                let amount = (at % 64) as u8;
                self.asm.shift_by(Width::W64, ShiftOp::Left, Rax, amount);
                self.asm.alu(AluOp::Or, half, Rax);
            }
        }
    }

    fn store_gathered(&mut self, q: bool, rd: u8) {
        if q {
            self.asm.store(half_of(rd, 0), Rdi);
            self.asm.store(half_of(rd, 1), R8);
        } else {
            self.fill(false, rd, Rdi);
        }
    }

    fn change_signs(&mut self, q: bool, double: bool, op: SignOp, rd: u8, rn: u8) {
        let signs = if double { 1 << 63 } else { 1 << 63 | 1 << 31 };
        let (op, value) = match op {
            SignOp::Absolute => (AluOp::And, !signs),
            SignOp::Negate => (AluOp::Xor, signs),
            SignOp::Copy => panic!("ベクトルの形はない"),
        };
        self.asm.set(Rcx, value);
        for half in 0..if q { 2 } else { 1 } {
            self.asm.load(Rax, half_of(rn, half));
            self.asm.alu(op, Rax, Rcx);
            self.asm.store(half_of(rd, half), Rax);
        }
        if !q {
            self.clear_high(rd);
        }
    }

    /// 要素の結果を RAX に、ゼロ拡張して作る。`old` は `rd` の前の値
    fn float_lane(&mut self, double: bool, op: FloatLaneOp, rn: Mem, rm: Mem, old: Mem) {
        match op {
            FloatLaneOp::Basic(op) => self.arithmetic(double, op, rn, rm),
            FloatLaneOp::MultiplyExtended => {
                // 無限大と 0 の積だけが違う
                for source in [rn, rm] {
                    self.load_float(Xmm0, double, source);
                    self.require_below(double, Xmm0, f64::INFINITY);
                }
                self.arithmetic(double, BinaryOp::Multiply, rn, rm);
            }
            FloatLaneOp::MultiplyAdd { negate } => {
                self.multiply_add(double, (negate, false), rn, rm, old);
            }
            FloatLaneOp::Difference => {
                self.arithmetic(double, BinaryOp::Subtract, rn, rm);
                self.clear_sign(double);
            }
            FloatLaneOp::Compare { compare, absolute } => {
                for (dst, source) in [(Xmm0, rn), (Xmm1, rm)] {
                    self.load_float(dst, double, source);
                    if absolute {
                        self.take_float(double, dst);
                        self.clear_sign(double);
                        self.put_float(double, dst);
                    }
                }
                self.compare_lane(double, compare, Xmm0, Xmm1);
            }
            FloatLaneOp::ReciprocalStep | FloatLaneOp::ReciprocalRootStep => {
                self.load_float(Xmm1, double, rn);
                self.load_float(Xmm2, double, rm);
                // 積が溢れず、無限大と 0 の積にもならない範囲
                let limit = 2_f64.powi(if double { 500 } else { 60 });
                for source in [Xmm1, Xmm2] {
                    self.require_below(double, source, limit);
                }
                let root = op == FloatLaneOp::ReciprocalRootStep;
                self.put_constant(double, Xmm0, if root { 3.0 } else { 2.0 });
                self.fuse(double, (true, false));
                if root {
                    // 0 でない差は、積の一番下の桁より小さくならない。半分にしても正確
                    self.put_constant(double, Xmm1, 0.5);
                    self.operate(double, FloatOp::Mul, Xmm0, Xmm1);
                }
                self.take_float(double, Xmm0);
            }
        }
    }

    fn float_lane_unary(&mut self, double: bool, op: FloatLaneUnary, rn: Mem) {
        match op {
            FloatLaneUnary::Sign(_) => panic!("まとめて計算する"),
            FloatLaneUnary::SquareRoot => self.square_root(double, rn),
            FloatLaneUnary::Round { rounding, exact } => {
                self.round_value(double, rounding, exact, rn);
            }
            FloatLaneUnary::ToInteger {
                rounding,
                unsigned,
                fraction,
            } => self.convert_to_integer(double, rounding, (unsigned, double), fraction, rn),
            FloatLaneUnary::FromInteger { unsigned, fraction } => {
                self.asm.emit(Inst::Load {
                    size: if double { Size::B8 } else { Size::B4 },
                    extend: Extend::Zero,
                    dst: Rax,
                    mem: rn,
                });
                self.convert_from_integer(double, (unsigned, double), fraction);
            }
            FloatLaneUnary::CompareZero(compare) => {
                self.load_float(Xmm0, double, rn);
                self.asm.emit(Inst::ClearXmm { reg: Xmm1 });
                let (compare, (a, b)) = match compare {
                    ZeroCompare::Equal => (FloatCompare::Equal, (Xmm0, Xmm1)),
                    ZeroCompare::Greater => (FloatCompare::Greater, (Xmm0, Xmm1)),
                    ZeroCompare::GreaterOrEqual => (FloatCompare::GreaterOrEqual, (Xmm0, Xmm1)),
                    ZeroCompare::Less => (FloatCompare::Greater, (Xmm1, Xmm0)),
                    ZeroCompare::LessOrEqual => (FloatCompare::GreaterOrEqual, (Xmm1, Xmm0)),
                };
                self.compare_lane(double, compare, a, b);
            }
        }
    }

    /// RAX の符号を 0 にする。RCX を使う
    fn clear_sign(&mut self, double: bool) {
        let ones = if double { u64::MAX } else { u32::MAX.into() };
        self.asm.set(Rcx, ones >> 1);
        self.asm.alu(AluOp::And, Rax, Rcx);
    }

    fn put_float(&mut self, double: bool, dst: Xmm) {
        self.asm.emit(Inst::GprToXmm {
            width: width(double),
            dst,
            src: Rax,
        });
    }

    fn put_constant(&mut self, double: bool, dst: Xmm, value: f64) {
        self.asm.set(
            Rax,
            if double {
                value.to_bits()
            } else {
                (value as f32).to_bits().into()
            },
        );
        self.put_float(double, dst);
    }

    /// `a` と `b` の比較が成り立てば、要素の全てのビットを 1 にする。NaN なら 0。RCX を使う
    fn compare_lane(&mut self, double: bool, compare: FloatCompare, a: Xmm, b: Xmm) {
        self.asm.set(Rax, 0);
        self.asm.set(Rcx, 0);
        self.compare_xmm(double, compare != FloatCompare::Equal, a, b);
        // 大小が決まらないときは、CF、ZF、PF が全て 1 になる
        let cond = match compare {
            FloatCompare::Equal => {
                self.asm.emit(Inst::SetIf {
                    cond: Cond::NotParity,
                    dst: Rcx,
                });
                Cond::Equal
            }
            FloatCompare::GreaterOrEqual => Cond::AboveOrEqual,
            FloatCompare::Greater => Cond::Above,
        };
        self.asm.emit(Inst::SetIf { cond, dst: Rax });
        if compare == FloatCompare::Equal {
            self.asm.alu(AluOp::And, Rax, Rcx);
        }
        self.asm.unary(width(double), UnaryOp::Neg, Rax);
    }
}
