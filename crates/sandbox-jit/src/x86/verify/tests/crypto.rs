//! 解釈器 ([`super::machine`]) の、暗号の命令の意味。Intel の仕様書から書いた。

use crate::x86::{AesOp, Sha256Op};

/// GF(2^8) の積。多項式は x^8 + x^4 + x^3 + x + 1
fn product(a: u8, b: u8) -> u8 {
    let (mut a, mut result) = (a, 0);
    for bit in 0..8 {
        if b >> bit & 1 == 1 {
            result ^= a;
        }
        a = a << 1 ^ if a >> 7 == 1 { 0x1b } else { 0 };
    }
    result
}

fn substitute(value: u8) -> u8 {
    let inverse = (0..=u8::MAX)
        .find(|other| product(value, *other) == 1)
        .unwrap_or(0);
    (0..5).fold(0x63, |all, by| all ^ inverse.rotate_left(by))
}

/// 列ごとに 4 バイトずつ並ぶ状態の、列に行列を掛ける
fn mix(state: [u8; 16], row: [u8; 4]) -> [u8; 16] {
    std::array::from_fn(|at| {
        (0..4).fold(0, |all, from| {
            all ^ product(state[at / 4 * 4 + from], row[(from + 4 - at % 4) % 4])
        })
    })
}

pub fn aes(op: AesOp, dst: u128, src: u128) -> u128 {
    let state = dst.to_le_bytes();
    // `row` 行を、左に `row` 列ずらす
    let shifted = |at: usize, back: bool| {
        let (row, column) = (at % 4, at / 4);
        let from = if back { column + 4 - row } else { column + row };
        state[from % 4 * 4 + row]
    };
    let encrypted: [u8; 16] = std::array::from_fn(|at| substitute(shifted(at, false)));
    let result = match op {
        AesOp::Encrypt => mix(encrypted, [2, 3, 1, 1]),
        AesOp::EncryptLast => encrypted,
        AesOp::DecryptLast => std::array::from_fn(|at| {
            let value = shifted(at, true);
            (0..=u8::MAX)
                .find(|from| substitute(*from) == value)
                .unwrap()
        }),
        AesOp::InverseMix => {
            return u128::from_le_bytes(mix(src.to_le_bytes(), [14, 11, 13, 9]));
        }
    };
    u128::from_le_bytes(result) ^ src
}

pub fn carryless(a: u128, b: u128) -> u128 {
    let (a, b) = (a as u64, b as u64);
    (0..64)
        .filter(|bit| b >> bit & 1 == 1)
        .fold(0, |all, bit| all ^ u128::from(a) << bit)
}

fn words(value: u128) -> [u32; 4] {
    std::array::from_fn(|at| (value >> (32 * at)) as u32)
}

fn joined(words: [u32; 4]) -> u128 {
    (0..4).fold(0, |all, at| all | u128::from(words[at]) << (32 * at))
}

/// `input` は XMM0
pub fn sha256(op: Sha256Op, dst: u128, src: u128, input: u128) -> u128 {
    let big = |value: u32, by: [u32; 3]| {
        by.into_iter()
            .fold(0, |all, by| all ^ value.rotate_right(by))
    };
    let small = |value: u32, a, b, c| value.rotate_right(a) ^ value.rotate_right(b) ^ value >> c;
    let ([w0, w1, w2, w3], other) = (words(dst), words(src));
    match op {
        Sha256Op::Rounds => {
            let [mut h, mut g, mut d, mut c] = [w0, w1, w2, w3];
            let [mut f, mut e, mut b, mut a] = other;
            for round in &words(input)[..2] {
                let choice = e & f ^ !e & g;
                let first = [choice, big(e, [6, 11, 25]), *round, h]
                    .into_iter()
                    .fold(0, u32::wrapping_add);
                let majority = a & b ^ a & c ^ b & c;
                let second = majority.wrapping_add(big(a, [2, 13, 22]));
                (h, g, f, e) = (g, f, e, d.wrapping_add(first));
                (d, c, b, a) = (c, b, a, first.wrapping_add(second));
            }
            joined([f, e, b, a])
        }
        Sha256Op::Start => {
            let next = [w1, w2, w3, other[0]];
            joined(std::array::from_fn(|at| {
                words(dst)[at].wrapping_add(small(next[at], 7, 18, 3))
            }))
        }
        Sha256Op::Finish => {
            let sigma = |value| small(value, 17, 19, 10);
            let w16 = w0.wrapping_add(sigma(other[2]));
            let w17 = w1.wrapping_add(sigma(other[3]));
            let w18 = w2.wrapping_add(sigma(w16));
            joined([w16, w17, w18, w3.wrapping_add(sigma(w17))])
        }
    }
}
