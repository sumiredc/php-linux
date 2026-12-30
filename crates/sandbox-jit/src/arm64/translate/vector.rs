//! 浮動小数点、ベクトル、暗号の計算と、構造体の読み書き。
//!
//! go-linux の `internal/translate` の `fp_arm64.go` などと同じ考え方で書いた (`LICENSE-go-linux`)。
//!
//! ホストの同じ命令を使う。使うゲストの V レジスタを [`VECTORS`] に読み、計算し、結果の 128 ビットをすぐに書き戻す。V8〜V15 は
//! 使わないため、呼び出し規約で守る下位 64 ビットは変わらない。丸めなどは、入口がゲストの FPCR をホストに入れてあるので、
//! そのまま従う ([`super::super::stubs::enter`])。例外と飽和はホストの FPSR に残り、出た後に実行ループが足す。
//!
//! 即値を作る命令は、V レジスタを使わず、汎用レジスタで値を作る。[`Vector::Constant`] は、元の符号ではなく値を持つため。

use super::memory::{ADDRESS, Check, OFFSET, PAGE};
use super::*;
use crate::insn::{
    Access, AddressMode, Advance, Arithmetic, Crypto, DataRegisters, Element, ElementSource,
    FPCR_MASK, FPSR_MASK, Float, FloatLaneOp, FloatVector, IntegerRegister, LaneOp, LaneOperand,
    LaneShift, LaneUnary, LogicOp, Part, Place, Shape, Structure, Vector, VectorLogic, WidenOp,
};

/// ゲストの V0 の番地を持つレジスタ
pub(super) const FILE: Reg = SCRATCH[3];

/// `reg` の、[`FILE`] からの距離
pub(super) fn vector_slot(reg: u8) -> i32 {
    16 * i32::from(reg)
}

/// 命令が使うレジスタの欄。汎用レジスタは、読むか書くかの多くて 1 つ
struct Fields<'a> {
    rd: Option<&'a mut u8>,
    /// `rd` の前の値も使う
    keeps_rd: bool,
    sources: [Option<&'a mut u8>; 3],
    /// `sources` の 1 つ目から続く、表のレジスタの数
    table: u8,
    read: Option<&'a mut Reg>,
    written: Option<&'a mut Reg>,
}

impl Builder {
    pub(super) fn vector_file(&mut self) {
        self.asm.load(FILE, STATE, state::VECTOR_REGISTERS);
    }

    /// V レジスタを使う計算を、ホストの同じ命令にする。
    pub(super) fn compute(&mut self, mut insn: Insn) {
        match insn {
            Insn::Float(Float::Constant { rd, value }) => {
                return self.vector_constant(false, rd, value);
            }
            Insn::Vector(Vector::Constant { q, rd, value }) => {
                return self.vector_constant(q, rd, value);
            }
            Insn::Vector(Vector::ChangeBits {
                q,
                clear,
                rd,
                value,
            }) => return self.change_bits(q, clear, rd, value),
            _ => {}
        }
        let Fields {
            rd,
            keeps_rd,
            mut sources,
            table,
            read,
            written,
        } = fields_of(&mut insn);
        self.vector_file();
        if let Some(reg) = read {
            *reg = self.held(SCRATCH[0], *reg);
        }

        // 読んだゲストのレジスタを、ホストの V0 から順に置く
        let mut loaded = Vec::with_capacity(VECTORS as usize);
        if let [Some(first), ..] = &mut sources
            && table > 1
        {
            loaded.extend((0..table).map(|number| (**first + number) % 32));
            for (host, guest) in (0..).zip(&loaded) {
                self.load_vector(host, *guest);
            }
            **first = 0;
            sources[0] = None;
        }
        let mut hold = |builder: &mut Self, guest: u8| {
            if let Some(host) = loaded.iter().position(|held| *held == guest) {
                return host as u8;
            }
            let host = loaded.len() as u8;
            builder.load_vector(host, guest);
            loaded.push(guest);
            host
        };
        for source in sources.into_iter().flatten() {
            *source = hold(self, *source);
        }
        // 前の値を使わなければ、読んだ物と重なってもよい。ホストの命令も、書く前に全て読む
        let rd = rd.map(|rd| {
            let guest = *rd;
            *rd = if keeps_rd { hold(self, guest) } else { 0 };
            (guest, *rd)
        });
        let written = written.map(|reg| {
            let guest = *reg;
            *reg = self.result(guest);
            (guest, *reg)
        });

        self.asm.emit(insn);
        if let Some((guest, host)) = rd {
            self.store_vector(host, guest);
        }
        if let Some((guest, host)) = written {
            self.write(guest, host);
        }
    }

    pub(super) fn load_vector(&mut self, host: u8, guest: u8) {
        assert!(host < VECTORS);
        let at = vector_slot(guest);
        self.asm.access_vector(AccessOp::Load, 4, host, FILE, at);
    }

    pub(super) fn store_vector(&mut self, host: u8, guest: u8) {
        let at = vector_slot(guest);
        self.asm.access_vector(AccessOp::Store, 4, host, FILE, at);
    }

    fn vector_constant(&mut self, q: bool, rd: u8, value: u64) {
        self.vector_file();
        let low = if value == 0 {
            Reg::Zr
        } else {
            self.asm.set(SCRATCH[0], value);
            SCRATCH[0]
        };
        let halves = DataRegisters::GeneralPair(low, if q { low } else { Reg::Zr });
        self.asm
            .access(AccessOp::Store, 3, halves, FILE, vector_slot(rd));
    }

    fn change_bits(&mut self, q: bool, clear: bool, rd: u8, value: u64) {
        let [low, high, bits, _] = SCRATCH;
        self.vector_file();
        self.asm.set(bits, value);
        let halves = DataRegisters::GeneralPair(low, high);
        let at = vector_slot(rd);
        self.asm.access(AccessOp::Load, 3, halves, FILE, at);
        let halves = [low, high];
        for half in &halves[..if q { 2 } else { 1 }] {
            self.asm.data(Data::Logic {
                sf: true,
                op: if clear { LogicOp::And } else { LogicOp::Or },
                invert: clear,
                set_flags: false,
                rd: *half,
                rn: *half,
                operand: shifted(bits, Shift::Left, 0),
            });
        }
        let halves = DataRegisters::GeneralPair(low, if q { high } else { Reg::Zr });
        self.asm.access(AccessOp::Store, 3, halves, FILE, at);
    }

    /// B〜Q の LDR と STR。照合した後に呼ぶ
    pub(super) fn transfer_vector(&mut self, op: AccessOp, size: u8, reg: u8) {
        let memory = |asm: &mut Assembler| {
            asm.emit(Insn::Access(Access {
                op,
                size,
                data: DataRegisters::Vector(0),
                address: AddressMode::Indexed {
                    base: PAGE,
                    index: OFFSET,
                    extend: crate::insn::Extend {
                        signed: false,
                        size: 3,
                    },
                    amount: 0,
                },
                aligned: false,
            }));
        };
        self.vector_file();
        if op == AccessOp::Store {
            self.load_vector(0, reg);
            memory(&mut self.asm);
        } else {
            // 残りの上位は 0 になる
            memory(&mut self.asm);
            self.store_vector(0, reg);
        }
    }

    /// S〜Q の LDP と STP。[`Builder::point`] の後に呼ぶ
    pub(super) fn transfer_vectors(&mut self, op: AccessOp, size: u8, regs: [u8; 2]) {
        let memory = DataRegisters::VectorPair(0, 1);
        self.vector_file();
        if op == AccessOp::Store {
            for (host, guest) in (0..).zip(regs) {
                self.load_vector(host, guest);
            }
            self.asm.access(op, size, memory, PAGE, 0);
        } else {
            self.asm.access(op, size, memory, PAGE, 0);
            for (host, guest) in (0..).zip(regs) {
                self.store_vector(host, guest);
            }
        }
    }

    /// LD1〜LD4、ST1〜ST4、LD1R〜LD4R。全ての範囲を 1 度に照合し、ホストの同じ命令で運ぶ。書き戻しは別に行う
    pub(super) fn structure(&mut self, structure: Structure) {
        let Structure {
            load,
            shape,
            count,
            base,
            advance,
            ..
        } = structure;
        let address = self.held(ADDRESS, base);
        let bytes = structure.bytes();
        self.check_aligned(None, Check::new(address, bytes.into(), !load));
        self.point();
        self.vector_file();
        // 1 要素を読むときは、他の要素が残る
        if !load || matches!(shape, Shape::One { .. }) {
            for number in 0..count {
                self.load_vector(number, structure.register(number));
            }
        }
        self.asm.emit(Insn::Structure(Structure {
            first: 0,
            base: PAGE,
            advance: None,
            ..structure
        }));
        if load {
            for number in 0..count {
                self.store_vector(number, structure.register(number));
            }
        }
        if let Some(advance) = advance {
            let by = match advance {
                Advance::Bytes => Operand::Immediate(bytes.into()),
                Advance::Register(reg) => shifted(self.held(OFFSET, reg), Shift::Left, 0),
            };
            let result = self.result(base);
            self.asm.add_sub(false, result, address, by);
            self.write(base, result);
        }
    }

    /// FPCR と FPSR に書いて、実行ループに戻る。次に入るときに、入口がホストの FPCR に入れる
    pub(super) fn write_float_control(&mut self, rt: Reg, register: SystemRegister) {
        let (mask, at, reason) = match register {
            SystemRegister::Fpcr => (FPCR_MASK, state::FP_CONTROL, ExitReason::Control),
            SystemRegister::Fpsr => (FPSR_MASK, state::FP_STATUS, ExitReason::Status),
            _ => panic!("浮動小数点のレジスタではない: {register:?}"),
        };
        let [value, bits, ..] = SCRATCH;
        let rt = self.held(value, rt);
        self.asm.set(bits, mask.into());
        self.asm.logic(LogicOp::And, value, rt, bits);
        self.asm.store(value, STATE, at);
        self.asm.set(ARGUMENT, self.current_pc().wrapping_add(4));
        self.asm.set(REASON, reason as u64);
        self.jump_stub(Stub::Exit);
    }

    /// 入る前からの分と、機械語で起きた分を合わせる。
    pub(super) fn read_float_status(&mut self, result: Reg) {
        let before = SCRATCH[1];
        self.asm.load(before, STATE, state::FP_STATUS);
        self.asm.emit(Insn::ReadSystem {
            rt: result,
            value: SystemValue::Register(SystemRegister::Fpsr),
        });
        self.asm.logic(LogicOp::Or, result, result, before);
    }
}

fn operand_register(operand: &mut LaneOperand) -> &mut u8 {
    match operand {
        LaneOperand::Register(register) | LaneOperand::Element(Element { register, .. }) => {
            register
        }
    }
}

fn fields_of(insn: &mut Insn) -> Fields<'_> {
    match insn {
        Insn::Float(float) => float_fields(float),
        Insn::Vector(vector) => vector_fields(vector),
        Insn::FloatVector(vector) => float_vector_fields(vector),
        Insn::Crypto(crypto) => crypto_fields(crypto),
        _ => panic!("V レジスタの計算ではない: {insn:?}"),
    }
}

impl<'a> Fields<'a> {
    fn new<const N: usize>(rd: &'a mut u8, sources: [&'a mut u8; N]) -> Self {
        let mut fields = Self::reads(sources);
        fields.rd = Some(rd);
        fields
    }

    fn reads<const N: usize>(sources: [&'a mut u8; N]) -> Self {
        let mut fields = Self {
            rd: None,
            keeps_rd: false,
            sources: [None, None, None],
            table: 1,
            read: None,
            written: None,
        };
        for (place, source) in fields.sources.iter_mut().zip(sources) {
            *place = Some(source);
        }
        fields
    }

    fn keeps(self, keeps_rd: bool) -> Self {
        Self { keeps_rd, ..self }
    }

    fn from_general(rd: &'a mut u8, read: &'a mut Reg) -> Self {
        Self {
            read: Some(read),
            ..Self::new(rd, [])
        }
    }

    fn to_general(written: &'a mut Reg, rn: &'a mut u8) -> Self {
        Self {
            written: Some(written),
            ..Self::reads([rn])
        }
    }
}

fn float_fields(float: &mut Float) -> Fields<'_> {
    match float {
        Float::Constant { .. } => panic!("V レジスタを使わない"),
        Float::Sign { rd, rn, .. }
        | Float::SquareRoot { rd, rn, .. }
        | Float::Convert { rd, rn, .. }
        | Float::Round { rd, rn, .. } => Fields::new(rd, [rn]),
        Float::Select { rd, rn, rm, .. } | Float::Binary { rd, rn, rm, .. } => {
            Fields::new(rd, [rn, rm])
        }
        Float::MultiplyAdd { rd, rn, rm, ra, .. } => Fields::new(rd, [rn, rm, ra]),
        Float::Compare { rn, rm: None, .. } => Fields::reads([rn]),
        Float::Compare {
            rn, rm: Some(rm), ..
        }
        | Float::CompareIf { rn, rm, .. } => Fields::reads([rn, rm]),
        Float::FromGeneral { place, rd, rn } => {
            Fields::from_general(rd, rn).keeps(*place == Place::High64)
        }
        Float::ToGeneral { rd, rn, .. } | Float::ToJavaScript { rd, rn } => {
            Fields::to_general(rd, rn)
        }
        Float::ToInteger { rd, rn, .. } => match rd {
            IntegerRegister::General(rd) => Fields::to_general(rd, rn),
            IntegerRegister::Vector(rd) => Fields::new(rd, [rn]),
        },
        Float::FromInteger { rd, rn, .. } => match rn {
            IntegerRegister::General(rn) => Fields::from_general(rd, rn),
            IntegerRegister::Vector(rn) => Fields::new(rd, [rn]),
        },
    }
}

fn vector_fields(vector: &mut Vector) -> Fields<'_> {
    match vector {
        Vector::Constant { .. } | Vector::ChangeBits { .. } => panic!("V レジスタを使わない"),
        Vector::Duplicate { rd, from, .. } => match from {
            ElementSource::General(rn) => Fields::from_general(rd, rn),
            ElementSource::Element(from) => Fields::new(rd, [&mut from.register]),
        },
        Vector::Scalar { rd, from } => Fields::new(rd, [&mut from.register]),
        Vector::Insert { to, from } => match from {
            ElementSource::General(rn) => Fields::from_general(&mut to.register, rn),
            ElementSource::Element(from) => Fields::new(&mut to.register, [&mut from.register]),
        }
        .keeps(true),
        Vector::ToGeneral { rd, from, .. } => Fields::to_general(rd, &mut from.register),
        Vector::Logic { op, rd, rn, rm, .. } => {
            let keeps = matches!(
                op,
                VectorLogic::Select | VectorLogic::InsertTrue | VectorLogic::InsertFalse
            );
            Fields::new(rd, [rn, rm]).keeps(keeps)
        }
        Vector::Not { rd, rn, .. }
        | Vector::Reverse { rd, rn, .. }
        | Vector::ReverseBits { rd, rn, .. } => Fields::new(rd, [rn]),
        Vector::Extract { rd, rn, rm, .. } | Vector::Permute { rd, rn, rm, .. } => {
            Fields::new(rd, [rn, rm])
        }
        Vector::Lookup {
            keep,
            count,
            rd,
            rn,
            rm,
            ..
        } => Fields {
            table: *count,
            ..Fields::new(rd, [rn, rm]).keeps(*keep)
        },
        Vector::Arithmetic(arithmetic) => arithmetic_fields(arithmetic),
    }
}

fn arithmetic_fields(arithmetic: &mut Arithmetic) -> Fields<'_> {
    match arithmetic {
        Arithmetic::Binary { op, rd, rn, rm, .. } => {
            let keeps = matches!(
                op,
                LaneOp::MultiplyAdd
                    | LaneOp::MultiplySubtract
                    | LaneOp::Difference {
                        accumulate: true,
                        ..
                    }
            );
            Fields::new(rd, [rn, operand_register(rm)]).keeps(keeps)
        }
        Arithmetic::Pairwise { rd, rn, rm, .. } => Fields::new(rd, [rn, rm]),
        Arithmetic::Unary { op, rd, rn, .. } => {
            Fields::new(rd, [rn]).keeps(matches!(op, LaneUnary::Accumulate { .. }))
        }
        Arithmetic::Shift { op, rd, rn, .. } => {
            let keeps = matches!(
                op,
                LaneShift::Right {
                    accumulate: true,
                    ..
                } | LaneShift::InsertRight
                    | LaneShift::InsertLeft
            );
            Fields::new(rd, [rn]).keeps(keeps)
        }
        Arithmetic::AddPairs {
            accumulate, rd, rn, ..
        } => Fields::new(rd, [rn]).keeps(*accumulate),
        Arithmetic::Across { rd, rn, .. } | Arithmetic::WidenShift { rd, rn, .. } => {
            Fields::new(rd, [rn])
        }
        Arithmetic::Widen { op, rd, rn, rm, .. } => {
            let keeps = matches!(
                op,
                WidenOp::Difference { accumulate: true }
                    | WidenOp::MultiplyAdd
                    | WidenOp::MultiplySubtract
                    | WidenOp::DoublingAdd
                    | WidenOp::DoublingSubtract
            );
            Fields::new(rd, [rn, operand_register(rm)]).keeps(keeps)
        }
        Arithmetic::Narrow { result, rd, rn, .. } => {
            Fields::new(rd, [rn]).keeps(*result == Part::High)
        }
        Arithmetic::NarrowHigh {
            high, rd, rn, rm, ..
        } => Fields::new(rd, [rn, rm]).keeps(*high),
        Arithmetic::Dot { rd, rn, rm, .. } => {
            Fields::new(rd, [rn, operand_register(rm)]).keeps(true)
        }
    }
}

fn float_vector_fields(vector: &mut FloatVector) -> Fields<'_> {
    match vector {
        FloatVector::Binary { op, rd, rn, rm, .. } => {
            let keeps = matches!(op, FloatLaneOp::MultiplyAdd { .. });
            Fields::new(rd, [rn, operand_register(rm)]).keeps(keeps)
        }
        FloatVector::Pairwise { rd, rn, rm, .. } => Fields::new(rd, [rn, rm]),
        FloatVector::Across { rd, rn, .. }
        | FloatVector::Unary { rd, rn, .. }
        | FloatVector::Lengthen { rd, rn, .. } => Fields::new(rd, [rn]),
        FloatVector::Shorten { high, rd, rn, .. } => Fields::new(rd, [rn]).keeps(*high),
    }
}

fn crypto_fields(crypto: &mut Crypto) -> Fields<'_> {
    use crate::insn::AesOp;
    match crypto {
        Crypto::Aes { op, rd, rn } => {
            Fields::new(rd, [rn]).keeps(matches!(op, AesOp::Encrypt | AesOp::Decrypt))
        }
        Crypto::Sha1Rotate { rd, rn } => Fields::new(rd, [rn]),
        Crypto::Multiply { rd, rn, rm, .. }
        | Crypto::RotateExclusiveOr { rd, rn, rm }
        | Crypto::ExclusiveOrRotate { rd, rn, rm, .. } => Fields::new(rd, [rn, rm]),
        Crypto::ExclusiveOr { rd, rn, rm, ra } | Crypto::ClearExclusiveOr { rd, rn, rm, ra } => {
            Fields::new(rd, [rn, rm, ra])
        }
        Crypto::Sha1Finish { rd, rn }
        | Crypto::Sha256Start { rd, rn }
        | Crypto::Sha512Start { rd, rn } => Fields::new(rd, [rn]).keeps(true),
        Crypto::Sha1Hash { rd, rn, rm, .. }
        | Crypto::Sha1Start { rd, rn, rm }
        | Crypto::Sha256Hash { rd, rn, rm, .. }
        | Crypto::Sha256Finish { rd, rn, rm }
        | Crypto::Sha512Hash { rd, rn, rm, .. }
        | Crypto::Sha512Finish { rd, rn, rm } => Fields::new(rd, [rn, rm]).keeps(true),
    }
}

/// 命令が読む V レジスタ (残る `rd` も)、読む汎用レジスタ、書く V レジスタ、書く汎用レジスタ。検証器の表と比べるための物
#[cfg(test)]
pub(in crate::arm64) fn uses(insn: &Insn) -> (Vec<u8>, Option<Reg>, Option<u8>, Option<Reg>) {
    let mut copy = *insn;
    let fields = fields_of(&mut copy);
    let mut read = Vec::new();
    for (number, source) in fields.sources.iter().flatten().enumerate() {
        let more = if number == 0 { fields.table } else { 1 };
        read.extend((0..more).map(|next| (**source + next) % 32));
    }
    let rd = fields.rd.as_deref().copied();
    read.extend(rd.filter(|_| fields.keeps_rd));
    let general = fields.read.as_deref().copied();
    (read, general, rd, fields.written.as_deref().copied())
}
