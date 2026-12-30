//! ベクトルの移動、並べ替え、論理演算と、構造体の読み書き。
//!
//! go-linux の `internal/translate` の `x86simd.go`、`advsimd.go`、`vecstruct.go` を手本にした
//! (`LICENSE-go-linux`)。

use super::*;

/// 整数の計算 ([`super::arithmetic`]) と、浮動小数点の演算は None にする
pub(super) fn vector(word: u32) -> Option<Vector> {
    let q = bit(word, 30);
    let size = bits(word, 23, 22) as u8;
    let (rd, rn, rm) = (register(word, RD), register(word, RN), register(word, RM));
    // 命令の種類を決めるビットだけを残す
    let is = |mask, value| word & mask == value;
    if is(0xffe0_fc00, 0x5e00_0400) {
        let from = element(word, rn)?;
        return Some(Vector::Scalar { rd, from });
    }
    if bit(word, 31) || bit(word, 28) {
        return None;
    }
    if is(0x1f20_fc00, 0x0e20_1c00) {
        let op = match (bit(word, 29), size) {
            (false, 0) => VectorLogic::And,
            (false, 1) => VectorLogic::AndNot,
            (false, 2) => VectorLogic::Or,
            (false, _) => VectorLogic::OrNot,
            (true, 0) => VectorLogic::Xor,
            (true, 1) => VectorLogic::Select,
            (true, 2) => VectorLogic::InsertTrue,
            (true, _) => VectorLogic::InsertFalse,
        };
        return Some(Vector::Logic { q, op, rd, rn, rm });
    }
    if is(0x1ff8_0c00, 0x0f00_0400) {
        return immediate(word, q, rd);
    }
    if is(0x1fe0_8400, 0x0e00_0400) {
        return copy(word, q, rd, rn);
    }
    if is(0x3fe0_8c00, 0x0e00_0000) {
        return Some(Vector::Lookup {
            q,
            keep: bit(word, 12),
            count: bits(word, 14, 13) as u8 + 1,
            rd,
            rn,
            rm,
        });
    }
    if is(0x3f20_8c00, 0x0e00_0800) {
        let op = match bits(word, 13, 12) {
            1 => PermuteOp::Unzip,
            2 => PermuteOp::Transpose,
            3 => PermuteOp::Zip,
            _ => return None,
        };
        return (size < 3 || q).then_some(Vector::Permute {
            q,
            op,
            second: bit(word, 14),
            size,
            rd,
            rn,
            rm,
        });
    }
    if is(0x3fe0_8400, 0x2e00_0000) {
        let start = bits(word, 14, 11) as u8;
        return (start < 8 || q).then_some(Vector::Extract {
            q,
            rd,
            rn,
            rm,
            start,
        });
    }
    if is(0x3fff_fc00, 0x2e20_5800) {
        return Some(Vector::Not { q, rd, rn });
    }
    if is(0x3fff_fc00, 0x2e60_5800) {
        return Some(Vector::ReverseBits { q, rd, rn });
    }
    let container = match word & 0x3f3f_fc00 {
        0x0e20_0800 => 3,
        0x2e20_0800 => 2,
        0x0e20_1800 => 1,
        _ => return None,
    };
    (size < container).then_some(Vector::Reverse {
        q,
        size,
        container,
        rd,
        rn,
    })
}

pub(super) fn register(word: u32, low: u32) -> u8 {
    bits(word, low + 4, low) as u8
}

/// `register` の、imm5 の欄が指す要素。一番下の 1 のビットが大きさを、その上が番号を表す
fn element(word: u32, register: u8) -> Option<Element> {
    let field = bits(word, 20, 16) as u8;
    let size = field.trailing_zeros() as u8;
    (size < 4).then(|| Element {
        register,
        size,
        index: field >> (size + 1),
    })
}

/// DUP、INS、UMOV、SMOV
fn copy(word: u32, q: bool, rd: u8, rn: u8) -> Option<Vector> {
    let to = element(word, rd)?;
    let from = Element { register: rn, ..to };
    let general = ElementSource::General(reg(word, RN));
    let kind = bits(word, 14, 11);
    if bit(word, 29) {
        let index = kind as u8 >> to.size;
        let from = ElementSource::Element(Element { index, ..from });
        return q.then_some(Vector::Insert { to, from });
    }
    let size = to.size;
    match kind {
        0 | 1 if size < 3 || q => Some(Vector::Duplicate {
            q,
            size,
            rd,
            from: if kind == 0 {
                ElementSource::Element(from)
            } else {
                general
            },
        }),
        3 if q => Some(Vector::Insert { to, from: general }),
        5 if size < if q { 3 } else { 2 } => Some(Vector::ToGeneral {
            signed: true,
            sf: q,
            rd: reg(word, RD),
            from,
        }),
        7 if q == (size == 3) => Some(Vector::ToGeneral {
            signed: false,
            sf: q,
            rd: reg(word, RD),
            from,
        }),
        _ => None,
    }
}

/// MOVI、MVNI、ORR、BIC、FMOV の即値
fn immediate(word: u32, q: bool, rd: u8) -> Option<Vector> {
    let invert = bit(word, 29);
    let mode = bits(word, 15, 12);
    let imm = u64::from(bits(word, 18, 16) << 5 | bits(word, 9, 5));
    let words = |value: u64| value | value << 32;
    let halves = |value: u64| words(value | value << 16);
    let value = match mode >> 1 {
        shift @ 0..4 => words(imm << (8 * shift)),
        shift @ 4..6 => halves(imm << (8 * (shift - 4))),
        6 if mode & 1 == 0 => words(imm << 8 | 0xff),
        6 => words(imm << 16 | 0xffff),
        _ => {
            let value = match (mode & 1, invert) {
                (0, false) => halves(imm | imm << 8),
                // ビットごとに 1 バイト
                (0, true) => (0..8)
                    .filter(|at| imm >> at & 1 == 1)
                    .fold(0, |all, at| all | 0xff << (8 * at)),
                (_, false) => words(float_constant(false, imm as u32)),
                (_, true) if q => float_constant(true, imm as u32),
                _ => return None,
            };
            return Some(Vector::Constant { q, rd, value });
        }
    };
    Some(if mode & 1 == 1 && mode < 12 {
        Vector::ChangeBits {
            q,
            clear: invert,
            rd,
            value,
        }
    } else {
        Vector::Constant {
            q,
            rd,
            value: if invert { !value } else { value },
        }
    })
}

pub(super) fn structure(word: u32) -> Option<Structure> {
    if bit(word, 31) {
        return None;
    }
    let q = bit(word, 30);
    let post = bit(word, 23);
    let load = bit(word, 22);
    let single = bit(word, 24);
    let step = bit(word, 21);
    // 書き戻しのない形の Rm の欄と、複数の形のビット 21 は、使われない
    if !post && bits(word, 20, 16) != 0 || !single && step {
        return None;
    }
    let field = bits(word, 11, 10) as u8;
    let (shape, size, count) = if single {
        let opcode = bits(word, 15, 13);
        let selected = bit(word, 12);
        let index = u8::from(q) << 3 | u8::from(selected) << 2 | field;
        let (shape, size) = match (opcode >> 1, field) {
            (0, _) => (Shape::One { index }, 0),
            (1, 0 | 2) => (Shape::One { index: index >> 1 }, 1),
            (2, 0) => (Shape::One { index: index >> 2 }, 2),
            (2, 1) if !selected => (Shape::One { index: index >> 3 }, 3),
            (3, _) if load && !selected => (Shape::Replicate { q }, field),
            _ => return None,
        };
        let count = (opcode as u8 & 1) << 1 | u8::from(step);
        (shape, size, count + 1)
    } else {
        let (whole, count) = match bits(word, 15, 12) {
            0 => (false, 4),
            2 => (true, 4),
            4 => (false, 3),
            6 => (true, 3),
            7 => (true, 1),
            8 => (false, 2),
            10 => (true, 2),
            _ => return None,
        };
        if whole {
            (Shape::Whole { q }, field, count)
        } else if field == 3 && !q {
            return None;
        } else {
            (Shape::Interleaved { q }, field, count)
        }
    };
    let advance = post.then(|| match reg(word, RM) {
        Reg::Zr => Advance::Bytes,
        reg => Advance::Register(reg),
    });
    Some(Structure {
        load,
        shape,
        size,
        first: register(word, RD),
        count,
        base: reg_or_sp(word, RN),
        advance,
    })
}
