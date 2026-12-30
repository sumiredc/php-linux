//! 暗号の拡張。
//!
//! go-linux の `internal/translate/crypto.go` を手本にした (`LICENSE-go-linux`)。

use super::vector::register;
use super::*;

pub(super) fn crypto(word: u32) -> Option<Crypto> {
    let [rd, rn, rm, ra] = [RD, RN, RM, RA].map(|low| register(word, low));
    let is = |mask, value| word & mask == value;
    if is(0xffff_cc00, 0x4e28_4800) {
        let op = match bits(word, 13, 12) {
            0 => AesOp::Encrypt,
            1 => AesOp::Decrypt,
            2 => AesOp::MixColumns,
            _ => AesOp::InverseMixColumns,
        };
        return Some(Crypto::Aes { op, rd, rn });
    }
    if is(0xbfe0_fc00, 0x0ee0_e000) {
        let high = bit(word, 30);
        return Some(Crypto::Multiply { high, rd, rn, rm });
    }
    if is(0xffe0_8c00, 0x5e00_0000) {
        let sha1 = |op| Crypto::Sha1Hash { op, rd, rn, rm };
        let sha256 = |second| Crypto::Sha256Hash { second, rd, rn, rm };
        return Some(match bits(word, 14, 12) {
            0 => sha1(Sha1Op::Choose),
            1 => sha1(Sha1Op::Parity),
            2 => sha1(Sha1Op::Majority),
            3 => Crypto::Sha1Start { rd, rn, rm },
            4 => sha256(false),
            5 => sha256(true),
            6 => Crypto::Sha256Finish { rd, rn, rm },
            _ => return None,
        });
    }
    if is(0xffff_cc00, 0x5e28_0800) {
        return match bits(word, 13, 12) {
            0 => Some(Crypto::Sha1Rotate { rd, rn }),
            1 => Some(Crypto::Sha1Finish { rd, rn }),
            2 => Some(Crypto::Sha256Start { rd, rn }),
            _ => None,
        };
    }
    if is(0xffe0_f000, 0xce60_8000) {
        let sha512 = |second| Crypto::Sha512Hash { second, rd, rn, rm };
        return Some(match bits(word, 11, 10) {
            0 => sha512(false),
            1 => sha512(true),
            2 => Crypto::Sha512Finish { rd, rn, rm },
            _ => Crypto::RotateExclusiveOr { rd, rn, rm },
        });
    }
    if is(0xffff_fc00, 0xcec0_8000) {
        return Some(Crypto::Sha512Start { rd, rn });
    }
    if is(0xffe0_8000, 0xce00_0000) {
        return Some(Crypto::ExclusiveOr { rd, rn, rm, ra });
    }
    if is(0xffe0_8000, 0xce20_0000) {
        return Some(Crypto::ClearExclusiveOr { rd, rn, rm, ra });
    }
    let amount = bits(word, 15, 10) as u8;
    is(0xffe0_0000, 0xce80_0000).then_some(Crypto::ExclusiveOrRotate { rd, rn, rm, amount })
}
