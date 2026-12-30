//! ベクトルの整数の計算と、そのスカラーの形。
//!
//! go-linux の `internal/translate/advsimd.go` を手本にした (`LICENSE-go-linux`)。

use super::vector::register;
use super::*;

/// 浮動小数点の演算、逆数の見積もり (URECPE、URSQRTE)、暗号の拡張の PMULL は None にする
pub(super) fn arithmetic(word: u32) -> Option<Arithmetic> {
    let scalar = bit(word, 28);
    // スカラーの形は、Q の位置が必ず 1
    if bit(word, 31) || scalar && !bit(word, 30) {
        return None;
    }
    let fields = Fields {
        word,
        scalar,
        q: bit(word, 30),
        unsigned: bit(word, 29),
        size: bits(word, 23, 22) as u8,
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
    } else if is(0x0f20_0c00, 0x0e20_0000) {
        fields.three_different()
    } else if is(0x0f80_0400, 0x0f00_0400) {
        fields.shift_immediate()
    } else if is(0x0f00_0400, 0x0f00_0000) {
        fields.by_element()
    } else if is(0x1fe0_fc00, 0x0e80_9400) {
        Some(Arithmetic::Dot {
            q: fields.q,
            signed: !fields.unsigned,
            rd: fields.rd,
            rn: fields.rn,
            rm: LaneOperand::Register(fields.rm),
        })
    } else {
        None
    }
}

/// 符号の、どの組にも共通の欄
struct Fields {
    word: u32,
    scalar: bool,
    q: bool,
    unsigned: bool,
    size: u8,
    rd: u8,
    rn: u8,
    rm: u8,
}

impl Fields {
    fn lanes(&self) -> Lanes {
        match (self.scalar, self.q) {
            (true, _) => Lanes::One,
            (_, false) => Lanes::Half,
            (_, true) => Lanes::Full,
        }
    }

    /// 広げる元か、狭めた先
    fn part(&self) -> Part {
        match (self.scalar, self.q) {
            (true, _) => Part::One,
            (_, false) => Part::Low,
            (_, true) => Part::High,
        }
    }

    /// 要素がいくつもない 64 ビットの形。8 バイトの要素は、128 ビットかスカラーだけにある
    fn is_single(&self, size: u8) -> bool {
        size == 3 && !self.scalar && !self.q
    }

    fn three_same(&self) -> Option<Arithmetic> {
        let (unsigned, signed, size) = (self.unsigned, !self.unsigned, self.size);
        let pick = |a, b| if unsigned { b } else { a };
        /// 使える要素の大きさ
        #[derive(Clone, Copy, PartialEq)]
        enum Sizes {
            All,
            /// 8 バイトがない
            Narrow,
            /// 2 と 4 バイト
            Middle,
            Byte,
        }
        use Sizes::{All, Byte, Middle, Narrow};
        /// スカラーの形にある大きさ
        #[derive(Clone, Copy, PartialEq)]
        enum Scalar {
            None,
            /// 8 バイトだけ
            Whole,
            /// ベクトルの形と同じ
            Same,
        }
        let opcode = bits(self.word, 15, 11);
        let pair = |op| {
            (!self.scalar && !self.is_single(size)).then_some(Arithmetic::Pairwise {
                q: self.q,
                size,
                op,
                rd: self.rd,
                rn: self.rn,
                rm: self.rm,
            })
        };
        let (op, sizes, scalar) = match opcode {
            0b00000 | 0b00010 => {
                let round = opcode == 0b00010;
                (LaneOp::HalvingAdd { signed, round }, Narrow, Scalar::None)
            }
            0b00100 => (LaneOp::HalvingSubtract { signed }, Narrow, Scalar::None),
            0b00001 => (LaneOp::SaturatingAdd { signed }, All, Scalar::Same),
            0b00101 => (LaneOp::SaturatingSubtract { signed }, All, Scalar::Same),
            0b00110 => {
                let greater = LaneCompare::Greater { signed };
                (LaneOp::Compare(greater), All, Scalar::Whole)
            }
            0b00111 => {
                let greater = LaneCompare::GreaterOrEqual { signed };
                (LaneOp::Compare(greater), All, Scalar::Whole)
            }
            0b01000..=0b01011 => {
                let (saturate, round) = (opcode & 1 != 0, opcode & 2 != 0);
                let op = LaneOp::ShiftBy {
                    signed,
                    round,
                    saturate,
                };
                let scalar = if saturate {
                    Scalar::Same
                } else {
                    Scalar::Whole
                };
                (op, All, scalar)
            }
            0b01100 => (LaneOp::Maximum { signed }, Narrow, Scalar::None),
            0b01101 => (LaneOp::Minimum { signed }, Narrow, Scalar::None),
            0b01110 | 0b01111 => {
                let accumulate = opcode == 0b01111;
                let op = LaneOp::Difference { signed, accumulate };
                (op, Narrow, Scalar::None)
            }
            0b10000 => (pick(LaneOp::Add, LaneOp::Subtract), All, Scalar::Whole),
            0b10001 => {
                let compare = if unsigned {
                    LaneCompare::Equal
                } else {
                    LaneCompare::AnyBit
                };
                (LaneOp::Compare(compare), All, Scalar::Whole)
            }
            0b10010 => {
                let op = pick(LaneOp::MultiplyAdd, LaneOp::MultiplySubtract);
                (op, Narrow, Scalar::None)
            }
            0b10011 if unsigned => (LaneOp::MultiplyPolynomial, Byte, Scalar::None),
            0b10011 => (LaneOp::Multiply, Narrow, Scalar::None),
            0b10100 if size < 3 => return pair(PairOp::Maximum { signed }),
            0b10101 if size < 3 => return pair(PairOp::Minimum { signed }),
            0b10110 => {
                let op = LaneOp::DoublingHigh { round: unsigned };
                (op, Middle, Scalar::Same)
            }
            0b10111 if signed => return pair(PairOp::Add),
            _ => return None, // 浮動小数点
        };
        let exists = match sizes {
            All => true,
            Narrow => size < 3,
            Middle => matches!(size, 1 | 2),
            Byte => size == 0,
        };
        let shape = match scalar {
            _ if !self.scalar => !self.is_single(size),
            Scalar::None => false,
            Scalar::Whole => size == 3,
            Scalar::Same => true,
        };
        (exists && shape).then_some(Arithmetic::Binary {
            lanes: self.lanes(),
            size,
            op,
            rd: self.rd,
            rn: self.rn,
            rm: LaneOperand::Register(self.rm),
        })
    }

    fn two_registers(&self) -> Option<Arithmetic> {
        let (unsigned, signed, size) = (self.unsigned, !self.unsigned, self.size);
        let opcode = bits(self.word, 16, 12);
        let compare = |op| Some((LaneUnary::CompareZero(op), false));
        // 全ての大きさにある物と、スカラーの形も全ての大きさにあるか
        let unary = match (opcode, unsigned) {
            (0b00011, _) => Some((LaneUnary::Accumulate { signed }, true)),
            (0b00111, false) => Some((LaneUnary::Absolute { saturate: true }, true)),
            (0b00111, true) => Some((LaneUnary::Negate { saturate: true }, true)),
            (0b01000, false) => compare(ZeroCompare::Greater),
            (0b01000, true) => compare(ZeroCompare::GreaterOrEqual),
            (0b01001, false) => compare(ZeroCompare::Equal),
            (0b01001, true) => compare(ZeroCompare::LessOrEqual),
            (0b01010, false) => compare(ZeroCompare::Less),
            (0b01011, false) => Some((LaneUnary::Absolute { saturate: false }, false)),
            (0b01011, true) => Some((LaneUnary::Negate { saturate: false }, false)),
            _ => None,
        };
        let build = |op| Arithmetic::Unary {
            lanes: self.lanes(),
            size,
            op,
            rd: self.rd,
            rn: self.rn,
        };
        if let Some((op, every_scalar)) = unary {
            let exists = !self.is_single(size) && (!self.scalar || every_scalar || size == 3);
            return exists.then(|| build(op));
        }
        if size == 3 {
            return None;
        }
        let narrow = match (opcode, unsigned) {
            (0b10010, false) if !self.scalar => Some(NarrowOp::Truncate),
            (0b10010, true) => Some(NarrowOp::Saturate {
                from: true,
                to: false,
            }),
            (0b10100, _) => Some(NarrowOp::Saturate {
                from: signed,
                to: signed,
            }),
            _ => None,
        };
        if let Some(op) = narrow {
            return Some(Arithmetic::Narrow {
                result: self.part(),
                size,
                amount: 0,
                round: false,
                op,
                rd: self.rd,
                rn: self.rn,
            });
        }
        if self.scalar {
            return None;
        }
        match (opcode, unsigned) {
            (0b00010 | 0b00110, _) => Some(Arithmetic::AddPairs {
                q: self.q,
                size,
                signed,
                accumulate: opcode == 0b00110,
                rd: self.rd,
                rn: self.rn,
            }),
            (0b00100, false) => Some(build(LaneUnary::LeadingSigns)),
            (0b00100, true) => Some(build(LaneUnary::LeadingZeros)),
            (0b00101, false) if size == 0 => Some(build(LaneUnary::CountOnes)),
            (0b10011, true) => Some(Arithmetic::WidenShift {
                high: self.q,
                size,
                signed: false,
                amount: 8 << size,
                rd: self.rd,
                rn: self.rn,
            }),
            _ => None,
        }
    }

    fn across(&self) -> Option<Arithmetic> {
        let (signed, size) = (!self.unsigned, self.size);
        let opcode = bits(self.word, 16, 12);
        let op = match opcode {
            0b11011 if signed => AcrossOp::Add,
            0b00011 => AcrossOp::AddLong { signed },
            0b01010 => AcrossOp::Maximum { signed },
            0b11010 => AcrossOp::Minimum { signed },
            _ => return None,
        };
        let exists = if self.scalar {
            op == AcrossOp::Add && size == 3
        } else {
            size < 2 || size == 2 && self.q
        };
        exists.then_some(Arithmetic::Across {
            q: self.q,
            size,
            op,
            rd: self.rd,
            rn: self.rn,
        })
    }

    fn three_different(&self) -> Option<Arithmetic> {
        let (signed, size) = (!self.unsigned, self.size);
        if size == 3 {
            return None;
        }
        let opcode = bits(self.word, 15, 12);
        let op = match opcode {
            0b0100 | 0b0110 => {
                return (!self.scalar).then_some(Arithmetic::NarrowHigh {
                    high: self.q,
                    size,
                    sub: opcode == 0b0110,
                    round: self.unsigned,
                    rd: self.rd,
                    rn: self.rn,
                    rm: self.rm,
                });
            }
            0b0000 => WidenOp::Add,
            0b0001 => WidenOp::AddWide,
            0b0010 => WidenOp::Subtract,
            0b0011 => WidenOp::SubtractWide,
            0b0101 => WidenOp::Difference { accumulate: true },
            0b0111 => WidenOp::Difference { accumulate: false },
            0b1000 => WidenOp::MultiplyAdd,
            0b1010 => WidenOp::MultiplySubtract,
            0b1100 => WidenOp::Multiply,
            0b1001 => WidenOp::DoublingAdd,
            0b1011 => WidenOp::DoublingSubtract,
            0b1101 => WidenOp::Doubling,
            0b1110 => WidenOp::Polynomial,
            _ => return None,
        };
        let exists = match op {
            WidenOp::Doubling | WidenOp::DoublingAdd | WidenOp::DoublingSubtract => {
                signed && size > 0
            }
            // 8 バイトの要素は、暗号の拡張
            WidenOp::Polynomial => signed && size == 0 && !self.scalar,
            _ => !self.scalar,
        };
        exists.then_some(Arithmetic::Widen {
            source: self.part(),
            size,
            signed: signed && op != WidenOp::Polynomial,
            op,
            rd: self.rd,
            rn: self.rn,
            rm: LaneOperand::Register(self.rm),
        })
    }

    fn shift_immediate(&self) -> Option<Arithmetic> {
        let (unsigned, signed) = (self.unsigned, !self.unsigned);
        // 一番上の 1 のビットが要素の大きさを、残りがずらす量を表す
        let field = bits(self.word, 22, 16) as u8;
        let size = (field >> 3).checked_ilog2()? as u8; // 0 は、即値の命令
        let width = 8 << size;
        let (right, left) = (2 * width - field, field - width);
        let opcode = bits(self.word, 15, 11);
        let (rd, rn) = (self.rd, self.rn);
        let saturating = |from, to| (LaneShift::SaturatingLeft { from, to }, left);
        let (op, amount) = match (opcode, unsigned) {
            (0b00000 | 0b00010 | 0b00100 | 0b00110, _) => {
                let op = LaneShift::Right {
                    signed,
                    round: opcode & 4 != 0,
                    accumulate: opcode & 2 != 0,
                };
                (op, right)
            }
            (0b01000, true) => (LaneShift::InsertRight, right),
            (0b01010, false) => (LaneShift::Left, left),
            (0b01010, true) => (LaneShift::InsertLeft, left),
            (0b01100, true) => saturating(true, false),
            (0b01110, _) => saturating(signed, signed),
            (0b10000..=0b10011, _) if size < 3 => {
                let op = match (opcode & 2 != 0, unsigned) {
                    (true, _) => NarrowOp::Saturate {
                        from: signed,
                        to: signed,
                    },
                    (false, true) => NarrowOp::Saturate {
                        from: true,
                        to: false,
                    },
                    (false, false) if self.scalar => return None,
                    (false, false) => NarrowOp::Truncate,
                };
                return Some(Arithmetic::Narrow {
                    result: self.part(),
                    size,
                    amount: right,
                    round: opcode & 1 != 0,
                    op,
                    rd,
                    rn,
                });
            }
            (0b10100, _) if size < 3 && !self.scalar => {
                return Some(Arithmetic::WidenShift {
                    high: self.q,
                    size,
                    signed,
                    amount: left,
                    rd,
                    rn,
                });
            }
            _ => return None,
        };
        let every_scalar = matches!(op, LaneShift::SaturatingLeft { .. });
        let exists = !self.is_single(size) && (!self.scalar || every_scalar || size == 3);
        exists.then_some(Arithmetic::Shift {
            lanes: self.lanes(),
            size,
            op,
            amount,
            rd,
            rn,
        })
    }

    fn by_element(&self) -> Option<Arithmetic> {
        let (unsigned, signed, size) = (self.unsigned, !self.unsigned, self.size);
        let [h, l, m] = [11, 21, 20].map(|at| bits(self.word, at, at) as u8);
        let (register, index) = match size {
            1 => (self.rm & 15, h << 2 | l << 1 | m),
            2 => (self.rm, h << 1 | l),
            _ => return None,
        };
        let rm = LaneOperand::Element(Element {
            register,
            size,
            index,
        });
        let (rd, rn) = (self.rd, self.rn);
        let binary = |op| {
            Some(Arithmetic::Binary {
                lanes: self.lanes(),
                size,
                op,
                rd,
                rn,
                rm,
            })
        };
        let widen = |op| {
            Some(Arithmetic::Widen {
                source: self.part(),
                size,
                signed,
                op,
                rd,
                rn,
                rm,
            })
        };
        match bits(self.word, 15, 12) {
            0b0011 if signed => widen(WidenOp::DoublingAdd),
            0b0111 if signed => widen(WidenOp::DoublingSubtract),
            0b1011 if signed => widen(WidenOp::Doubling),
            0b1100 if signed => binary(LaneOp::DoublingHigh { round: false }),
            0b1101 if signed => binary(LaneOp::DoublingHigh { round: true }),
            _ if self.scalar => None,
            0b0000 if unsigned => binary(LaneOp::MultiplyAdd),
            0b0100 if unsigned => binary(LaneOp::MultiplySubtract),
            0b1000 if signed => binary(LaneOp::Multiply),
            0b0010 => widen(WidenOp::MultiplyAdd),
            0b0110 => widen(WidenOp::MultiplySubtract),
            0b1010 => widen(WidenOp::Multiply),
            0b1110 if size == 2 => Some(Arithmetic::Dot {
                q: self.q,
                signed,
                rd,
                rn,
                rm,
            }),
            _ => None,
        }
    }
}
