//! ゲストの NZCV。
//!
//! go-linux の `internal/translate/x86flags.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 状態の欄 ([`state::FLAGS`]) では、LAHF と SETO AL の結果と同じ形で持つ。C は、引き算の CF (借り) に合わせて
//! 逆にする。欄から戻したフラグは、ゲストのどの条件にとっても、比較の直後と同じになる。
//!
//! ブロックの中では、フラグを作った命令の後、ホストのフラグに置いたままにする ([`Builder::pending`])。ホストの
//! フラグを変える物の前か、ブロックを出る前に、まだ読まれうるなら状態に書く ([`Builder::flush`])。

use super::*;
use crate::insn::{
    Condition, Data, Float, FloatLaneUnary, FloatVector, LogicOp, Operand, Reg, Shift, SignOp,
    SystemRegister, SystemValue,
};

// C は x86 の引き算の CF (ARM の逆) で持つ
const HOST_N: u32 = 15;
const HOST_Z: u32 = 14;
const HOST_C: u32 = 8;
const HOST_V: u32 = 0;
const HOST_BITS: i32 = 1 << HOST_N | 1 << HOST_Z | 1 << HOST_C | 1 << HOST_V;

const GUEST_C: u32 = 29;
const GUEST_BITS: i32 = 15 << 28;

/// 掛け算で、ビットをまとめて動かす。C は、どちらの向きでも別に反転する。関係のない積のビットは、欲しい所に重ならず、
/// 桁上がりもしない
const TO_GUEST: u64 = 1 << (30 - HOST_Z) | 1 << (GUEST_C - HOST_C) | 1 << (28 - HOST_V);
/// ビット 3〜0 にずらした NZCV から
const TO_HOST: u64 = 1 << (HOST_Z - 2) | 1 << (HOST_C - 1) | 1 << HOST_V;

/// `kw_regs` の NZCV を、[`state::FLAGS`] の形にする。
pub fn pack_flags(nzcv: u32) -> u64 {
    ((u64::from(nzcv >> 28) ^ 1 << 1) * TO_HOST) & HOST_BITS as u64
}

/// [`pack_flags`] の逆。NZCV の他のビットは 0 になる
pub fn unpack_flags(flags: u64) -> u32 {
    ((flags & HOST_BITS as u64) * TO_GUEST) as u32 & GUEST_BITS as u32 ^ 1 << GUEST_C
}

/// ホストのフラグが、ゲストの何の結果か
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// C = CF
    Add,
    /// C = !CF
    Sub,
    /// C = V = 0
    Logic,
}

/// ゲストの条件の、ホストのフラグでの表し方
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Test {
    If(Cond),
    Always,
    Never,
}

/// 命令がフラグをどう使うか
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    /// 前のフラグが要るか、ブロックを出る。状態に書いておく
    Stored,
    /// ホストのフラグを変えない
    Kept,
    /// 保留したフラグを、変える前に読む
    Read,
    /// ゲストのフラグを全て書き、前の値は読まない
    Set,
    /// ホストのフラグだけを変え、ブロックの中に残る
    Lost,
}

fn flags_use(insn: &Insn) -> Use {
    match insn {
        Insn::Nop
        | Insn::Address { .. }
        | Insn::ClearExclusive
        | Insn::ReadSystem { rt: Reg::Zr, .. } => Use::Kept,
        Insn::BranchIf { .. } => Use::Read,
        Insn::ReadSystem { value, .. } => match value {
            SystemValue::Register(SystemRegister::Flags) => Use::Read,
            SystemValue::Counter => Use::Lost,
            SystemValue::Constant(_) | SystemValue::Register(SystemRegister::ThreadPointer) => {
                Use::Kept
            }
            SystemValue::Register(SystemRegister::Fpcr | SystemRegister::Fpsr) => Use::Stored,
        },
        Insn::WriteSystem { register, .. } => match register {
            SystemRegister::Flags => Use::Set,
            SystemRegister::ThreadPointer => Use::Kept,
            SystemRegister::Fpcr | SystemRegister::Fpsr => Use::Stored,
        },
        Insn::Data(data) => match data {
            Data::Select { .. } | Data::CompareIf { .. } => Use::Read,
            Data::AddSubCarry { set_flags, .. } => {
                if *set_flags {
                    Use::Read
                } else {
                    Use::Stored
                }
            }
            Data::AddSub {
                set_flags: true, ..
            }
            | Data::Logic {
                set_flags: true, ..
            } => Use::Set,
            Data::Move { .. } => Use::Kept,
            data if is_copy(data) => Use::Kept,
            _ => Use::Lost,
        },
        Insn::Float(float) => match float {
            Float::Select { .. } => Use::Read,
            Float::Constant { .. }
            | Float::FromGeneral { .. }
            | Float::ToGeneral { .. }
            | Float::Sign {
                op: SignOp::Copy, ..
            } => Use::Kept,
            Float::Sign { .. } => Use::Lost,
            // 途中で kwemu に任せるときに、前のフラグが状態にあるようにする。比較も同じ
            _ => Use::Stored,
        },
        Insn::Vector(vector) => {
            if vector::keeps_flags(vector) {
                Use::Kept
            } else {
                Use::Lost
            }
        }
        // 他は、スカラーと同じく、途中で kwemu に任せることがある
        Insn::FloatVector(FloatVector::Unary {
            op: FloatLaneUnary::Sign(_),
            ..
        })
        | Insn::Crypto(_) => Use::Lost,
        _ => Use::Stored,
    }
}

/// レジスタの値の写し (ORR Rd, XZR, Rm)
fn is_copy(data: &Data) -> bool {
    matches!(
        data,
        Data::Logic {
            op: LogicOp::Or,
            invert: false,
            set_flags: false,
            rn: Reg::Zr,
            operand: Operand::Shifted {
                shift: Shift::Left,
                amount: 0,
                ..
            },
            ..
        }
    )
}

/// 読まれる前に、必ず書き直されるか
fn is_dead(rest: &[Insn]) -> bool {
    let next = rest
        .iter()
        .map(flags_use)
        .find(|each| !matches!(each, Use::Kept | Use::Lost));
    next == Some(Use::Set)
}

/// `kind` の結果のフラグで、ゲストの条件を表す。None なら、1 つの条件では表せない ([`Kind::Add`] の HI と LS)
pub(super) fn test_of(kind: Kind, condition: Condition) -> Option<Test> {
    let positive = condition & 1 == 0;
    // C = V = 0 では成り立たない条件と、その逆
    let never = if positive { Test::Never } else { Test::Always };
    let (holds, fails) = match condition >> 1 {
        0 => (Cond::Equal, Cond::NotEqual),
        1 => match kind {
            Kind::Add => (Cond::Below, Cond::AboveOrEqual),
            Kind::Sub => (Cond::AboveOrEqual, Cond::Below),
            Kind::Logic => return Some(never),
        },
        2 => (Cond::Sign, Cond::NotSign),
        3 if kind == Kind::Logic => return Some(never),
        3 => (Cond::Overflow, Cond::NotOverflow),
        4 => match kind {
            Kind::Add => return None,
            Kind::Sub => (Cond::Above, Cond::BelowOrEqual),
            Kind::Logic => return Some(never),
        },
        5 => (Cond::GreaterOrEqual, Cond::Less),
        6 => (Cond::Greater, Cond::LessOrEqual),
        // AL と NV は、どちらも常に成り立つ
        _ => return Some(Test::Always),
    };
    Some(Test::If(if positive { holds } else { fails }))
}

fn inverse(cond: Cond) -> Cond {
    match cond {
        Cond::Overflow => Cond::NotOverflow,
        Cond::NotOverflow => Cond::Overflow,
        Cond::Below => Cond::AboveOrEqual,
        Cond::AboveOrEqual => Cond::Below,
        Cond::Equal => Cond::NotEqual,
        Cond::NotEqual => Cond::Equal,
        Cond::BelowOrEqual => Cond::Above,
        Cond::Above => Cond::BelowOrEqual,
        Cond::Sign => Cond::NotSign,
        Cond::NotSign => Cond::Sign,
        Cond::Parity => Cond::NotParity,
        Cond::NotParity => Cond::Parity,
        Cond::Less => Cond::GreaterOrEqual,
        Cond::GreaterOrEqual => Cond::Less,
        Cond::LessOrEqual => Cond::Greater,
        Cond::Greater => Cond::LessOrEqual,
    }
}

impl Builder {
    /// `insns` の最初の命令を変換する前に、保留したフラグを、要るなら状態に書く。
    pub(super) fn settle_flags_for(&mut self, insns: &[Insn]) {
        match flags_use(&insns[0]) {
            Use::Kept | Use::Read => {}
            Use::Set => self.pending = None,
            Use::Lost if is_dead(&insns[1..]) => self.pending = None,
            Use::Lost | Use::Stored => self.flush(),
        }
    }

    /// 今のホストのフラグが、ゲストの NZCV になった。
    pub(super) fn set_flags(&mut self, kind: Kind) {
        self.pending = Some(kind);
        // 次の命令の課金が、ホストのフラグを壊す
        if self.metered {
            self.flush();
        }
    }

    /// 保留したフラグがあれば、状態に書く。RAX を使い、その下位 16 ビットは、書いた値になる。
    pub(super) fn flush(&mut self) {
        let Some(kind) = self.pending.take() else {
            return;
        };
        if kind != Kind::Sub {
            self.asm.emit(Inst::ComplementCarry);
        }
        self.asm.emit(Inst::FlagsToAh);
        self.asm.emit(Inst::SetIf {
            cond: Cond::Overflow,
            dst: Gpr::Rax,
        });
        self.store_flags();
    }

    fn store_flags(&mut self) {
        self.asm.emit(Inst::Store {
            size: Size::B2,
            mem: field(state::FLAGS),
            src: Gpr::Rax,
        });
    }

    fn load_flags(&mut self, dst: Gpr) {
        self.asm.emit(Inst::Load {
            size: Size::B2,
            extend: Extend::Zero,
            dst,
            mem: field(state::FLAGS),
        });
    }

    /// RAX の値を、[`Kind::Sub`] のホストのフラグにする。
    fn restore_flags(&mut self) {
        // V が 1 なら、1 + 127 が符号付きの 8 ビットを超え、OF が立つ
        self.asm.emit(Inst::AddAl { imm: 0x7f });
        self.asm.emit(Inst::AhToFlags);
    }

    /// ホストのフラグから、`condition` を確かめられるようにする。RAX を使う。
    pub(super) fn test(&mut self, condition: Condition) -> Test {
        if condition >= 14 {
            return Test::Always;
        }
        let kind = self.pending.unwrap_or_else(|| {
            self.load_flags(Gpr::Rax);
            self.restore_flags();
            Kind::Sub
        });
        test_of(kind, condition).unwrap_or_else(|| {
            self.asm.emit(Inst::ComplementCarry);
            self.pending = Some(Kind::Sub);
            test_of(Kind::Sub, condition).expect("引き算では、全ての条件を表せる")
        })
    }

    /// `condition` が成り立てば `compare` が作る ([`Kind::Sub`] の) フラグを、違えば `otherwise` をゲストの NZCV にする。
    pub(super) fn set_flags_if(
        &mut self,
        condition: Condition,
        otherwise: u8,
        compare: impl FnOnce(&mut Self),
    ) {
        let constant = |builder: &mut Self| builder.set_constant_flags(otherwise);
        match self.test(condition) {
            Test::Always => compare(self),
            Test::Never => constant(self),
            Test::If(cond) => {
                let fails = self.asm.jump_if(inverse(cond));
                compare(self);
                let done = self.asm.jump();
                self.asm.patch_here(fails);
                constant(self);
                self.asm.patch_here(done);
            }
        }
        self.set_flags(Kind::Sub);
    }

    /// ホストのフラグを、[`Kind::Sub`] の `nzcv` にする。RAX を使う。
    pub(super) fn set_constant_flags(&mut self, nzcv: u8) {
        self.asm.set(Gpr::Rax, pack_flags(u32::from(nzcv) << 28));
        self.restore_flags();
    }

    /// CF を、ADC と SBB (`sub`) に渡す値にする。ゲストの C か、その逆。RDX を使う。
    pub(super) fn carry_in(&mut self, sub: bool) {
        let inverted = match self.pending {
            Some(kind) => kind == Kind::Sub,
            None => {
                self.load_flags(Gpr::Rdx);
                self.asm.emit(Inst::BitTest {
                    reg: Gpr::Rdx,
                    bit: HOST_C as u8,
                });
                true
            }
        };
        if inverted != sub {
            self.asm.emit(Inst::ComplementCarry);
        }
    }

    /// NZCV を、MRS で読む形で RAX に入れる。RCX を使う。
    pub(super) fn read_nzcv(&mut self) {
        self.flush();
        self.load_flags(Gpr::Rax);
        self.asm.alu_immediate_32(AluOp::And, Gpr::Rax, HOST_BITS);
        self.multiply_bits(TO_GUEST);
        self.asm.alu_immediate_32(AluOp::And, Gpr::Rax, GUEST_BITS);
        self.asm
            .alu_immediate_32(AluOp::Xor, Gpr::Rax, 1 << GUEST_C);
    }

    /// RAX のビット 31〜28 を NZCV にする。RCX を使う。
    pub(super) fn write_nzcv(&mut self) {
        self.asm.emit(Inst::Shift {
            width: Width::W32,
            op: ShiftOp::LogicalRight,
            dst: Gpr::Rax,
            count: 28,
        });
        self.asm.alu_immediate_32(AluOp::Xor, Gpr::Rax, 1 << 1);
        self.multiply_bits(TO_HOST);
        self.asm.alu_immediate_32(AluOp::And, Gpr::Rax, HOST_BITS);
        self.store_flags();
    }

    fn multiply_bits(&mut self, by: u64) {
        self.asm.set(Gpr::Rcx, by);
        self.asm.emit(Inst::Multiply {
            width: Width::W32,
            dst: Gpr::Rax,
            src: Gpr::Rcx,
        });
    }
}
