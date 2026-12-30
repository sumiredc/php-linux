//! 暗号の拡張。
//!
//! go-linux の `internal/translate/crypto.go` を手本にした (`LICENSE-go-linux`)。
//!
//! AES は AES-NI、PMULL は PCLMULQDQ、SHA256 は SHA-NI で計算し、ホストの CPU になければ kwemu に任せる。残りは
//! 汎用レジスタで計算する。
//!
//! 作業用のレジスタは RAX、RCX、RDX、RSI、RDI、R8、R9 (V0 の番地)、XMM0〜XMM2。

use super::float::vector as half_of;
use super::*;
use crate::insn::{AesOp as GuestAes, Crypto, Sha1Op};
use Gpr::{R8, R9, Rax, Rcx, Rdi, Rdx, Rsi};
use Xmm::{Xmm0, Xmm1, Xmm2};

impl Processor {
    /// この命令の変換に要る物があるか
    pub(super) fn supports_crypto(self, crypto: &Crypto) -> bool {
        self.aes && self.pclmulqdq && self.sha || self.can_run(|builder| builder.crypto(*crypto))
    }
}

/// 32 ビットの要素
fn word(reg: u8, index: i32) -> Mem {
    pointed(R9, 16 * i32::from(reg) + 4 * index)
}

/// 右に回した値と、ずらした値 (`Err`) の排他的論理和
type Sigma = [Result<u8, u8>; 3];

const SHA512_BIG_0: Sigma = [Ok(28), Ok(34), Ok(39)];
const SHA512_BIG_1: Sigma = [Ok(14), Ok(18), Ok(41)];
const SHA512_SMALL_0: Sigma = [Ok(1), Ok(8), Err(7)];
const SHA512_SMALL_1: Sigma = [Ok(19), Ok(61), Err(6)];

impl Builder {
    pub(super) fn crypto(&mut self, crypto: Crypto) {
        self.asm.load(R9, field(state::VECTOR_REGISTERS));
        match crypto {
            Crypto::Aes { op, rd, rn } => self.aes(op, rd, rn),
            Crypto::Multiply { high, rd, rn, rm } => {
                for (dst, reg) in [(Xmm0, rn), (Xmm1, rm)] {
                    self.asm.load(Rax, half_of(reg, high.into()));
                    self.put_xmm(dst, Rax);
                }
                self.asm.emit(Inst::CarrylessMultiply {
                    dst: Xmm0,
                    src: Xmm1,
                });
                self.store_xmm(rd, Xmm0);
            }
            Crypto::Sha1Hash { op, rd, rn, rm } => self.sha1_hash(op, rd, rn, rm),
            Crypto::Sha1Rotate { rd, rn } => {
                self.load_word(Rax, word(rn, 0));
                self.asm.shift_by(Width::W32, ShiftOp::RotateLeft, Rax, 30);
                self.fill(false, rd, Rax);
            }
            Crypto::Sha1Start { rd, rn, rm } => {
                self.asm.load(Rax, half_of(rd, 1));
                self.asm.load(Rcx, half_of(rn, 0));
                for (half, reg) in [(0, Rax), (1, Rcx)] {
                    for other in [rd, rm] {
                        self.asm.load(Rdx, half_of(other, half));
                        self.asm.alu(AluOp::Xor, reg, Rdx);
                    }
                }
                self.store_halves(rd, Rax, Rcx);
            }
            Crypto::Sha1Finish { rd, rn } => self.sha1_finish(rd, rn),
            Crypto::Sha256Hash { second, rd, rn, rm } => self.sha256_hash(second, rd, rn, rm),
            Crypto::Sha256Start { rd, rn } => {
                self.load_whole(Xmm0, rd);
                self.load_whole(Xmm1, rn);
                self.sha256(Sha256Op::Start, Xmm0, Xmm1);
                self.store_xmm(rd, Xmm0);
            }
            Crypto::Sha256Finish { rd, rn, rm } => {
                // rn の上位の 3 つの上に、rm の一番下を置く
                self.asm.load(Rcx, half_of(rn, 1));
                self.asm.load(Rdx, half_of(rm, 0));
                self.asm.emit(Inst::ShiftRightDouble {
                    width: Width::W64,
                    dst: Rcx,
                    high: Rdx,
                    count: 32,
                });
                self.asm.load(Rax, word(rn, 1));
                self.put_xmm(Xmm0, Rax);
                self.put_xmm(Xmm1, Rcx);
                self.shuffle(ShuffleOp::JoinLow, Xmm0, Xmm1);
                self.load_whole(Xmm1, rd);
                self.asm.emit(Inst::Packed {
                    op: PackedOp::Add,
                    lane: Lane::Doubleword,
                    dst: Xmm0,
                    src: Xmm1,
                });
                self.load_whole(Xmm1, rm);
                self.sha256(Sha256Op::Finish, Xmm0, Xmm1);
                self.store_xmm(rd, Xmm0);
            }
            Crypto::Sha512Hash { second, rd, rn, rm } => {
                if second {
                    self.sha512_second(rd, rn, rm);
                } else {
                    self.sha512_first(rd, rn, rm);
                }
            }
            Crypto::Sha512Start { rd, rn } => {
                self.asm.load(Rsi, half_of(rd, 1));
                self.asm.load(Rdi, half_of(rn, 0));
                for (half, from) in [(0, Rsi), (1, Rdi)] {
                    self.sigma(SHA512_SMALL_0, from);
                    self.asm.load(Rcx, half_of(rd, half));
                    self.asm.alu(AluOp::Add, Rax, Rcx);
                    self.asm.store(half_of(rd, half), Rax);
                }
            }
            Crypto::Sha512Finish { rd, rn, rm } => self.each_whole_half(rd, |builder, half| {
                builder.asm.load(Rsi, half_of(rn, half));
                builder.sigma(SHA512_SMALL_1, Rsi);
                for other in [rd, rm] {
                    builder.asm.load(Rcx, half_of(other, half));
                    builder.asm.alu(AluOp::Add, Rax, Rcx);
                }
            }),
            Crypto::ExclusiveOr { rd, rn, rm, ra } => self.each_whole_half(rd, |builder, half| {
                builder.asm.load(Rax, half_of(rn, half));
                for other in [rm, ra] {
                    builder.asm.load(Rcx, half_of(other, half));
                    builder.asm.alu(AluOp::Xor, Rax, Rcx);
                }
            }),
            Crypto::ClearExclusiveOr { rd, rn, rm, ra } => {
                self.each_whole_half(rd, |builder, half| {
                    builder.asm.load(Rax, half_of(ra, half));
                    builder.asm.unary(Width::W64, UnaryOp::Not, Rax);
                    for (op, other) in [(AluOp::And, rm), (AluOp::Xor, rn)] {
                        builder.asm.load(Rcx, half_of(other, half));
                        builder.asm.alu(op, Rax, Rcx);
                    }
                });
            }
            Crypto::RotateExclusiveOr { rd, rn, rm } => {
                self.each_whole_half(rd, |builder, half| {
                    builder.asm.load(Rax, half_of(rm, half));
                    builder
                        .asm
                        .shift_by(Width::W64, ShiftOp::RotateLeft, Rax, 1);
                    builder.asm.load(Rcx, half_of(rn, half));
                    builder.asm.alu(AluOp::Xor, Rax, Rcx);
                })
            }
            Crypto::ExclusiveOrRotate { rd, rn, rm, amount } => {
                self.each_whole_half(rd, |builder, half| {
                    builder.asm.load(Rax, half_of(rn, half));
                    builder.asm.load(Rcx, half_of(rm, half));
                    builder.asm.alu(AluOp::Xor, Rax, Rcx);
                    builder.rotate_right(Rax, amount);
                });
            }
        }
    }

    /// `value` が RAX に作る、同じ位置の半分だけから決まる値を、`rd` のそれぞれの半分に書く
    fn each_whole_half(&mut self, rd: u8, value: impl Fn(&mut Self, i32)) {
        for half in 0..2 {
            value(self, half);
            self.asm.store(half_of(rd, half), Rax);
        }
    }

    fn store_halves(&mut self, rd: u8, low: Gpr, high: Gpr) {
        self.asm.store(half_of(rd, 0), low);
        self.asm.store(half_of(rd, 1), high);
    }

    /// RAX と XMM2 を使う
    fn load_whole(&mut self, dst: Xmm, reg: u8) {
        self.load_xmm(dst, Xmm2, half_of(reg, 0), half_of(reg, 1));
    }

    /// RAX と RCX を使い、`src` は壊れる
    fn store_xmm(&mut self, rd: u8, src: Xmm) {
        self.split_xmm(Rax, Rcx, src);
        self.store_halves(rd, Rax, Rcx);
    }

    fn load_word(&mut self, dst: Gpr, mem: Mem) {
        self.asm.emit(Inst::Load {
            size: Size::B4,
            extend: Extend::Zero,
            dst,
            mem,
        });
    }

    fn rotate_right(&mut self, reg: Gpr, amount: u8) {
        if amount > 0 {
            self.asm
                .shift_by(Width::W64, ShiftOp::RotateRight, reg, amount);
        }
    }

    fn aes(&mut self, op: GuestAes, rd: u8, rn: u8) {
        let aes = |op, src| Inst::Aes { op, dst: Xmm0, src };
        let whole = matches!(op, GuestAes::Encrypt | GuestAes::Decrypt);
        for (half, reg) in [(0, Rax), (1, Rcx)] {
            self.asm.load(reg, half_of(rn, half));
            if whole {
                self.asm.load(Rdx, half_of(rd, half));
                self.asm.alu(AluOp::Xor, reg, Rdx);
            }
        }
        self.put_xmm(Xmm0, Rax);
        self.put_xmm(Xmm1, Rcx);
        self.shuffle(ShuffleOp::JoinLow, Xmm0, Xmm1);
        // 鍵は先に混ぜてあるため、最後に混ぜる鍵を 0 にする
        self.asm.emit(Inst::ClearXmm { reg: Xmm1 });
        match op {
            GuestAes::Encrypt => self.asm.emit(aes(AesOp::EncryptLast, Xmm1)),
            GuestAes::Decrypt => self.asm.emit(aes(AesOp::DecryptLast, Xmm1)),
            GuestAes::MixColumns => {
                // AESENC の他の変換を、AESDECLAST で先に打ち消す
                self.asm.emit(aes(AesOp::DecryptLast, Xmm1));
                self.asm.emit(aes(AesOp::Encrypt, Xmm1));
            }
            GuestAes::InverseMixColumns => self.asm.emit(aes(AesOp::InverseMix, Xmm0)),
        }
        self.store_xmm(rd, Xmm0);
    }

    /// 5 つの値を汎用レジスタに置き、1 回ごとに役割をずらす
    fn sha1_hash(&mut self, op: Sha1Op, rd: u8, rn: u8, rm: u8) {
        let mut values = [Rcx, Rdx, Rsi, Rdi];
        let mut last = R8;
        for (index, reg) in (0..).zip(values) {
            self.load_word(reg, word(rd, index));
        }
        self.load_word(last, word(rn, 0));
        let alu = |builder: &mut Self, op, dst, src| {
            builder.asm.alu_width(Width::W32, op, dst, src);
        };
        for index in 0..4 {
            let [a, b, c, d] = values;
            // last += f(b, c, d)
            match op {
                Sha1Op::Choose => {
                    self.asm.copy(Rax, c);
                    alu(self, AluOp::Xor, Rax, d);
                    alu(self, AluOp::And, Rax, b);
                    alu(self, AluOp::Xor, Rax, d);
                }
                Sha1Op::Parity => {
                    self.asm.copy(Rax, b);
                    alu(self, AluOp::Xor, Rax, c);
                    alu(self, AluOp::Xor, Rax, d);
                }
                Sha1Op::Majority => {
                    // (b & c) と (b ^ c) & d は、同じビットが 1 にならない
                    self.asm.copy(Rax, b);
                    alu(self, AluOp::And, Rax, c);
                    alu(self, AluOp::Add, last, Rax);
                    self.asm.copy(Rax, b);
                    alu(self, AluOp::Xor, Rax, c);
                    alu(self, AluOp::And, Rax, d);
                }
            }
            alu(self, AluOp::Add, last, Rax);
            self.asm.copy(Rax, a);
            self.asm.shift_by(Width::W32, ShiftOp::RotateLeft, Rax, 5);
            alu(self, AluOp::Add, last, Rax);
            self.load_word(Rax, word(rm, index));
            alu(self, AluOp::Add, last, Rax);
            self.asm.shift_by(Width::W32, ShiftOp::RotateLeft, b, 30);
            values = [last, a, b, c];
            last = d;
        }
        for (index, reg) in (0..).zip(values) {
            self.asm.emit(Inst::Store {
                size: Size::B4,
                mem: word(rd, index),
                src: reg,
            });
        }
    }

    /// rd ^ (rn を 32 ビット下げた値) の各要素を左に 1 回し、一番上には、一番下を左に 2 回した値も混ぜる
    fn sha1_finish(&mut self, rd: u8, rn: u8) {
        for (index, reg) in (0..).zip([Rcx, Rdx, Rsi, Rdi]) {
            self.load_word(reg, word(rd, index));
            if index < 3 {
                self.load_word(Rax, word(rn, index + 1));
                self.asm.alu_width(Width::W32, AluOp::Xor, reg, Rax);
            }
            self.asm.shift_by(Width::W32, ShiftOp::RotateLeft, reg, 1);
        }
        self.asm.copy(Rax, Rcx);
        self.asm.shift_by(Width::W32, ShiftOp::RotateLeft, Rax, 1);
        self.asm.alu_width(Width::W32, AluOp::Xor, Rdi, Rax);
        for (index, reg) in (0..).zip([Rcx, Rdx, Rsi, Rdi]) {
            self.asm.emit(Inst::Store {
                size: Size::B4,
                mem: word(rd, index),
                src: reg,
            });
        }
    }

    fn sha256(&mut self, op: Sha256Op, dst: Xmm, src: Xmm) {
        self.asm.emit(Inst::Sha256 { op, dst, src });
    }

    /// SHA256RNDS2 は、上の要素から a、b、e、f と c、d、g、h の順に並べた 2 つを使う。2 回進めた後は、前の a、b、e、f が
    /// 新しい c、d、g、h になる
    fn sha256_hash(&mut self, second: bool, rd: u8, rn: u8, rm: u8) {
        let (low, high) = if second { (rn, rd) } else { (rd, rn) };
        let swap = |builder: &mut Self, reg| {
            builder
                .asm
                .shift_by(Width::W64, ShiftOp::RotateLeft, reg, 32);
        };
        // XMM1 = abef、XMM2 = cdgh。XMM0 は、上位を作る途中に使う
        for (half, dst) in [(0, Xmm1), (1, Xmm2)] {
            self.asm.load(Rax, half_of(high, half));
            self.asm.load(Rcx, half_of(low, half));
            swap(self, Rax);
            swap(self, Rcx);
            self.put_xmm(dst, Rax);
            self.put_xmm(Xmm0, Rcx);
            self.shuffle(ShuffleOp::JoinLow, dst, Xmm0);
        }
        for (half, state, other) in [(0, Xmm2, Xmm1), (1, Xmm1, Xmm2)] {
            self.asm.load(Rax, half_of(rm, half));
            self.put_xmm(Xmm0, Rax);
            self.sha256(Sha256Op::Rounds, state, other);
        }
        // XMM1 = abef、XMM2 = cdgh
        for (reg, from) in [(Rax, Xmm1), (Rcx, Xmm2)] {
            if !second {
                self.shuffle(ShuffleOp::JoinHigh, from, from);
            }
            self.take_xmm(reg, from);
            swap(self, reg);
        }
        self.store_halves(rd, Rax, Rcx);
    }

    /// RAX = Σ(`from`)。RCX を使う
    fn sigma(&mut self, parts: Sigma, from: Gpr) {
        for (number, part) in parts.into_iter().enumerate() {
            let reg = if number == 0 { Rax } else { Rcx };
            self.asm.copy(reg, from);
            let (op, amount) = match part {
                Ok(amount) => (ShiftOp::RotateRight, amount),
                Err(amount) => (ShiftOp::LogicalRight, amount),
            };
            self.asm.shift_by(Width::W64, op, reg, amount);
            if number > 0 {
                self.asm.alu(AluOp::Xor, Rax, Rcx);
            }
        }
    }

    /// `rm` の上位が e、下位が f、`rn` の下位が g、上位が h、`rd` は h と d に足す入力。2 回分の、Σ1 と Ch の和
    fn sha512_first(&mut self, rd: u8, rn: u8, rm: u8) {
        // RSI = 選ぶ値、RDX と RDI = 選ばれる値
        self.asm.load(Rsi, half_of(rm, 1));
        self.asm.load(Rdx, half_of(rn, 0));
        self.asm.load(Rdi, half_of(rn, 1));
        self.sha512_choose(half_of(rd, 1));
        self.asm.copy(R8, Rax);
        // 1 回目の結果に、rm の下位を足した物が、2 回目の e になる
        self.asm.load(Rcx, half_of(rm, 0));
        self.asm.copy(Rdx, Rsi);
        self.asm.copy(Rsi, Rax);
        self.asm.alu(AluOp::Add, Rsi, Rcx);
        self.asm.load(Rdi, half_of(rn, 0));
        self.sha512_choose(half_of(rd, 0));
        self.store_halves(rd, Rax, R8);
    }

    /// RAX = Σ1(RSI) + (RSI のビットが 1 なら RDX、0 なら RDI) + `add`。RCX と RDI を使う
    fn sha512_choose(&mut self, add: Mem) {
        self.sigma(SHA512_BIG_1, Rsi);
        self.asm.copy(Rcx, Rdx);
        self.asm.alu(AluOp::Xor, Rcx, Rdi);
        self.asm.alu(AluOp::And, Rcx, Rsi);
        self.asm.alu(AluOp::Xor, Rcx, Rdi);
        self.asm.alu(AluOp::Add, Rax, Rcx);
        self.asm.load(Rcx, add);
        self.asm.alu(AluOp::Add, Rax, Rcx);
    }

    /// `rm` が a、b、`rn` の下位が c。2 回分の、Σ0 と Maj の和
    fn sha512_second(&mut self, rd: u8, rn: u8, rm: u8) {
        self.asm.load(Rsi, half_of(rm, 0));
        self.asm.load(Rdx, half_of(rm, 1));
        self.asm.load(Rdi, half_of(rn, 0));
        self.sha512_majority(half_of(rd, 1));
        self.asm.copy(R8, Rax);
        self.asm.copy(Rdi, Rsi);
        self.asm.copy(Rsi, Rax);
        self.sha512_majority(half_of(rd, 0));
        self.store_halves(rd, Rax, R8);
    }

    /// RAX = Σ0(RSI) + (RSI、RDX、RDI の多数決) + `add`。RCX を使う
    fn sha512_majority(&mut self, add: Mem) {
        self.sigma(SHA512_BIG_0, Rsi);
        // (x & y) + ((x ^ y) & z)。同じビットが 1 にならない
        self.asm.copy(Rcx, Rdx);
        self.asm.alu(AluOp::And, Rcx, Rdi);
        self.asm.alu(AluOp::Add, Rax, Rcx);
        self.asm.copy(Rcx, Rdx);
        self.asm.alu(AluOp::Xor, Rcx, Rdi);
        self.asm.alu(AluOp::And, Rcx, Rsi);
        self.asm.alu(AluOp::Add, Rax, Rcx);
        self.asm.load(Rcx, add);
        self.asm.alu(AluOp::Add, Rax, Rcx);
    }
}
