//! LD1〜LD4、ST1〜ST4、LD1R〜LD4R。
//!
//! go-linux の `internal/translate/vecstruct.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 全ての範囲を 1 度で照合し (`memory.rs`)、要素を 1 つずつ RDX で運ぶ。

use super::float::vector;
use super::memory::{data, size_of_log2};
use super::*;
use crate::insn::{Advance, Reg, Shape, Structure};
use Gpr::{R9, Rax, Rcx, Rdx};

impl Builder {
    pub(super) fn structure(&mut self, structure: Structure) {
        let Structure {
            load,
            shape,
            size,
            count,
            base,
            advance,
            ..
        } = structure;
        let address = self.held(Rax, base);
        self.check(address, structure.bytes().into(), !load);
        self.asm.load(R9, field(state::VECTOR_REGISTERS));
        let registers = (0..count).map(|number| structure.register(number));
        match shape {
            Shape::Whole { q } => {
                let halves = if q { 2 } else { 1 };
                for (number, register) in (0..).zip(registers) {
                    for half in 0..halves {
                        let at = 8 * (halves * number + half);
                        self.move_element(load, 3, vector(register, half), at);
                    }
                    if load && !q {
                        self.clear_high(register);
                    }
                }
            }
            Shape::Interleaved { q } => {
                let elements = (if q { 16 } else { 8 }) >> size;
                for index in 0..elements {
                    for (number, register) in (0..).zip(registers.clone()) {
                        let at = (index * i32::from(count) + number) << size;
                        self.move_element(load, size, lane(register, size, index), at);
                    }
                }
                if load && !q {
                    for register in registers {
                        self.clear_high(register);
                    }
                }
            }
            Shape::One { index } => {
                for (number, register) in (0..).zip(registers) {
                    let to = lane(register, size, index.into());
                    self.move_element(load, size, to, number << size);
                }
            }
            Shape::Replicate { q } => {
                for (number, register) in (0..).zip(registers) {
                    self.asm.emit(Inst::Load {
                        size: size_of_log2(size),
                        extend: Extend::Zero,
                        dst: Rdx,
                        mem: data(number << size),
                    });
                    self.repeat(size, Rdx);
                    self.fill(q, register, Rdx);
                }
            }
        }
        if let Some(advance) = advance {
            self.advance(base, address, advance, structure.bytes());
        }
    }

    /// `1 << size` バイトを、V レジスタの `register` と、照合した範囲の `at` バイト目の間で運ぶ
    fn move_element(&mut self, load: bool, size: u8, register: Mem, at: i32) {
        let size = size_of_log2(size);
        let (from, to) = if load {
            (data(at), register)
        } else {
            (register, data(at))
        };
        self.asm.emit(Inst::Load {
            size,
            extend: Extend::Zero,
            dst: Rdx,
            mem: from,
        });
        self.asm.emit(Inst::Store {
            size,
            mem: to,
            src: Rdx,
        });
    }

    /// `base` に、今の値の `address` から進めた番地を書く
    fn advance(&mut self, base: Reg, address: Gpr, advance: Advance, bytes: u8) {
        let result = self.result(Rax, base);
        match advance {
            Advance::Bytes => self.add(result, address, bytes.into()),
            Advance::Register(by) => {
                let by = self.held(Rcx, by);
                self.asm.emit(Inst::Address {
                    dst: result,
                    mem: Mem {
                        base: address,
                        index: Some((by, Scale::One)),
                        displacement: 0,
                    },
                });
            }
        }
        self.write(base, result);
    }
}

/// V レジスタの、`1 << size` バイトの要素の `index` 番目
fn lane(register: u8, size: u8, index: i32) -> Mem {
    pointed(R9, 16 * i32::from(register) + (index << size))
}
