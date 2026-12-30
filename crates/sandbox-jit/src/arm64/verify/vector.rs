//! ホストの V レジスタを使う命令の確認。
//!
//! 計算はどれも、ゲストに見せてよい値から、ゲストに見せてよい値を作る。確かめるのは、次の 2 つになる。
//!
//! - V0〜V7 の他に触らない。
//! - 全体を書いたレジスタだけを読む ([`Written`])。計算の結果は、いつも 128 ビットの全体を書く。前の値が残る命令
//!   ([`replaces`] が false) は、`rd` も読む。
//!
//! 変換器の [`crate::arm64::translate`] の表とは別に、逆の「前の値が残らない命令」を並べる。どちらかに書き漏らすと、
//! 変換したブロックを断るか、`rd` を余分に読むだけになり、残った値は漏れない。

use super::*;
use crate::arm64::registers::VECTORS;
use crate::insn::{
    AesOp, Arithmetic, Crypto, Element, ElementSource, Float, FloatLaneOp, FloatVector,
    IntegerRegister, LaneOp, LaneOperand, LaneShift, LaneUnary, Part, Place as GeneralPlace, Shape,
    Structure, Vector, VectorLogic, WidenOp,
};

/// このブロックで全体を書いた V レジスタ。番号ごとの 1 ビット
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Written(u8);

const _: () = assert!(VECTORS as u32 == u8::BITS);

impl Written {
    fn bit(register: u8) -> Checked<u8> {
        if register >= VECTORS {
            return Err(Reason::VectorRegister);
        }
        Ok(1 << register)
    }

    fn read(self, register: u8) -> Checked {
        if self.0 & Self::bit(register)? == 0 {
            return Err(Reason::VectorRegister);
        }
        Ok(())
    }

    fn write(&mut self, register: u8) -> Checked {
        self.0 |= Self::bit(register)?;
        Ok(())
    }

    /// 合流した 2 つの道の、どちらでも書いた物
    pub(super) fn common(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// 全体の読み書き。`load` なら、レジスタに書く
    pub(super) fn transfer<const N: usize>(&mut self, load: bool, registers: [u8; N]) -> Checked {
        registers.into_iter().try_for_each(|register| {
            if load {
                self.write(register)
            } else {
                self.read(register)
            }
        })
    }
}

/// 命令が触るレジスタ
#[derive(Default)]
struct Touched {
    vectors: [Option<u8>; 4],
    /// `vectors` の 1 つ目から続く数
    table: u8,
    general: Option<Reg>,
    result: Option<u8>,
    general_result: Option<Reg>,
}

impl Verifier<'_> {
    pub(super) fn vector(&mut self, insn: &Insn, state: &mut State) -> Checked {
        let touched = touched_by(insn)?;
        let mut vectors = touched.vectors.into_iter().flatten();
        if touched.table > 0 {
            let first = vectors.next().ok_or(Reason::Undecodable)?;
            // 31 の次は 0 に戻るが、そこまで進む前に断る
            (first..first + touched.table).try_for_each(|register| state.vectors.read(register))?;
        }
        vectors.try_for_each(|register| state.vectors.read(register))?;
        if let Some(reg) = touched.general {
            state.guest(reg)?;
        }
        if let Some(rd) = touched.result {
            if !replaces(insn) {
                state.vectors.read(rd)?;
            }
            state.vectors.write(rd)?;
        }
        if let Some(rd) = touched.general_result {
            let value = Value::Guest(self.fresh());
            state.write(rd, value)?;
        }
        Ok(())
    }

    /// 構造体の読み書き。照合したページの中の番地から、照合した大きさまでに、1 度に触る
    pub(super) fn structure(&mut self, structure: Structure, state: &mut State) -> Checked {
        let Structure {
            load,
            shape,
            first,
            count,
            base,
            advance: None,
            ..
        } = structure
        else {
            return Err(Reason::Access);
        };
        let Value::Pointer { last, half, .. } = state.value(base)? else {
            return Err(Reason::GuestAccess);
        };
        allows(load, half, structure.bytes().into(), last)?;
        for register in first..first + count {
            // 1 つの要素だけを読むと、他の要素が残る
            if !load || matches!(shape, Shape::One { .. }) {
                state.vectors.read(register)?;
            }
            if load {
                state.vectors.write(register)?;
            }
        }
        Ok(())
    }
}

fn operand(operand: LaneOperand) -> u8 {
    match operand {
        LaneOperand::Register(register) | LaneOperand::Element(Element { register, .. }) => {
            register
        }
    }
}

fn touched_by(insn: &Insn) -> Checked<Touched> {
    let vectors = |rd, [a, b, c]: [Option<u8>; 3]| Touched {
        vectors: [a, b, c, None],
        result: rd,
        ..Touched::default()
    };
    let one = |rd, rn| vectors(Some(rd), [Some(rn), None, None]);
    let two = |rd, rn, rm| vectors(Some(rd), [Some(rn), Some(rm), None]);
    let three = |rd, rn, rm, ra| vectors(Some(rd), [Some(rn), Some(rm), Some(ra)]);
    let from_general = |rd, rn| Touched {
        general: Some(rn),
        ..vectors(Some(rd), [None; 3])
    };
    let to_general = |rd, rn| Touched {
        general_result: Some(rd),
        ..vectors(None, [Some(rn), None, None])
    };
    Ok(match *insn {
        Insn::Float(float) => match float {
            // 変換器は、汎用レジスタで作る
            Float::Constant { .. } => return Err(Reason::Undecodable),
            Float::Sign { rd, rn, .. }
            | Float::SquareRoot { rd, rn, .. }
            | Float::Convert { rd, rn, .. }
            | Float::Round { rd, rn, .. } => one(rd, rn),
            Float::Select { rd, rn, rm, .. } | Float::Binary { rd, rn, rm, .. } => two(rd, rn, rm),
            Float::MultiplyAdd { rd, rn, rm, ra, .. } => three(rd, rn, rm, ra),
            Float::Compare { rn, rm, .. } => vectors(None, [Some(rn), rm, None]),
            Float::CompareIf { rn, rm, .. } => vectors(None, [Some(rn), Some(rm), None]),
            Float::FromGeneral { rd, rn, .. } => from_general(rd, rn),
            Float::ToGeneral { rd, rn, .. } | Float::ToJavaScript { rd, rn } => to_general(rd, rn),
            Float::ToInteger { rd, rn, .. } => match rd {
                IntegerRegister::General(rd) => to_general(rd, rn),
                IntegerRegister::Vector(rd) => one(rd, rn),
            },
            Float::FromInteger { rd, rn, .. } => match rn {
                IntegerRegister::General(rn) => from_general(rd, rn),
                IntegerRegister::Vector(rn) => one(rd, rn),
            },
        },
        Insn::Vector(vector) => match vector {
            Vector::Constant { .. } | Vector::ChangeBits { .. } => return Err(Reason::Undecodable),
            Vector::Duplicate { rd, from, .. }
            | Vector::Insert {
                to: Element { register: rd, .. },
                from,
            } => match from {
                ElementSource::General(rn) => from_general(rd, rn),
                ElementSource::Element(from) => one(rd, from.register),
            },
            Vector::Scalar { rd, from } => one(rd, from.register),
            Vector::ToGeneral { rd, from, .. } => to_general(rd, from.register),
            Vector::Not { rd, rn, .. }
            | Vector::Reverse { rd, rn, .. }
            | Vector::ReverseBits { rd, rn, .. } => one(rd, rn),
            Vector::Logic { rd, rn, rm, .. }
            | Vector::Extract { rd, rn, rm, .. }
            | Vector::Permute { rd, rn, rm, .. } => two(rd, rn, rm),
            Vector::Lookup {
                count, rd, rn, rm, ..
            } => Touched {
                table: count,
                ..two(rd, rn, rm)
            },
            Vector::Arithmetic(arithmetic) => match arithmetic {
                Arithmetic::Binary { rd, rn, rm, .. }
                | Arithmetic::Widen { rd, rn, rm, .. }
                | Arithmetic::Dot { rd, rn, rm, .. } => two(rd, rn, operand(rm)),
                Arithmetic::Pairwise { rd, rn, rm, .. }
                | Arithmetic::NarrowHigh { rd, rn, rm, .. } => two(rd, rn, rm),
                Arithmetic::Unary { rd, rn, .. }
                | Arithmetic::Shift { rd, rn, .. }
                | Arithmetic::AddPairs { rd, rn, .. }
                | Arithmetic::Across { rd, rn, .. }
                | Arithmetic::WidenShift { rd, rn, .. }
                | Arithmetic::Narrow { rd, rn, .. } => one(rd, rn),
            },
        },
        Insn::FloatVector(vector) => match vector {
            FloatVector::Binary { rd, rn, rm, .. } => two(rd, rn, operand(rm)),
            FloatVector::Pairwise { rd, rn, rm, .. } => two(rd, rn, rm),
            FloatVector::Across { rd, rn, .. }
            | FloatVector::Unary { rd, rn, .. }
            | FloatVector::Lengthen { rd, rn, .. }
            | FloatVector::Shorten { rd, rn, .. } => one(rd, rn),
        },
        Insn::Crypto(crypto) => match crypto {
            Crypto::Aes { rd, rn, .. }
            | Crypto::Sha1Rotate { rd, rn }
            | Crypto::Sha1Finish { rd, rn }
            | Crypto::Sha256Start { rd, rn }
            | Crypto::Sha512Start { rd, rn } => one(rd, rn),
            Crypto::Multiply { rd, rn, rm, .. }
            | Crypto::Sha1Hash { rd, rn, rm, .. }
            | Crypto::Sha1Start { rd, rn, rm }
            | Crypto::Sha256Hash { rd, rn, rm, .. }
            | Crypto::Sha256Finish { rd, rn, rm }
            | Crypto::Sha512Hash { rd, rn, rm, .. }
            | Crypto::Sha512Finish { rd, rn, rm }
            | Crypto::RotateExclusiveOr { rd, rn, rm }
            | Crypto::ExclusiveOrRotate { rd, rn, rm, .. } => two(rd, rn, rm),
            Crypto::ExclusiveOr { rd, rn, rm, ra }
            | Crypto::ClearExclusiveOr { rd, rn, rm, ra } => three(rd, rn, rm, ra),
        },
        _ => return Err(Reason::Undecodable),
    })
}

/// `rd` の前の値が、結果に関わらない。確かな物だけを並べる
fn replaces(insn: &Insn) -> bool {
    match insn {
        Insn::Float(float) => !matches!(
            float,
            Float::FromGeneral {
                place: GeneralPlace::High64,
                ..
            }
        ),
        Insn::Vector(vector) => match vector {
            Vector::Logic { op, .. } => matches!(
                op,
                VectorLogic::And
                    | VectorLogic::AndNot
                    | VectorLogic::Or
                    | VectorLogic::OrNot
                    | VectorLogic::Xor
            ),
            Vector::Lookup { keep, .. } => !keep,
            Vector::Duplicate { .. }
            | Vector::Scalar { .. }
            | Vector::Not { .. }
            | Vector::Reverse { .. }
            | Vector::ReverseBits { .. }
            | Vector::Extract { .. }
            | Vector::Permute { .. } => true,
            Vector::Arithmetic(arithmetic) => arithmetic_replaces(arithmetic),
            _ => false,
        },
        Insn::FloatVector(vector) => match vector {
            FloatVector::Binary { op, .. } => matches!(
                op,
                FloatLaneOp::Basic(_)
                    | FloatLaneOp::Difference
                    | FloatLaneOp::MultiplyExtended
                    | FloatLaneOp::Compare { .. }
                    | FloatLaneOp::ReciprocalStep
                    | FloatLaneOp::ReciprocalRootStep
            ),
            FloatVector::Pairwise { .. }
            | FloatVector::Across { .. }
            | FloatVector::Unary { .. }
            | FloatVector::Lengthen { .. } => true,
            FloatVector::Shorten { high, .. } => !high,
        },
        Insn::Crypto(crypto) => matches!(
            crypto,
            Crypto::Aes {
                op: AesOp::MixColumns | AesOp::InverseMixColumns,
                ..
            } | Crypto::Multiply { .. }
                | Crypto::Sha1Rotate { .. }
                | Crypto::RotateExclusiveOr { .. }
                | Crypto::ExclusiveOrRotate { .. }
                | Crypto::ExclusiveOr { .. }
                | Crypto::ClearExclusiveOr { .. }
        ),
        _ => false,
    }
}

fn arithmetic_replaces(arithmetic: &Arithmetic) -> bool {
    match arithmetic {
        Arithmetic::Binary { op, .. } => matches!(
            op,
            LaneOp::HalvingAdd { .. }
                | LaneOp::HalvingSubtract { .. }
                | LaneOp::SaturatingAdd { .. }
                | LaneOp::SaturatingSubtract { .. }
                | LaneOp::Compare(_)
                | LaneOp::ShiftBy { .. }
                | LaneOp::Maximum { .. }
                | LaneOp::Minimum { .. }
                | LaneOp::Difference {
                    accumulate: false,
                    ..
                }
                | LaneOp::Add
                | LaneOp::Subtract
                | LaneOp::Multiply
                | LaneOp::MultiplyPolynomial
                | LaneOp::DoublingHigh { .. }
        ),
        Arithmetic::Unary { op, .. } => !matches!(op, LaneUnary::Accumulate { .. }),
        Arithmetic::Shift { op, .. } => matches!(
            op,
            LaneShift::Right {
                accumulate: false,
                ..
            } | LaneShift::Left
                | LaneShift::SaturatingLeft { .. }
        ),
        Arithmetic::AddPairs { accumulate, .. } => !accumulate,
        Arithmetic::Pairwise { .. } | Arithmetic::Across { .. } | Arithmetic::WidenShift { .. } => {
            true
        }
        Arithmetic::Widen { op, .. } => matches!(
            op,
            WidenOp::Add
                | WidenOp::AddWide
                | WidenOp::Subtract
                | WidenOp::SubtractWide
                | WidenOp::Difference { accumulate: false }
                | WidenOp::Multiply
                | WidenOp::Doubling
                | WidenOp::Polynomial
        ),
        Arithmetic::Narrow { result, .. } => *result != Part::High,
        Arithmetic::NarrowHigh { high, .. } => !high,
        Arithmetic::Dot { .. } => false,
    }
}
