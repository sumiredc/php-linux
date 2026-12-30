//! ベクトルの浮動小数点の計算と、そのスカラーの形。単精度と倍精度だけを扱う。
//!
//! go-linux の `internal/translate/advfp.go` を手本にした (`LICENSE-go-linux`)。

use super::vector::register;
use super::*;

/// 逆数などの見積もり (FRECPE、FRSQRTE、FRECPX) と、奇数への丸め (FCVTXN) は None にする。
/// 半精度の計算や FRINT32Z などの後の版で足された符号は、kwemu でも違法
pub(super) fn float_vector(word: u32) -> Option<FloatVector> {
    let scalar = bit(word, 28);
    // スカラーの形は、Q の位置が必ず 1
    if bit(word, 31) || scalar && !bit(word, 30) {
        return None;
    }
    let fields = Fields {
        word,
        scalar,
        q: bit(word, 30),
        u: bit(word, 29),
        a: bit(word, 23),
        double: bit(word, 22),
        rd: register(word, RD),
        rn: register(word, RN),
        rm: register(word, RM),
    };
    // ビット 28 の他の、命令の組を決めるビット
    let is = |mask, value| word & mask == value;
    if is(0x0f20_0400, 0x0e20_0400) {
        fields.three_same()
    } else if is(0x0f3e_0c00, 0x0e20_0800) {
        fields.two_registers()
    } else if is(0x0f3e_0c00, 0x0e30_0800) {
        fields.across()
    } else if is(0x0f80_0400, 0x0f00_0400) {
        fields.fixed_point()
    } else if is(0x0f00_0400, 0x0f00_0000) {
        fields.by_element()
    } else {
        None
    }
}

/// 符号の、どの組にも共通の欄
struct Fields {
    word: u32,
    scalar: bool,
    q: bool,
    u: bool,
    /// `size` の上位のビット。ここでは演算の番号の一部
    a: bool,
    double: bool,
    rd: u8,
    rn: u8,
    rm: u8,
}

impl Fields {
    /// 倍精度の 64 ビットの形はない
    fn lanes(&self, double: bool) -> Option<Lanes> {
        match (self.scalar, self.q) {
            (true, _) => Some(Lanes::One),
            (_, true) => Some(Lanes::Full),
            (_, false) => (!double).then_some(Lanes::Half),
        }
    }

    fn binary(&self, op: FloatLaneOp, rm: LaneOperand) -> Option<FloatVector> {
        Some(FloatVector::Binary {
            lanes: self.lanes(self.double)?,
            double: self.double,
            op,
            rd: self.rd,
            rn: self.rn,
            rm,
        })
    }

    fn unary(&self, double: bool, op: FloatLaneUnary) -> Option<FloatVector> {
        Some(FloatVector::Unary {
            lanes: self.lanes(double)?,
            double,
            op,
            rd: self.rd,
            rn: self.rn,
        })
    }

    fn three_same(&self) -> Option<FloatVector> {
        use FloatLaneOp::{Basic, Compare};
        let compare = |compare, absolute| (Compare { compare, absolute }, true);
        // 演算と、スカラーの形があるか
        let (op, scalar) = match (bits(self.word, 15, 11), self.u, self.a) {
            (0b11000, false, false) => (Basic(BinaryOp::MaximumNumber), false),
            (0b11000, false, true) => (Basic(BinaryOp::MinimumNumber), false),
            (0b11000, true, false) => return self.pairwise(BinaryOp::MaximumNumber),
            (0b11000, true, true) => return self.pairwise(BinaryOp::MinimumNumber),
            (0b11001, false, negate) => (FloatLaneOp::MultiplyAdd { negate }, false),
            (0b11010, false, false) => (Basic(BinaryOp::Add), false),
            (0b11010, false, true) => (Basic(BinaryOp::Subtract), false),
            (0b11010, true, false) => return self.pairwise(BinaryOp::Add),
            (0b11010, true, true) => (FloatLaneOp::Difference, true),
            (0b11011, false, false) => (FloatLaneOp::MultiplyExtended, true),
            (0b11011, true, false) => (Basic(BinaryOp::Multiply), false),
            (0b11100, false, false) => compare(FloatCompare::Equal, false),
            (0b11100, true, false) => compare(FloatCompare::GreaterOrEqual, false),
            (0b11100, true, true) => compare(FloatCompare::Greater, false),
            (0b11101, true, false) => compare(FloatCompare::GreaterOrEqual, true),
            (0b11101, true, true) => compare(FloatCompare::Greater, true),
            (0b11110, false, false) => (Basic(BinaryOp::Maximum), false),
            (0b11110, false, true) => (Basic(BinaryOp::Minimum), false),
            (0b11110, true, false) => return self.pairwise(BinaryOp::Maximum),
            (0b11110, true, true) => return self.pairwise(BinaryOp::Minimum),
            (0b11111, false, false) => (FloatLaneOp::ReciprocalStep, true),
            (0b11111, false, true) => (FloatLaneOp::ReciprocalRootStep, true),
            (0b11111, true, false) => (Basic(BinaryOp::Divide), false),
            _ => return None,
        };
        if self.scalar && !scalar {
            return None;
        }
        self.binary(op, LaneOperand::Register(self.rm))
    }

    fn pairwise(&self, op: BinaryOp) -> Option<FloatVector> {
        (!self.scalar && (self.q || !self.double)).then_some(FloatVector::Pairwise {
            q: self.q,
            double: self.double,
            op,
            rd: self.rd,
            rn: self.rn,
            rm: self.rm,
        })
    }

    fn two_registers(&self) -> Option<FloatVector> {
        use FloatLaneUnary::{CompareZero, Sign, SquareRoot};
        let (u, a) = (self.u, self.a);
        let opcode = bits(self.word, 16, 12);
        let round = |rounding, exact| (FloatLaneUnary::Round { rounding, exact }, false);
        let compare = |op| (CompareZero(op), true);
        // 演算と、スカラーの形があるか
        let (op, scalar) = match (opcode, u, a) {
            (0b01100, false, true) => compare(ZeroCompare::Greater),
            (0b01100, true, true) => compare(ZeroCompare::GreaterOrEqual),
            (0b01101, false, true) => compare(ZeroCompare::Equal),
            (0b01101, true, true) => compare(ZeroCompare::LessOrEqual),
            (0b01110, false, true) => compare(ZeroCompare::Less),
            (0b01111, false, true) => (Sign(SignOp::Absolute), false),
            (0b01111, true, true) => (Sign(SignOp::Negate), false),
            (0b10110 | 0b10111, false, false) if !self.scalar => return Some(self.resize(opcode)),
            (0b11000, false, false) => round(Rounding::Nearest, false),
            (0b11000, false, true) => round(Rounding::Up, false),
            (0b11000, true, false) => round(Rounding::NearestAway, false),
            (0b11001, false, false) => round(Rounding::Down, false),
            (0b11001, false, true) => round(Rounding::Zero, false),
            (0b11001, true, false) => round(Rounding::Current, true),
            (0b11001, true, true) => round(Rounding::Current, false),
            (0b11010 | 0b11011, unsigned, _) | (0b11100, unsigned, false) => {
                let op = FloatLaneUnary::ToInteger {
                    rounding: match (opcode, a) {
                        (0b11010, false) => Rounding::Nearest,
                        (0b11010, true) => Rounding::Up,
                        (0b11011, false) => Rounding::Down,
                        (0b11011, true) => Rounding::Zero,
                        _ => Rounding::NearestAway,
                    },
                    unsigned,
                    fraction: 0,
                };
                (op, true)
            }
            (0b11101, unsigned, false) => {
                let fraction = 0;
                (FloatLaneUnary::FromInteger { unsigned, fraction }, true)
            }
            (0b11111, true, true) => (SquareRoot, false),
            _ => return None,
        };
        if self.scalar && !scalar {
            return None;
        }
        self.unary(self.double, op)
    }

    /// FCVTN と FCVTL
    fn resize(&self, opcode: u32) -> FloatVector {
        let (high, rd, rn) = (self.q, self.rd, self.rn);
        let format = |double, first, second| if double { second } else { first };
        if opcode == 0b10110 {
            let from = format(self.double, Format::Single, Format::Double);
            FloatVector::Shorten { high, from, rd, rn }
        } else {
            let from = format(self.double, Format::Half, Format::Single);
            FloatVector::Lengthen { high, from, rd, rn }
        }
    }

    fn across(&self) -> Option<FloatVector> {
        let op = match (bits(self.word, 16, 12), self.a) {
            _ if !self.u => return None,
            (0b01100, false) => BinaryOp::MaximumNumber,
            (0b01100, true) => BinaryOp::MinimumNumber,
            (0b01101, false) if self.scalar => BinaryOp::Add,
            (0b01111, false) => BinaryOp::Maximum,
            (0b01111, true) => BinaryOp::Minimum,
            _ => return None,
        };
        // ベクトルの形は、単精度の 4 つだけにある。スカラーの形は、2 つの要素をまとめる
        let lanes = match (self.scalar, self.q, self.double) {
            (true, _, double) => {
                if double {
                    Lanes::Full
                } else {
                    Lanes::Half
                }
            }
            (false, true, false) => Lanes::Full,
            _ => return None,
        };
        Some(FloatVector::Across {
            lanes,
            double: self.double,
            op,
            rd: self.rd,
            rn: self.rn,
        })
    }

    fn fixed_point(&self) -> Option<FloatVector> {
        // 一番上の 1 のビットが要素の大きさを、残りが小数部のビット数を表す
        let field = bits(self.word, 22, 16) as u8;
        let (double, fraction) = match field {
            64.. => (true, 128 - field),
            32.. => (false, 64 - field),
            _ => return None,
        };
        let unsigned = self.u;
        let op = match bits(self.word, 15, 11) {
            0b11100 => FloatLaneUnary::FromInteger { unsigned, fraction },
            0b11111 => FloatLaneUnary::ToInteger {
                rounding: Rounding::Zero,
                unsigned,
                fraction,
            },
            _ => return None,
        };
        self.unary(double, op)
    }

    fn by_element(&self) -> Option<FloatVector> {
        let op = match (bits(self.word, 15, 12), self.u) {
            (0b0001, false) => FloatLaneOp::MultiplyAdd { negate: false },
            (0b0101, false) => FloatLaneOp::MultiplyAdd { negate: true },
            (0b1001, false) => FloatLaneOp::Basic(BinaryOp::Multiply),
            (0b1001, true) => FloatLaneOp::MultiplyExtended,
            _ => return None,
        };
        let [high, low] = [11, 21].map(|at| bits(self.word, at, at) as u8);
        let index = match (self.a, self.double, low) {
            (true, false, _) => high << 1 | low,
            (true, true, 0) => high,
            _ => return None,
        };
        let rm = Element {
            register: self.rm,
            size: if self.double { 3 } else { 2 },
            index,
        };
        self.binary(op, LaneOperand::Element(rm))
    }
}
