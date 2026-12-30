//! スカラーの浮動小数点。
//!
//! go-linux の `internal/translate` の `x86fp.go` と `x86fpext.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 普通の値だけを SSE で計算する。次の物は、V レジスタを書く前に、その 1 命令を kwemu に任せる ([`Stub::Step`])。
//!
//! - 結果が NaN。選び方と符号、既定の NaN が ARM と違う
//! - 結果の絶対値が、正規化数の最小値。ARM は丸める前の値で、x86 は丸めた後の値で、アンダーフローを決める
//! - 整数に収まらない値
//! - FPCR の FZ が 1。半精度の変換では、AHP が 1 のときも
//!
//! 任せるまでに MXCSR に残した例外は、kwemu も必ず起こす物に限る。FPSR には後から消せないため、余計な例外を起こしうる
//! 計算の前に、値の範囲を確かめる。
//!
//! 丸めは、入るときに MXCSR に入れてある ([`mxcsr`])。値は `vectors` の欄から XMM に入れ、すぐに書き戻す。XMM を
//! 命令をまたいで使うことはない。

use super::integer::width;
use super::*;
use crate::insn::{BinaryOp, Float, Format, IntegerRegister, Place, Reg, Rounding, SignOp};
use crate::state::State;
use Gpr::{R9, Rax, Rcx, Rdx, Rsi};
use Precision::{Double, Single};
use Xmm::{Xmm0, Xmm1, Xmm2};

/// FPCR
pub(super) const FLUSH_TO_ZERO: i32 = 1 << 24;
const ALTERNATIVE_HALF: i32 = 1 << 26;
const ROUNDING: u32 = 22;

/// CPUID を、システムコールを絞る前に済ませる
pub fn detect_processor() {
    Processor::current();
}

/// 機械語に入る前に、ゲストの丸めを MXCSR に入れる値にする
pub fn set_rounding(state: &mut State) {
    state.mxcsr = mxcsr(state.fp_control).into();
}

/// 機械語から出た後に、起きた例外を FPSR に足す
pub fn collect_float_flags(state: &mut State) {
    state.fp_status |= fp_flags(state.mxcsr);
}

/// ゲストの FPCR の丸めを入れた MXCSR。フラグは空にする
pub(super) fn mxcsr(fpcr: u64) -> u32 {
    let rounding = match fpcr >> ROUNDING & 3 {
        0 => 0, // 一番近い値
        1 => 2, // 上
        2 => 1, // 下
        _ => 3, // 0
    };
    state::MXCSR_DEFAULT | rounding << 13
}

/// MXCSR に残ったフラグの、FPSR での形。非正規化数の印 (DE) は、ARM では FZ が 1 のときだけなので捨てる
pub(super) fn fp_flags(mxcsr: u64) -> u64 {
    mxcsr & 1 | mxcsr >> 1 & 0x1e
}

impl Processor {
    /// この命令の変換に要る物があるか
    pub fn supports(self, float: &Float) -> bool {
        match float {
            Float::MultiplyAdd { .. } => self.fma,
            Float::Convert {
                from: Format::Half, ..
            }
            | Float::Convert {
                to: Format::Half, ..
            } => self.f16c,
            Float::Round { .. } => self.sse4_1,
            Float::ToInteger {
                rounding, unsigned, ..
            } => self.sse4_1 || *rounding == Rounding::Zero && !unsigned,
            Float::Constant { .. }
            | Float::Sign { .. }
            | Float::FromGeneral { .. }
            | Float::ToGeneral { .. }
            | Float::Select { .. }
            | Float::Binary { .. }
            | Float::SquareRoot { .. }
            | Float::Compare { .. }
            | Float::CompareIf { .. }
            | Float::Convert { .. }
            | Float::FromInteger { .. }
            | Float::ToJavaScript { .. } => true,
        }
    }
}

fn precision(double: bool) -> Precision {
    if double { Double } else { Single }
}

/// `reg` の半分。V0 の番地は R9 にある
pub(super) fn vector(reg: u8, half: i32) -> Mem {
    pointed(R9, 16 * i32::from(reg) + 8 * half)
}

/// 正の `value` の、符号のビットを捨てて 1 ビット上げた形
fn magnitude(value: f64) -> u64 {
    value.to_bits() << 1
}

impl Builder {
    pub(super) fn float(&mut self, float: Float) {
        self.asm.load(R9, field(state::VECTOR_REGISTERS));
        match float {
            Float::Constant { rd, value } => {
                self.asm.set(Rax, value);
                self.write_vector(rd);
            }
            Float::Sign { double, op, rd, rn } => {
                self.read_vector(Rax, double, rn);
                match (op, double) {
                    (SignOp::Copy, _) => {}
                    (SignOp::Absolute, false) => {
                        self.asm.alu_immediate_32(AluOp::And, Rax, i32::MAX);
                    }
                    (SignOp::Negate, false) => {
                        self.asm.alu_immediate_32(AluOp::Xor, Rax, i32::MIN);
                    }
                    (SignOp::Absolute, true) => {
                        self.asm.set(Rcx, i64::MAX as u64);
                        self.asm.alu(AluOp::And, Rax, Rcx);
                    }
                    (SignOp::Negate, true) => self.negate(double),
                }
                self.write_vector(rd);
            }
            Float::FromGeneral { place, rd, rn } => {
                self.read(Rax, rn);
                match place {
                    Place::High64 => self.asm.store(vector(rd, 1), Rax),
                    Place::Low64 => self.write_vector(rd),
                    Place::Low32 => {
                        self.zero_extend(Rax);
                        self.write_vector(rd);
                    }
                }
            }
            Float::ToGeneral { place, rd, rn } => {
                match place {
                    Place::High64 => self.asm.load(Rax, vector(rn, 1)),
                    Place::Low64 => self.read_vector(Rax, true, rn),
                    Place::Low32 => self.read_vector(Rax, false, rn),
                }
                self.write(rd, Rax);
            }
            Float::Select {
                double,
                condition,
                rd,
                rn,
                rm,
            } => {
                self.read_vector(Rcx, double, rn);
                self.read_vector(Rsi, double, rm);
                match self.test(condition) {
                    Test::If(cond) => {
                        self.move_if(cond, Rsi, Rcx);
                        self.asm.copy(Rax, Rsi);
                    }
                    Test::Always => self.asm.copy(Rax, Rcx),
                    Test::Never => self.asm.copy(Rax, Rsi),
                }
                self.write_vector(rd);
            }
            Float::Binary {
                double,
                op,
                rd,
                rn,
                rm,
            } => {
                self.require_clear(FLUSH_TO_ZERO);
                self.arithmetic(double, op, vector(rn, 0), vector(rm, 0));
                self.write_vector(rd);
            }
            Float::SquareRoot { double, rd, rn } => {
                self.require_clear(FLUSH_TO_ZERO);
                self.square_root(double, vector(rn, 0));
                self.write_vector(rd);
            }
            Float::MultiplyAdd {
                double,
                negate_product,
                negate_addend,
                rd,
                rn,
                rm,
                ra,
            } => {
                self.require_clear(FLUSH_TO_ZERO);
                let negate = (negate_product, negate_addend);
                let [rn, rm, ra] = [rn, rm, ra].map(|reg| vector(reg, 0));
                self.multiply_add(double, negate, rn, rm, ra);
                self.write_vector(rd);
            }
            Float::Compare {
                double,
                signal,
                rn,
                rm,
            } => {
                self.require_clear(FLUSH_TO_ZERO);
                self.compare(double, signal, rn, rm);
                self.set_flags(Kind::Sub);
            }
            Float::CompareIf {
                double,
                signal,
                condition,
                otherwise,
                rn,
                rm,
            } => {
                self.require_clear(FLUSH_TO_ZERO);
                self.set_flags_if(condition, otherwise, |builder| {
                    builder.compare(double, signal, rn, Some(rm));
                });
            }
            Float::Convert { from, to, rd, rn } => {
                self.require_convertible(from, to);
                self.convert(from, to, vector(rn, 0));
                self.write_vector(rd);
            }
            Float::Round {
                double,
                rounding,
                exact,
                rd,
                rn,
            } => {
                self.require_clear(FLUSH_TO_ZERO);
                self.round_value(double, rounding, exact, vector(rn, 0));
                self.write_vector(rd);
            }
            Float::ToInteger {
                double,
                rounding,
                unsigned,
                sf,
                fraction,
                rd,
                rn,
            } => {
                self.require_clear(FLUSH_TO_ZERO);
                let source = vector(rn, 0);
                self.convert_to_integer(double, rounding, (unsigned, sf), fraction, source);
                match rd {
                    IntegerRegister::General(rd) => self.write_width(width(sf), rd, Rax),
                    IntegerRegister::Vector(rd) => self.write_vector(rd),
                }
            }
            Float::FromInteger {
                double,
                unsigned,
                sf,
                fraction,
                rd,
                rn,
            } => {
                match rn {
                    IntegerRegister::General(rn) => self.read(Rax, rn),
                    IntegerRegister::Vector(rn) => self.read_vector(Rax, sf, rn),
                }
                self.convert_from_integer(double, (unsigned, sf), fraction);
                self.write_vector(rd);
            }
            Float::ToJavaScript { rd, rn } => self.java_script_integer(rd, rn),
        }
    }

    /// 下位の `double` か 32 ビットを、ゼロ拡張して読む。フラグは変えない
    fn read_vector(&mut self, dst: Gpr, double: bool, reg: u8) {
        self.read_float(dst, double, vector(reg, 0));
    }

    fn read_float(&mut self, dst: Gpr, double: bool, mem: Mem) {
        self.asm.emit(Inst::Load {
            size: if double { Size::B8 } else { Size::B4 },
            extend: Extend::Zero,
            dst,
            mem,
        });
    }

    /// RAX を下位に書き、上位を 0 にする。RDX を使い、フラグは変えない
    fn write_vector(&mut self, reg: u8) {
        self.asm.store(vector(reg, 0), Rax);
        self.asm.set(Rdx, 0);
        self.asm.store(vector(reg, 1), Rdx);
    }

    pub(super) fn zero_extend(&mut self, reg: Gpr) {
        self.asm.emit(Inst::Move {
            width: Width::W32,
            dst: reg,
            src: reg,
        });
    }

    fn move_if(&mut self, cond: Cond, dst: Gpr, src: Gpr) {
        self.asm.emit(Inst::MoveIf {
            width: Width::W64,
            cond,
            dst,
            src,
        });
    }

    /// RAX の符号を変える。RCX を使う
    pub(super) fn negate(&mut self, double: bool) {
        self.asm.set(Rcx, sign_bit(double));
        self.asm.alu(AluOp::Xor, Rax, Rcx);
    }

    /// RDX を使う
    pub(super) fn load_float(&mut self, dst: Xmm, double: bool, mem: Mem) {
        self.read_float(Rdx, double, mem);
        self.asm.emit(Inst::GprToXmm {
            width: width(double),
            dst,
            src: Rdx,
        });
    }

    pub(super) fn operate(&mut self, double: bool, op: FloatOp, dst: Xmm, src: Xmm) {
        self.asm.emit(Inst::Float {
            precision: precision(double),
            op,
            dst,
            src,
        });
    }

    pub(super) fn compare_xmm(&mut self, double: bool, signal: bool, a: Xmm, b: Xmm) {
        self.asm.emit(Inst::CompareFloat {
            precision: precision(double),
            signal,
            a,
            b,
        });
    }

    /// `cond` なら、今の命令を kwemu に任せる。まだゲストの状態を書いていない所で使う
    fn step_if(&mut self, cond: Cond) {
        let site = self.asm.position();
        self.sites.push(Site {
            at: site,
            insn: self.current,
        });
        let jump = self.asm.jump_if(cond);
        self.cold.push_back(Cold::Step { jump, site });
    }

    /// FPCR の `bits` のどれかが 1 なら任せる。FPCR に書くとブロックが終わるため、続けて動く命令では 1 度でよい
    pub(super) fn require_clear(&mut self, bits: i32) {
        if self.known_clear & bits == bits {
            return;
        }
        self.asm.load(Rax, field(state::FP_CONTROL));
        self.asm.emit(Inst::TestImmediate {
            width: Width::W32,
            reg: Rax,
            imm: bits,
        });
        self.step_if(Cond::NotEqual);
        self.known_clear |= bits;
    }

    /// `reg` の絶対値が `limit` 以上か、NaN なら任せる。`limit` は `double` での値。RAX と RCX を使う
    pub(super) fn require_below(&mut self, double: bool, reg: Xmm, limit: f64) {
        self.take_float(double, reg);
        self.asm.shift_by(width(double), ShiftOp::Left, Rax, 1);
        let limit = if double {
            magnitude(limit)
        } else {
            u64::from((limit as f32).to_bits() << 1)
        };
        self.asm.set(Rcx, limit);
        self.asm.alu(AluOp::Cmp, Rax, Rcx);
        self.step_if(Cond::AboveOrEqual);
    }

    /// `reg` が NaN なら任せる
    fn require_number(&mut self, double: bool, reg: Xmm) {
        self.compare_xmm(double, false, reg, reg);
        self.step_if(Cond::Parity);
    }

    /// `src` を RAX に、ゼロ拡張して入れる
    pub(super) fn take_float(&mut self, double: bool, src: Xmm) {
        self.asm.emit(Inst::XmmToGpr {
            width: width(double),
            dst: Rax,
            src,
        });
    }

    /// XMM0 が NaN なら任せ、違えば RAX に入れる
    pub(super) fn take_number(&mut self, double: bool) {
        self.require_number(double, Xmm0);
        self.take_float(double, Xmm0);
    }

    /// 小さすぎて丸めることのある演算の、[`Builder::take_number`]。絶対値が正規化数の最小値のときも任せる。
    /// RCX と RDX を使う
    fn take_tiny(&mut self, double: bool) {
        self.take_number(double);
        self.asm.copy(Rcx, Rax);
        self.asm.shift_by(width(double), ShiftOp::Left, Rcx, 1);
        if double {
            self.asm.set(Rdx, magnitude(f64::MIN_POSITIVE));
            self.asm.alu(AluOp::Cmp, Rcx, Rdx);
        } else {
            let least = (f32::MIN_POSITIVE.to_bits() << 1) as i32;
            self.asm.alu_immediate_32(AluOp::Cmp, Rcx, least);
        }
        self.step_if(Cond::Equal);
    }

    // ここから先の計算は、V レジスタか要素を番地で受け取り、結果を RAX にゼロ拡張して入れる。FPCR は、先に
    // require_clear で確かめる。RAX、RCX、RDX、RSI の他の汎用レジスタは変えない

    /// RSI も使う
    pub(super) fn arithmetic(&mut self, double: bool, op: BinaryOp, rn: Mem, rm: Mem) {
        match op {
            BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply | BinaryOp::Divide => {
                self.load_float(Xmm0, double, rn);
                self.load_float(Xmm1, double, rm);
                let (op, tiny) = match op {
                    // 和と差は、非正規化数になるなら正確
                    BinaryOp::Add => (FloatOp::Add, false),
                    BinaryOp::Subtract => (FloatOp::Sub, false),
                    BinaryOp::Multiply => (FloatOp::Mul, true),
                    _ => (FloatOp::Div, true),
                };
                self.operate(double, op, Xmm0, Xmm1);
                if tiny {
                    self.take_tiny(double);
                } else {
                    self.take_number(double);
                }
            }
            BinaryOp::MultiplyNegate => {
                self.load_float(Xmm0, double, rn);
                self.load_float(Xmm1, double, rm);
                self.operate(double, FloatOp::Mul, Xmm0, Xmm1);
                self.take_tiny(double);
                self.negate(double);
            }
            BinaryOp::Maximum
            | BinaryOp::Minimum
            | BinaryOp::MaximumNumber
            | BinaryOp::MinimumNumber => {
                self.read_float(Rax, double, rn);
                self.read_float(Rcx, double, rm);
                self.extreme(double, op);
            }
        }
    }

    /// RAX と RCX の、大きい方か小さい方。RSI も使う
    pub(super) fn extreme(&mut self, double: bool, op: BinaryOp) {
        let larger = matches!(op, BinaryOp::Maximum | BinaryOp::MaximumNumber);
        for (dst, src) in [(Xmm0, Rax), (Xmm1, Rcx)] {
            self.asm.emit(Inst::GprToXmm {
                width: width(double),
                dst,
                src,
            });
        }
        // 等しいのは、同じビットか、+0 と -0 のとき
        self.asm.copy(Rsi, Rax);
        let both = if larger { AluOp::And } else { AluOp::Or };
        self.asm.alu(both, Rsi, Rcx);
        self.compare_xmm(double, false, Xmm0, Xmm1);
        self.step_if(Cond::Parity);
        let other = if larger { Cond::Below } else { Cond::Above };
        self.move_if(other, Rax, Rcx);
        self.move_if(Cond::Equal, Rax, Rsi);
    }

    pub(super) fn square_root(&mut self, double: bool, rn: Mem) {
        self.load_float(Xmm0, double, rn);
        self.operate(double, FloatOp::Sqrt, Xmm0, Xmm0);
        self.take_number(double);
    }

    /// `negate` は、積と `ra` の符号を変えるか
    pub(super) fn multiply_add(
        &mut self,
        double: bool,
        negate: (bool, bool),
        rn: Mem,
        rm: Mem,
        ra: Mem,
    ) {
        self.load_float(Xmm0, double, ra);
        self.load_float(Xmm1, double, rn);
        self.load_float(Xmm2, double, rm);
        self.fuse(double, negate);
        self.take_tiny(double);
    }

    /// XMM0 = ±XMM0 ± XMM1 × XMM2
    pub(super) fn fuse(&mut self, double: bool, (negate_product, negate_addend): (bool, bool)) {
        self.asm.emit(Inst::MultiplyAdd {
            precision: precision(double),
            negate_product,
            negate_addend,
            dst: Xmm0,
            a: Xmm1,
            b: Xmm2,
        });
    }

    pub(super) fn round_value(&mut self, double: bool, rounding: Rounding, exact: bool, rn: Mem) {
        self.load_float(Xmm0, double, rn);
        if rounding != Rounding::NearestAway {
            self.round(double, rounding, exact, Xmm0);
            return self.take_number(double);
        }
        // 無限大では、引き算が例外を起こす
        self.require_below(double, Xmm0, f64::INFINITY);
        self.round_away(double);
        // 0 の符号は丸めで変わるため、元の値から取る
        self.take_float(double, Xmm1);
        self.read_float(Rdx, double, rn);
        self.asm.set(Rcx, sign_bit(double));
        self.asm.alu(AluOp::Or, Rax, Rcx);
        self.asm.alu(AluOp::Xor, Rax, Rcx);
        self.asm.alu(AluOp::And, Rdx, Rcx);
        self.asm.alu(AluOp::Or, Rax, Rdx);
    }

    /// `rn` と `rm` (なければ 0.0) を比べ、ホストのフラグを [`Kind::Sub`] の NZCV にする。
    ///
    /// UCOMISD のフラグは、小さい、等しい、大きいで決まるが、NaN のときと NZCV への対応が、整数の引き算と違う。
    /// 1 と 0 の引き算に直す。NaN なら PF が立ち、決まった値を入れる。
    fn compare(&mut self, double: bool, signal: bool, rn: u8, rm: Option<u8>) {
        self.load_float(Xmm0, double, vector(rn, 0));
        match rm {
            Some(rm) => self.load_float(Xmm1, double, vector(rm, 0)),
            None => self.asm.emit(Inst::ClearXmm { reg: Xmm1 }),
        }
        self.asm.set(Rax, 0);
        self.asm.set(Rcx, 0);
        self.compare_xmm(double, signal, Xmm0, Xmm1);
        let ordered = self.asm.jump_if(Cond::NotParity);
        self.set_constant_flags(0b0011);
        let done = self.asm.jump();
        self.asm.patch_here(ordered);
        for (cond, dst) in [(Cond::Above, Rax), (Cond::Below, Rcx)] {
            self.asm.emit(Inst::SetIf { cond, dst });
        }
        self.asm.alu_width(Width::W32, AluOp::Cmp, Rax, Rcx);
        self.asm.patch_here(done);
    }

    /// FPCR が、[`Builder::convert`] で扱えない設定なら任せる
    pub(super) fn require_convertible(&mut self, from: Format, to: Format) {
        let half = from == Format::Half || to == Format::Half;
        self.require_clear(if half {
            FLUSH_TO_ZERO | ALTERNATIVE_HALF
        } else {
            FLUSH_TO_ZERO
        });
    }

    pub(super) fn convert(&mut self, from: Format, to: Format, rn: Mem) {
        let convert = |from, dst, src| Inst::ConvertFloat { from, dst, src };
        match (from, to) {
            (Format::Half, _) => {
                self.asm.emit(Inst::Load {
                    size: Size::B2,
                    extend: Extend::Zero,
                    dst: Rdx,
                    mem: rn,
                });
                self.asm.emit(Inst::GprToXmm {
                    width: Width::W32,
                    dst: Xmm0,
                    src: Rdx,
                });
                self.asm.emit(Inst::HalfToSingle {
                    dst: Xmm0,
                    src: Xmm0,
                });
                if to == Format::Double {
                    self.asm.emit(convert(Single, Xmm0, Xmm0));
                }
                self.take_number(to == Format::Double);
            }
            (Format::Single, Format::Double) => {
                self.load_float(Xmm0, false, rn);
                self.asm.emit(convert(Single, Xmm0, Xmm0));
                self.take_number(true);
            }
            (_, Format::Half) => {
                let double = from == Format::Double;
                self.load_float(Xmm0, double, rn);
                self.require_number(double, Xmm0);
                let mut single = Xmm0;
                if double {
                    // 単精度で表せなければ、2 回丸めることになる。そのときは半精度でも丸めが要り、起こした例外も同じ
                    self.asm.emit(Inst::ClearXmm { reg: Xmm1 });
                    self.asm.emit(convert(Double, Xmm1, Xmm0));
                    self.asm.emit(Inst::ClearXmm { reg: Xmm2 });
                    self.asm.emit(convert(Single, Xmm2, Xmm1));
                    self.compare_xmm(true, false, Xmm0, Xmm2);
                    self.step_if(Cond::NotEqual);
                    single = Xmm1;
                }
                self.asm.emit(Inst::SingleToHalf {
                    dst: Xmm0,
                    src: single,
                });
                self.asm.emit(Inst::XmmToGpr {
                    width: Width::W32,
                    dst: Rax,
                    src: Xmm0,
                });
                // 絶対値が、半精度の正規化数の最小値
                self.asm.copy(Rcx, Rax);
                self.asm.alu_immediate_32(AluOp::And, Rcx, 0x7fff);
                self.asm.alu_immediate_32(AluOp::Cmp, Rcx, 0x0400);
                self.step_if(Cond::Equal);
            }
            _ => {
                self.load_float(Xmm0, true, rn);
                self.asm.emit(convert(Double, Xmm0, Xmm0));
                self.take_tiny(false);
            }
        }
    }

    /// `reg` を整数に丸める。`exact` なら、値が変わったことを MXCSR に残す
    fn round(&mut self, double: bool, rounding: Rounding, exact: bool, reg: Xmm) {
        self.round_into(double, rounding, exact, reg, reg);
    }

    fn round_into(&mut self, double: bool, rounding: Rounding, exact: bool, dst: Xmm, src: Xmm) {
        self.asm.emit(Inst::RoundFloat {
            precision: precision(double),
            to: match rounding {
                Rounding::Nearest => RoundTo::Nearest,
                Rounding::Up => RoundTo::Up,
                Rounding::Down => RoundTo::Down,
                Rounding::Zero => RoundTo::Zero,
                Rounding::Current => RoundTo::Current,
                Rounding::NearestAway => panic!("ROUNDSD にない丸め"),
            },
            inexact: exact,
            dst,
            src,
        });
    }

    /// XMM0 を、中間なら 0 から遠い整数に丸め、XMM1 に入れる。0 の符号は決まらない。XMM2 を使う。
    ///
    /// t = trunc(x)、d = x - t、結果は t + trunc(2d)。どの計算も正確で、x が有限なら例外を起こさない
    fn round_away(&mut self, double: bool) {
        self.asm.emit(Inst::ClearXmm { reg: Xmm1 });
        self.round_into(double, Rounding::Zero, false, Xmm1, Xmm0);
        // 写す命令を持たないため、-(t - x) の代わりに、0 に x を足してから引く
        self.asm.emit(Inst::ClearXmm { reg: Xmm2 });
        self.operate(double, FloatOp::Add, Xmm2, Xmm0);
        self.operate(double, FloatOp::Sub, Xmm2, Xmm1);
        self.operate(double, FloatOp::Add, Xmm2, Xmm2);
        self.round(double, Rounding::Zero, false, Xmm2);
        self.operate(double, FloatOp::Add, Xmm1, Xmm2);
    }

    /// 収まらなければ任せる
    pub(super) fn convert_to_integer(
        &mut self,
        double: bool,
        rounding: Rounding,
        (unsigned, sf): (bool, bool),
        fraction: u8,
        rn: Mem,
    ) {
        self.load_float(Xmm0, double, rn);
        if !double {
            self.asm.emit(Inst::ConvertFloat {
                from: Single,
                dst: Xmm0,
                src: Xmm0,
            });
        }
        if fraction != 0 {
            // 掛けて溢れるのは、どの整数にも収まらない値だけ
            self.require_below(true, Xmm0, 2_f64.powi(100));
            self.load_constant(Xmm1, 2_f64.powi(fraction.into()));
            self.operate(true, FloatOp::Mul, Xmm0, Xmm1);
        }
        let to_integer = |width, src| Inst::DoubleToInteger {
            width,
            dst: Rax,
            src,
        };
        if rounding == Rounding::Zero && !unsigned {
            self.asm.emit(to_integer(width(sf), Xmm0));
            return self.require_not_least(sf);
        }
        // 丸めた値が収まると分かるまでは、値が変わったことを MXCSR に残さない
        if rounding == Rounding::NearestAway {
            self.round_away(true);
        } else {
            self.asm.emit(Inst::ClearXmm { reg: Xmm1 });
            self.round_into(true, rounding, false, Xmm1, Xmm0);
        }
        if unsigned {
            // 0 以上、2^32 か 2^63 未満。-0 と 2^63 以上も任せる
            self.asm.emit(Inst::XmmToGpr {
                width: Width::W64,
                dst: Rax,
                src: Xmm1,
            });
            let limit = 2_f64.powi(if sf { 63 } else { 32 });
            self.asm.set(Rcx, limit.to_bits());
            self.asm.alu(AluOp::Cmp, Rax, Rcx);
            self.step_if(Cond::AboveOrEqual);
            self.asm.emit(to_integer(Width::W64, Xmm1));
        } else {
            self.asm.emit(to_integer(width(sf), Xmm1));
            self.require_not_least(sf);
        }
        self.round(true, Rounding::Zero, true, Xmm0);
    }

    /// 収まらなかった印の、一番小さい整数なら任せる
    fn require_not_least(&mut self, sf: bool) {
        self.asm.emit(Inst::AluImmediate {
            width: width(sf),
            op: AluOp::Cmp,
            dst: Rax,
            imm: 1,
        });
        self.step_if(Cond::Overflow);
    }

    /// RDX を使う
    fn load_constant(&mut self, dst: Xmm, value: f64) {
        self.asm.set(Rdx, value.to_bits());
        self.asm.emit(Inst::GprToXmm {
            width: Width::W64,
            dst,
            src: Rdx,
        });
    }

    /// RAX の整数から
    pub(super) fn convert_from_integer(
        &mut self,
        double: bool,
        (unsigned, sf): (bool, bool),
        fraction: u8,
    ) {
        if !sf {
            if unsigned {
                self.zero_extend(Rax);
            } else {
                self.asm.emit(Inst::ExtendRegister {
                    size: Size::B4,
                    extend: Extend::Sign64,
                    dst: Rax,
                    src: Rax,
                });
            }
        } else if unsigned {
            self.asm.emit(Inst::Test {
                width: Width::W64,
                a: Rax,
                b: Rax,
            });
            self.step_if(Cond::Sign);
        }
        self.asm.emit(Inst::ClearXmm { reg: Xmm0 });
        self.asm.emit(Inst::IntegerToFloat {
            precision: precision(double),
            dst: Xmm0,
            src: Rax,
        });
        if fraction != 0 {
            // 指数だけが変わり、正確
            let scale = 2_f64.powi(-i32::from(fraction));
            if double {
                self.load_constant(Xmm1, scale);
            } else {
                self.asm.set(Rdx, u64::from((scale as f32).to_bits()));
                self.asm.emit(Inst::GprToXmm {
                    width: Width::W32,
                    dst: Xmm1,
                    src: Rdx,
                });
            }
            self.operate(double, FloatOp::Mul, Xmm0, Xmm1);
        }
        self.take_float(double, Xmm0);
    }

    fn java_script_integer(&mut self, rd: Reg, rn: u8) {
        self.require_clear(FLUSH_TO_ZERO);
        self.load_float(Xmm0, true, vector(rn, 0));
        self.asm.emit(Inst::DoubleToInteger {
            width: Width::W32,
            dst: Rax,
            src: Xmm0,
        });
        self.require_not_least(false);
        // 戻してビットが同じなら、値は変わっていない。-0 は違う
        self.asm.emit(Inst::ExtendRegister {
            size: Size::B4,
            extend: Extend::Sign64,
            dst: Rcx,
            src: Rax,
        });
        self.asm.emit(Inst::ClearXmm { reg: Xmm1 });
        self.asm.emit(Inst::IntegerToFloat {
            precision: Double,
            dst: Xmm1,
            src: Rcx,
        });
        self.asm.emit(Inst::XmmToGpr {
            width: Width::W64,
            dst: Rsi,
            src: Xmm1,
        });
        self.write_width(Width::W32, rd, Rax);
        self.asm.set(Rcx, 0);
        self.asm.alu(AluOp::Cmp, Rsi, Rdx);
        self.asm.emit(Inst::SetIf {
            cond: Cond::NotEqual,
            dst: Rcx,
        });
        self.asm.emit(Inst::Test {
            width: Width::W32,
            a: Rcx,
            b: Rcx,
        });
        self.set_flags(Kind::Logic);
    }

    /// 今の FPSR を RAX に入れる。RCX を使う
    pub(super) fn read_fpsr(&mut self) {
        let mem = field(state::MXCSR);
        self.asm.emit(Inst::StoreControl { mem });
        self.asm.emit(Inst::Load {
            size: Size::B4,
            extend: Extend::Zero,
            dst: Rax,
            mem,
        });
        self.asm.copy(Rcx, Rax);
        self.asm.alu_immediate_32(AluOp::And, Rax, 1);
        self.asm.shift_by(Width::W32, ShiftOp::LogicalRight, Rcx, 1);
        self.asm.alu_immediate_32(AluOp::And, Rcx, 0x1e);
        self.asm.alu(AluOp::Or, Rax, Rcx);
        self.asm.load(Rcx, field(state::FP_STATUS));
        self.asm.alu(AluOp::Or, Rax, Rcx);
    }
}

fn sign_bit(double: bool) -> u64 {
    if double { 1 << 63 } else { 1 << 31 }
}
