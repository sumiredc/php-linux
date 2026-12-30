//! x86_64 の解釈器。復号は iced-x86 に任せ、検証器の復号を使わない。意味は CPU の仕様から書き、テストで実際の CPU と比べる。
//!
//! 浮動小数点やベクトルの計算の結果は、読んだ値から決まる別の値にする。安全に関わるのは、何を読み、何を書き、何が残るか
//! だけのため。

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};
use sandbox_jit::fuzzing::Rng;
use sandbox_jit::fuzzing::verifier::{Stub, Translation, pins};

use super::world::{End, FIELDS, Outcome, Visible, World, blend, mask};

const RAX: usize = 0;
const RCX: usize = 1;
const RDX: usize = 2;
const RSP: usize = 4;
const RBP: usize = 5;
/// 命令数の残り
const BUDGET: usize = 14;
/// 状態の基準
const STATE: usize = 15;

/// 条件。`Jcc` などの名前の後ろ
#[derive(Clone, Copy, Debug, PartialEq)]
struct Condition {
    /// 番号の下位 1 ビットを除いた物
    kind: u8,
    negated: bool,
}

const CONDITIONS: [&str; 16] = [
    "o", "no", "b", "ae", "e", "ne", "be", "a", "s", "ns", "p", "np", "l", "ge", "le", "g",
];

/// XMM の計算の、書き方
#[derive(Clone, Copy, Debug, PartialEq)]
enum Lane {
    /// 下位の、このバイト数だけを書く。残りは元のまま
    Low(usize),
    /// 全体を書く
    Whole,
}

/// 命令の意味。None の物は知らない ([`Program::new`])
#[derive(Clone, Copy, Debug, PartialEq)]
enum Meaning {
    Move,
    /// 読んだ物を符号拡張する。MOVSX、MOVSXD
    MoveSigned,
    Address,
    /// ADD、ADC、SUB、SBB、CMP
    Sum {
        subtract: bool,
        carry: bool,
        keep: bool,
    },
    /// AND、OR、XOR、TEST
    Logic(Mnemonic),
    Shift(Mnemonic),
    ShiftDouble,
    Not,
    Negate,
    /// MUL と、オペランドが 1 つの IMUL
    MultiplyWide {
        signed: bool,
    },
    Multiply,
    Divide {
        signed: bool,
    },
    SignOfRax,
    ReverseBytes,
    HighestBit,
    MoveIf(Condition),
    SetIf(Condition),
    BitTest,
    ComplementCarry,
    FlagsToAh,
    AhToFlags,
    /// MOVD、MOVQ。書かない上位は 0 になる
    MoveVector,
    /// XORPS
    ClearVector,
    /// 値から、`Lane` の部分を決める。`old` なら、前の値も計算に使う
    Vector {
        write: Lane,
        old: bool,
    },
    /// XMM から汎用レジスタへ
    ToGeneral,
    /// UCOMISS など。フラグに書く
    CompareVector,
    /// SHA256RNDS2。XMM0 も読む
    Sha256Rounds,
    StoreControl,
    Jump,
    JumpIf(Condition),
    JumpMemory,
    Breakpoint,
}

fn condition(name: &str, prefix: &str) -> Option<Condition> {
    let name = name.strip_prefix(prefix)?;
    let number = CONDITIONS.iter().position(|known| *known == name)?;
    Some(Condition {
        kind: number as u8 / 2,
        negated: number % 2 == 1,
    })
}

/// 検証器が許す命令の全て。足りなければ対象が失敗し、余れば `the_known_instructions_are_the_allowed_ones` が失敗する
fn meaning(mnemonic: Mnemonic) -> Option<Meaning> {
    use Mnemonic as M;
    let sum = |subtract, carry, keep| Meaning::Sum {
        subtract,
        carry,
        keep,
    };
    let vector = |write, old| Meaning::Vector { write, old };
    Some(match mnemonic {
        M::Mov | M::Movzx => Meaning::Move,
        M::Movsx | M::Movsxd => Meaning::MoveSigned,
        M::Lea => Meaning::Address,
        M::Add => sum(false, false, true),
        M::Adc => sum(false, true, true),
        M::Sub => sum(true, false, true),
        M::Sbb => sum(true, true, true),
        M::Cmp => sum(true, false, false),
        M::And | M::Or | M::Xor | M::Test => Meaning::Logic(mnemonic),
        M::Rol | M::Ror | M::Shl | M::Shr | M::Sar => Meaning::Shift(mnemonic),
        M::Shrd => Meaning::ShiftDouble,
        M::Not => Meaning::Not,
        M::Neg => Meaning::Negate,
        M::Mul => Meaning::MultiplyWide { signed: false },
        M::Imul => Meaning::Multiply,
        M::Div => Meaning::Divide { signed: false },
        M::Idiv => Meaning::Divide { signed: true },
        M::Cdq | M::Cqo => Meaning::SignOfRax,
        M::Bswap => Meaning::ReverseBytes,
        M::Bsr => Meaning::HighestBit,
        M::Bt => Meaning::BitTest,
        M::Cmc => Meaning::ComplementCarry,
        M::Lahf => Meaning::FlagsToAh,
        M::Sahf => Meaning::AhToFlags,
        M::Movd | M::Movq => Meaning::MoveVector,
        M::Xorps => Meaning::ClearVector,
        M::Addss | M::Mulss | M::Subss | M::Divss => vector(Lane::Low(4), true),
        M::Addsd | M::Mulsd | M::Subsd | M::Divsd => vector(Lane::Low(8), true),
        M::Vfmadd231ss | M::Vfmsub231ss | M::Vfnmadd231ss | M::Vfnmsub231ss => {
            vector(Lane::Low(4), true)
        }
        M::Vfmadd231sd | M::Vfmsub231sd | M::Vfnmadd231sd | M::Vfnmsub231sd => {
            vector(Lane::Low(8), true)
        }
        M::Sqrtss | M::Cvtsd2ss | M::Roundss | M::Cvtsi2ss => vector(Lane::Low(4), false),
        M::Sqrtsd | M::Cvtss2sd | M::Roundsd | M::Cvtsi2sd => vector(Lane::Low(8), false),
        M::Vcvtph2ps | M::Vcvtps2ph | M::Aesimc => vector(Lane::Whole, false),
        M::Pmovsxbw | M::Pmovsxwd | M::Pmovzxbw | M::Pmovzxwd => vector(Lane::Whole, false),
        M::Punpcklbw | M::Punpcklwd | M::Punpckldq | M::Punpcklqdq | M::Punpckhqdq | M::Pshufb => {
            vector(Lane::Whole, true)
        }
        M::Pcmpgtb | M::Pcmpgtw | M::Pcmpgtd | M::Pcmpeqb | M::Pcmpeqw | M::Pcmpeqd => {
            vector(Lane::Whole, true)
        }
        M::Paddb | M::Paddw | M::Paddd | M::Psubb | M::Psubw | M::Psubd => {
            vector(Lane::Whole, true)
        }
        M::Pmullw | M::Pmulld | M::Pminub | M::Pminuw | M::Pminud | M::Pminsb | M::Pminsw => {
            vector(Lane::Whole, true)
        }
        M::Pminsd | M::Pmaxub | M::Pmaxuw | M::Pmaxud | M::Pmaxsb | M::Pmaxsw | M::Pmaxsd => {
            vector(Lane::Whole, true)
        }
        M::Aesenc | M::Aesenclast | M::Aesdeclast | M::Pclmulqdq => vector(Lane::Whole, true),
        M::Sha256msg1 | M::Sha256msg2 => vector(Lane::Whole, true),
        M::Sha256rnds2 => Meaning::Sha256Rounds,
        M::Cvttsd2si => Meaning::ToGeneral,
        M::Ucomiss | M::Comiss | M::Ucomisd | M::Comisd => Meaning::CompareVector,
        M::Stmxcsr => Meaning::StoreControl,
        M::Int3 => Meaning::Breakpoint,
        M::Jmp => Meaning::Jump,
        _ => {
            let name = format!("{mnemonic:?}").to_ascii_lowercase();
            let jump = condition(&name, "j").map(Meaning::JumpIf);
            let or = jump.or_else(|| condition(&name, "cmov").map(Meaning::MoveIf));
            return or.or_else(|| condition(&name, "set").map(Meaning::SetIf));
        }
    })
}

/// ホストの CPU にあるとは限らない拡張の番号 ([`sandbox_jit::fuzzing::Block::missing`])
fn extension(mnemonic: Mnemonic) -> Option<u32> {
    use Mnemonic as M;
    Some(match mnemonic {
        M::Pshufb => 0,
        M::Pmovsxbw | M::Pmovsxwd | M::Pmovzxbw | M::Pmovzxwd | M::Roundss | M::Roundsd => 1,
        M::Pmulld | M::Pminuw | M::Pminud | M::Pminsb | M::Pminsd => 1,
        M::Pmaxuw | M::Pmaxud | M::Pmaxsb | M::Pmaxsd => 1,
        M::Vfmadd231ss | M::Vfmsub231ss | M::Vfnmadd231ss | M::Vfnmsub231ss => 2,
        M::Vfmadd231sd | M::Vfmsub231sd | M::Vfnmadd231sd | M::Vfnmsub231sd => 2,
        M::Vcvtph2ps | M::Vcvtps2ph => 3,
        M::Aesenc | M::Aesenclast | M::Aesdeclast | M::Aesimc => 4,
        M::Pclmulqdq => 5,
        M::Sha256rnds2 | M::Sha256msg1 | M::Sha256msg2 => 6,
        _ => return None,
    })
}

#[derive(Clone, Copy)]
struct Inst {
    raw: Instruction,
    meaning: Meaning,
    start: usize,
    end: usize,
    stub: Option<Stub>,
}

/// 復号した 1 ブロック
pub struct Program {
    insts: Vec<Inst>,
    /// 位置から、そこで始まる命令の番号
    starts: Vec<Option<u32>>,
}

/// 1 命令を復号し、知っている形なら、その意味も返す
fn decode(code: &[u8], start: usize) -> Outcome<(Instruction, Meaning)> {
    let mut decoder = Decoder::with_ip(64, &code[start..], start as u64, DecoderOptions::NONE);
    let raw = decoder.decode();
    let bytes = &code[start..(start + raw.len()).min(code.len())];
    if raw.is_invalid() {
        return Err(format!("{start}: 命令でない {:02x?}", &code[start..][..1]));
    }
    let unknown = || {
        Err(format!(
            "{start}: 解釈器が知らない命令 {raw:?} {bytes:02x?}"
        ))
    };
    let Some(mut meaning) = meaning(raw.mnemonic()) else {
        return unknown();
    };
    let prefixed = raw.has_lock_prefix()
        || raw.has_rep_prefix()
        || raw.has_repne_prefix()
        || raw.segment_prefix() != Register::None;
    let kinds: Vec<OpKind> = (0..raw.op_count()).map(|at| raw.op_kind(at)).collect();
    // 番地は 64 ビットのレジスタで表す。RIP 相対は LEA だけ
    let is_64 = |reg: Register| reg == Register::None || reg.is_gpr64();
    let addressed = !kinds.contains(&OpKind::Memory)
        || is_64(raw.memory_base()) && is_64(raw.memory_index())
        || raw.is_ip_rel_memory_operand() && meaning == Meaning::Address;
    // 他の命令は、XMM と YMM とメモリの間の読み書きや、暗黙のメモリを使わない
    let general_or_xmm = |at: usize| match kinds[at] {
        OpKind::Register => {
            let reg = raw.op_register(at as u32);
            reg.is_gpr() || reg.is_xmm()
        }
        OpKind::Memory => true,
        OpKind::NearBranch64 => matches!(meaning, Meaning::Jump | Meaning::JumpIf(_)),
        kind => is_immediate(kind),
    };
    let has_xmm = (0..kinds.len())
        .any(|at| kinds[at] == OpKind::Register && raw.op_register(at as u32).is_xmm());
    let loads_xmm = has_xmm && kinds.contains(&OpKind::Memory);
    if prefixed || !addressed || loads_xmm || !(0..kinds.len()).all(general_or_xmm) {
        return unknown();
    }
    if meaning == Meaning::Jump && kinds != [OpKind::NearBranch64] {
        if kinds != [OpKind::Memory] {
            return unknown();
        }
        meaning = Meaning::JumpMemory;
    }
    if meaning == Meaning::Multiply && kinds.len() == 1 {
        meaning = Meaning::MultiplyWide { signed: true };
    }
    Ok((raw, meaning))
}

fn is_immediate(kind: OpKind) -> bool {
    matches!(
        kind,
        OpKind::Immediate8
            | OpKind::Immediate32
            | OpKind::Immediate64
            | OpKind::Immediate8to32
            | OpKind::Immediate8to64
            | OpKind::Immediate32to64
    )
}

impl Program {
    /// 動かない所も含めて、全ての命令を確かめる
    pub fn new(translation: &Translation, missing: u64) -> Outcome<Self> {
        let code = &translation.code;
        let mut insts: Vec<Inst> = Vec::new();
        let mut starts = vec![None; code.len()];
        let mut at = 0;
        while at < code.len() {
            let (raw, meaning) = decode(code, at)?;
            if let Some(needed) = extension(raw.mnemonic())
                && missing >> needed & 1 != 0
            {
                return Err(format!("{at}: ホストの CPU にない {raw:?}"));
            }
            let end = at + raw.len();
            let mut stubs = translation.stubs.iter();
            let stub = stubs.find(|stub| (at..end).contains(&stub.at));
            if let Some(stub) = stub
                && (code[at] != 0xe9 || stub.at != at + 1)
            {
                return Err(format!("{at}: 飛び先を書き込む所が、JMP の欄でない"));
            }
            if let Some(last) = insts.last()
                && matches!(last.meaning, Meaning::Jump | Meaning::JumpMemory)
                && meaning != Meaning::Breakpoint
            {
                return Err(format!("{at}: 分岐の直後へ投機実行が進む"));
            }
            starts[at] = Some(insts.len() as u32);
            insts.push(Inst {
                raw,
                meaning,
                start: at,
                end,
                stub: stub.map(|stub| stub.stub),
            });
            at = end;
        }
        let known = |at: usize| starts.get(at).copied().flatten().is_some();
        if !translation.sites.iter().all(|site| known(site.at)) {
            return Err("命令の途中を指す場所".into());
        }
        // 置くときに番号を書き込む、MOV ECX, imm32 の欄
        for link in &translation.links {
            if link.at == 0 || !known(link.at - 1) || code[link.at - 1] != 0xb9 {
                return Err(format!("{}: 番号を書き込む所が、MOV の欄でない", link.at));
            }
        }
        Ok(Self { insts, starts })
    }

    /// 復号した命令の名前
    #[cfg(test)]
    pub fn names(&self) -> impl Iterator<Item = String> {
        self.insts
            .iter()
            .map(|inst| format!("{:?}", inst.raw.mnemonic()))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Flags {
    pub cf: bool,
    pub pf: bool,
    pub af: bool,
    pub zf: bool,
    pub sf: bool,
    pub of: bool,
}

impl Flags {
    /// RFLAGS の並び
    pub fn word(self) -> u64 {
        let bits = [
            (0, self.cf),
            (2, self.pf),
            (4, self.af),
            (6, self.zf),
            (7, self.sf),
            (11, self.of),
        ];
        bits.iter()
            .fold(2, |all, (at, flag)| all | u64::from(*flag) << at)
    }

    pub fn from_word(word: u64) -> Self {
        let bit = |at: u32| word >> at & 1 != 0;
        Self {
            cf: bit(0),
            pf: bit(2),
            af: bit(4),
            zf: bit(6),
            sf: bit(7),
            of: bit(11),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Cpu {
    pub general: [u64; 16],
    pub vectors: [u128; 16],
    pub flags: Flags,
    /// 例外のフラグは、読んだ値だけで決まる別の値で代わりにする
    pub control: u32,
}

/// メモリの読み書き。`at` は番地とバイト数
pub trait Memory {
    fn load(&mut self, address: u64, bytes: usize) -> Outcome<u128>;
    fn store(&mut self, address: u64, bytes: usize, value: u128) -> Outcome;
    fn store_control(&mut self, address: u64, value: u32) -> Outcome;
    /// `cmp reg, [mem]` が一致した
    fn equal(&mut self, address: u64);
    fn noise(&mut self) -> &mut Rng;
}

impl Memory for World<'_> {
    fn load(&mut self, address: u64, bytes: usize) -> Outcome<u128> {
        World::load(self, address, bytes).map(|loaded| loaded.value)
    }

    fn store(&mut self, address: u64, bytes: usize, value: u128) -> Outcome {
        World::store(self, address, bytes, value)
    }

    fn store_control(&mut self, address: u64, value: u32) -> Outcome {
        World::store_control(self, address, value)
    }

    fn equal(&mut self, address: u64) {
        if let Ok(loaded) = World::load(self, address, 8)
            && let Some(tag) = loaded.tag
        {
            self.tag_matched(tag);
        }
    }

    fn noise(&mut self) -> &mut Rng {
        &mut self.noise
    }
}

fn sign_extend(value: u64, bytes: usize) -> u64 {
    let shift = 64 - 8 * bytes as u32;
    ((value << shift) as i64 >> shift) as u64
}

fn low(value: u64, bytes: usize) -> u64 {
    value & mask(bytes) as u64
}

impl Cpu {
    fn get(&self, reg: Register) -> u64 {
        let value = self.general[reg.full_register().number()];
        if is_high(reg) {
            return value >> 8 & 0xff;
        }
        low(value, reg.size())
    }

    fn set(&mut self, reg: Register, value: u64) {
        let old = &mut self.general[reg.full_register().number()];
        *old = match reg.size() {
            8 => value,
            // 上位は 0 になる
            4 => low(value, 4),
            _ if is_high(reg) => *old & !0xff00 | (value & 0xff) << 8,
            size => *old & !(mask(size) as u64) | low(value, size),
        };
    }

    fn address(&self, raw: &Instruction) -> u64 {
        if raw.is_ip_rel_memory_operand() {
            return raw.ip_rel_memory_address();
        }
        let part = |reg: Register| {
            if reg == Register::None {
                0
            } else {
                self.get(reg)
            }
        };
        let index = part(raw.memory_index()).wrapping_mul(raw.memory_index_scale().into());
        part(raw.memory_base())
            .wrapping_add(index)
            .wrapping_add(raw.memory_displacement64())
    }

    /// `at` 番目のオペランドの大きさ
    fn size(raw: &Instruction, at: u32) -> usize {
        match raw.op_kind(at) {
            OpKind::Register => raw.op_register(at).size(),
            OpKind::Memory => raw.memory_size().size(),
            _ => 8,
        }
    }

    fn read(&self, raw: &Instruction, at: u32, memory: &mut impl Memory) -> Outcome<u64> {
        match raw.op_kind(at) {
            OpKind::Register => Ok(self.get(raw.op_register(at))),
            OpKind::Memory => {
                let value = memory.load(self.address(raw), Self::size(raw, at))?;
                Ok(value as u64)
            }
            _ => Ok(raw.immediate(at)),
        }
    }

    fn write(
        &mut self,
        raw: &Instruction,
        at: u32,
        value: u64,
        memory: &mut impl Memory,
    ) -> Outcome {
        match raw.op_kind(at) {
            OpKind::Register => {
                self.set(raw.op_register(at), value);
                Ok(())
            }
            _ => memory.store(self.address(raw), Self::size(raw, at), value.into()),
        }
    }

    fn holds(&self, condition: Condition) -> bool {
        let f = &self.flags;
        let holds = match condition.kind {
            0 => f.of,
            1 => f.cf,
            2 => f.zf,
            3 => f.cf || f.zf,
            4 => f.sf,
            5 => f.pf,
            6 => f.sf != f.of,
            _ => f.zf || f.sf != f.of,
        };
        holds != condition.negated
    }

    /// SF、ZF、PF
    fn result_flags(&mut self, result: u64, bytes: usize) {
        self.flags.zf = low(result, bytes) == 0;
        self.flags.sf = result >> (8 * bytes - 1) & 1 != 0;
        self.flags.pf = (result as u8).count_ones().is_multiple_of(2);
    }

    fn sum(&mut self, a: u64, b: u64, carry: bool, subtract: bool, bytes: usize) -> u64 {
        let (a, b) = (low(a, bytes), low(b, bytes));
        // 引き算は、反転した値と、反転した桁上がりの足し算
        let (added, carry) = if subtract {
            (low(!b, bytes), !carry)
        } else {
            (b, carry)
        };
        let wide = u128::from(a) + u128::from(added) + u128::from(carry);
        let result = low(wide as u64, bytes);
        let top = 8 * bytes - 1;
        self.result_flags(result, bytes);
        self.flags.cf = (wide >> (8 * bytes) != 0) != subtract;
        self.flags.af = (a ^ b ^ result) & 0x10 != 0;
        self.flags.of = !(a ^ added) & (a ^ result) & 1 << top != 0;
        result
    }

    /// 不定のフラグ。CPU により、元の値も、0 も 1 も残りうる
    fn undefined(old: bool, noise: &mut Rng) -> bool {
        match noise.below(4) {
            0 => false,
            1 => true,
            _ => old,
        }
    }

    fn scramble(&mut self, noise: &mut Rng) {
        let f = &mut self.flags;
        for flag in [
            &mut f.cf, &mut f.pf, &mut f.af, &mut f.zf, &mut f.sf, &mut f.of,
        ] {
            *flag = Self::undefined(*flag, noise);
        }
    }

    fn shift(
        &mut self,
        op: Mnemonic,
        value: u64,
        count: u64,
        bytes: usize,
        noise: &mut Rng,
    ) -> u64 {
        let bits = 8 * bytes as u32;
        // 8 と 16 ビットの回転は使わない
        let count = count as u32 & if bytes == 8 { 63 } else { 31 };
        if count == 0 {
            return value;
        }
        let top = |value: u64| value >> (bits - 1) & 1 != 0;
        let wide = u128::from(value);
        let (result, carry) = match op {
            Mnemonic::Rol => {
                let result = low(value << (count % bits), bytes) | value >> ((bits - count) % bits);
                (result, result & 1 != 0)
            }
            Mnemonic::Ror => {
                let result = value >> (count % bits) | low(value << ((bits - count) % bits), bytes);
                (result, top(result))
            }
            Mnemonic::Shl => {
                let wide = wide << count;
                (low(wide as u64, bytes), wide >> bits & 1 != 0)
            }
            Mnemonic::Shr => (value >> count, value >> (count - 1) & 1 != 0),
            _ => {
                let signed = sign_extend(value, bytes) as i64;
                let result = low((signed >> count) as u64, bytes);
                (result, signed >> (count - 1) & 1 != 0)
            }
        };
        let old = self.flags;
        self.flags.of = match op {
            _ if count != 1 => Self::undefined(old.of, noise),
            Mnemonic::Rol | Mnemonic::Shl => top(result) != carry,
            Mnemonic::Ror => top(result) != (result >> (bits - 2) & 1 != 0),
            Mnemonic::Shr => top(value),
            _ => false,
        };
        self.flags.cf = carry;
        if !matches!(op, Mnemonic::Rol | Mnemonic::Ror) {
            self.result_flags(result, bytes);
            self.flags.af = Self::undefined(old.af, noise);
        }
        result
    }

    /// 商と余り。例外になるなら None
    fn divide(&self, signed: bool, divisor: u64, bytes: usize) -> Option<(u64, u64)> {
        let bits = 8 * bytes as u32;
        let [high, dividend] = [RDX, RAX].map(|reg| u128::from(low(self.general[reg], bytes)));
        let dividend = high << bits | dividend;
        if !signed {
            let quotient = dividend.checked_div(divisor.into())?;
            let rest = dividend % u128::from(divisor);
            return (quotient >> bits == 0).then_some((quotient as u64, rest as u64));
        }
        let divisor = i128::from(sign_extend(divisor, bytes) as i64);
        let unused = 128 - 2 * bits;
        let dividend = (dividend << unused) as i128 >> unused;
        let quotient = dividend.checked_div(divisor)?;
        let fits = quotient == i128::from(sign_extend(quotient as u64, bytes) as i64);
        fits.then_some((quotient as u64, (dividend % divisor) as u64))
    }

    /// 分岐でない命令
    fn compute(&mut self, inst: &Inst, memory: &mut impl Memory) -> Outcome {
        let raw = &inst.raw;
        let bytes = if raw.op_count() > 0 {
            Self::size(raw, 0)
        } else {
            0
        };
        match inst.meaning {
            Meaning::Move => {
                let value = self.read(raw, 1, memory)?;
                self.write(raw, 0, value, memory)?;
            }
            Meaning::MoveSigned => {
                let value = self.read(raw, 1, memory)?;
                let value = sign_extend(value, Self::size(raw, 1));
                self.write(raw, 0, value, memory)?;
            }
            Meaning::Address => self.set(raw.op0_register(), self.address(raw)),
            Meaning::Sum {
                subtract,
                carry,
                keep,
            } => {
                let a = self.read(raw, 0, memory)?;
                let b = self.read(raw, 1, memory)?;
                let carry = carry && self.flags.cf;
                let value = self.sum(a, b, carry, subtract, bytes);
                if keep {
                    self.write(raw, 0, value, memory)?;
                } else if bytes == 8 && raw.op1_kind() == OpKind::Memory && value == 0 {
                    memory.equal(self.address(raw));
                }
            }
            Meaning::Logic(op) => {
                let a = self.read(raw, 0, memory)?;
                let b = self.read(raw, 1, memory)?;
                let value = match op {
                    Mnemonic::Or => a | b,
                    Mnemonic::Xor => a ^ b,
                    _ => a & b,
                };
                self.result_flags(value, bytes);
                // AF は仕様では不定だが、実際の CPU は 0 にする
                (self.flags.cf, self.flags.of, self.flags.af) = (false, false, false);
                if op != Mnemonic::Test {
                    self.write(raw, 0, value, memory)?;
                }
            }
            Meaning::Shift(op) => {
                let value = self.read(raw, 0, memory)?;
                let count = self.read(raw, 1, memory)?;
                let value = self.shift(op, value, count, bytes, memory.noise());
                self.write(raw, 0, value, memory)?;
            }
            Meaning::ShiftDouble => {
                let old = self.read(raw, 0, memory)?;
                let high = self.read(raw, 1, memory)?;
                let bits = 8 * bytes as u32;
                let count = self.read(raw, 2, memory)? as u32 % bits;
                if count != 0 {
                    let wide = u128::from(high) << bits | u128::from(old);
                    let value = low((wide >> count) as u64, bytes);
                    self.scramble(memory.noise());
                    self.result_flags(value, bytes);
                    self.flags.cf = old >> (count - 1) & 1 != 0;
                    if count == 1 {
                        self.flags.of = (old ^ value) >> (bits - 1) & 1 != 0;
                    }
                    self.write(raw, 0, value, memory)?;
                }
            }
            Meaning::Not => {
                let value = !self.read(raw, 0, memory)?;
                self.write(raw, 0, value, memory)?;
            }
            Meaning::Negate => {
                let old = self.read(raw, 0, memory)?;
                let value = self.sum(0, old, false, true, bytes);
                self.write(raw, 0, value, memory)?;
            }
            Meaning::MultiplyWide { signed } => {
                let b = self.read(raw, 0, memory)?;
                let a = low(self.general[RAX], bytes);
                let extend = |value| i128::from(sign_extend(value, bytes) as i64);
                let product = if signed {
                    (extend(a) * extend(b)) as u128
                } else {
                    u128::from(a) * u128::from(b)
                };
                let high = low((product >> (8 * bytes)) as u64, bytes);
                let lower = low(product as u64, bytes);
                let over = if signed {
                    product as i128 != extend(lower)
                } else {
                    high != 0
                };
                self.scramble(memory.noise());
                (self.flags.cf, self.flags.of) = (over, over);
                self.general[RAX] = lower;
                self.general[RDX] = high;
            }
            Meaning::Multiply => {
                let extend = |value| i128::from(sign_extend(value, bytes) as i64);
                let from = raw.op_count() - 2;
                let a = extend(self.read(raw, from, memory)?);
                let b = extend(self.read(raw, from + 1, memory)?);
                let value = low((a * b) as u64, bytes);
                let over = a * b != extend(value);
                self.scramble(memory.noise());
                (self.flags.cf, self.flags.of) = (over, over);
                self.write(raw, 0, value, memory)?;
            }
            Meaning::Divide { signed } => {
                let divisor = self.read(raw, 0, memory)?;
                let Some((quotient, rest)) = self.divide(signed, divisor, bytes) else {
                    return Err("除算の例外".into());
                };
                self.scramble(memory.noise());
                self.general[RAX] = low(quotient, bytes);
                self.general[RDX] = low(rest, bytes);
            }
            Meaning::SignOfRax => {
                let bytes = if raw.mnemonic() == Mnemonic::Cqo {
                    8
                } else {
                    4
                };
                let sign = sign_extend(self.general[RAX], bytes) as i64 >> 63;
                self.general[RDX] = low(sign as u64, bytes);
            }
            Meaning::ReverseBytes => {
                let value = self.read(raw, 0, memory)?.swap_bytes();
                self.write(raw, 0, value >> (64 - 8 * bytes), memory)?;
            }
            Meaning::HighestBit => {
                let value = self.read(raw, 1, memory)?;
                self.scramble(memory.noise());
                self.flags.zf = value == 0;
                // 0 なら、32 ビットでも、元の 64 ビットが残る
                if let Some(bit) = value.checked_ilog2() {
                    self.write(raw, 0, bit.into(), memory)?;
                }
            }
            Meaning::MoveIf(condition) => {
                let from = u32::from(self.holds(condition));
                let value = self.read(raw, from, memory)?;
                self.write(raw, 0, value, memory)?;
            }
            Meaning::SetIf(condition) => {
                self.write(raw, 0, self.holds(condition).into(), memory)?;
            }
            Meaning::BitTest => {
                let value = self.read(raw, 0, memory)?;
                let at = self.read(raw, 1, memory)? % (8 * bytes as u64);
                let zf = self.flags.zf;
                self.scramble(memory.noise());
                self.flags.zf = zf;
                self.flags.cf = value >> at & 1 != 0;
            }
            Meaning::ComplementCarry => self.flags.cf ^= true,
            Meaning::FlagsToAh => {
                let ah = self.flags.word() & 0xff;
                self.general[RAX] = self.general[RAX] & !0xff00 | ah << 8;
            }
            Meaning::AhToFlags => {
                self.flags = Flags {
                    of: self.flags.of,
                    ..Flags::from_word(self.general[RAX] >> 8 & 0xff)
                };
            }
            Meaning::StoreControl => memory.store_control(self.address(raw), self.control)?,
            Meaning::MoveVector
            | Meaning::ClearVector
            | Meaning::Vector { .. }
            | Meaning::ToGeneral
            | Meaning::CompareVector
            | Meaning::Sha256Rounds => self.vector(inst),
            Meaning::Jump | Meaning::JumpIf(_) | Meaning::JumpMemory | Meaning::Breakpoint => {
                return Err(format!("計算でない {raw:?}"));
            }
        }
        Ok(())
    }

    /// `at` 番目の、XMM か汎用レジスタの値。スカラーの命令が読む下位だけにする
    fn source(&self, raw: &Instruction, at: u32, bytes: usize) -> u128 {
        if raw.op_kind(at) != OpKind::Register {
            return raw.immediate(at).into();
        }
        let reg = raw.op_register(at);
        if reg.is_xmm() {
            self.vectors[reg.number()] & mask(bytes)
        } else {
            self.get(reg).into()
        }
    }

    fn vector(&mut self, inst: &Inst) {
        use Mnemonic as M;
        let raw = &inst.raw;
        let dst = raw.op0_register().number();
        let name = u128::from(raw.mnemonic() as u16);
        // 読むのが下位だけの命令
        let bytes = match (inst.meaning, raw.mnemonic()) {
            (_, M::Cvtss2sd | M::Ucomiss | M::Comiss) => 4,
            (_, M::Cvtsd2ss | M::Cvttsd2si | M::Ucomisd | M::Comisd) => 8,
            (
                Meaning::Vector {
                    write: Lane::Low(bytes),
                    ..
                },
                _,
            ) => bytes,
            (_, M::Vcvtph2ps | M::Pmovsxbw | M::Pmovsxwd | M::Pmovzxbw | M::Pmovzxwd) => 8,
            (_, M::Punpcklbw | M::Punpcklwd | M::Punpckldq | M::Punpcklqdq | M::Pclmulqdq) => 8,
            _ => 16,
        };
        let sources = |from: u32| -> Vec<u128> {
            std::iter::once(name)
                .chain((from..raw.op_count()).map(|at| self.source(raw, at, bytes)))
                .collect()
        };
        match inst.meaning {
            Meaning::MoveVector => {
                if raw.op0_register().is_xmm() {
                    self.vectors[dst] = self.source(raw, 1, 16);
                } else {
                    let value = self.vectors[raw.op1_register().number()];
                    self.set(raw.op0_register(), value as u64);
                }
            }
            Meaning::ClearVector => {
                self.vectors[dst] ^= self.vectors[raw.op1_register().number()];
            }
            Meaning::Vector { write, old } => {
                // VCVTPS2PH は、書く方が先に並ぶ
                let mut parts = sources(1);
                if old {
                    parts.push(self.source(raw, 0, bytes));
                }
                let value = blend(&parts);
                self.raise(value);
                self.vectors[dst] = match write {
                    Lane::Whole if raw.mnemonic() == M::Vcvtps2ph => value & mask(8),
                    Lane::Whole => value,
                    Lane::Low(bytes) => self.vectors[dst] & !mask(bytes) | value & mask(bytes),
                };
            }
            Meaning::Sha256Rounds => {
                let mut parts = sources(0);
                parts.push(self.vectors[0] & mask(8));
                self.vectors[dst] = blend(&parts);
            }
            Meaning::ToGeneral => {
                let value = blend(&sources(1));
                self.raise(value);
                self.set(raw.op0_register(), value as u64);
            }
            _ => {
                let value = blend(&sources(0));
                self.raise(value);
                self.flags = Flags {
                    cf: value & 1 != 0,
                    zf: value & 2 != 0,
                    pf: value & 4 != 0,
                    ..Flags::default()
                };
            }
        }
    }

    /// 起きた例外の代わり
    fn raise(&mut self, value: u128) {
        self.control |= 1 << ((value >> 64) as u32 % 6);
    }
}

fn is_high(reg: Register) -> bool {
    matches!(
        reg,
        Register::AH | Register::CH | Register::DH | Register::BH
    )
}

/// 1 台を動かす
pub struct Machine<'a> {
    program: &'a Program,
    pub world: World<'a>,
    pub cpu: Cpu,
    pc: u64,
}

/// 予測が外れた先を、これだけ進める
const SPECULATIVE_STEPS: usize = 40;

impl<'a> Machine<'a> {
    pub fn new(program: &'a Program, world: World<'a>, pc: u64) -> Self {
        let secrets = world.secrets;
        let mut general = std::array::from_fn(|at| secrets.left_over(at));
        general[STATE] = secrets.base;
        general[BUDGET] = secrets.budget as u64;
        for (guest, host) in pins() {
            general[host] = world.fields[guest];
        }
        let wide = |at: usize| {
            u128::from(secrets.left_over(at)) << 64 | u128::from(secrets.left_over(at + 1))
        };
        let cpu = Cpu {
            general,
            vectors: std::array::from_fn(|at| wide(16 + 2 * at)),
            flags: Flags::from_word(secrets.left_over(64)),
            control: world.fields[super::world::MXCSR] as u32,
        };
        Self {
            program,
            world,
            cpu,
            pc,
        }
    }

    pub fn run(mut self) -> Outcome<Visible> {
        let mut at = 0;
        // 先頭を通らずに同じ命令へ戻れば、この数を超える
        for _ in 0..self.program.insts.len() {
            let start = self.program.insts[at].start;
            match self.step(at) {
                Ok(Step::To(next)) => at = next,
                Ok(Step::End(end)) => {
                    let left = self.left();
                    let mut visible = self.world.finish(end, left);
                    visible.append(self.cpu.control.into());
                    return Ok(visible);
                }
                Err(reason) => {
                    return Err(format!(
                        "{start} ({:?}): {reason}",
                        self.program.insts[at].raw
                    ));
                }
            }
        }
        Err("先頭を通らずに繰り返す".into())
    }

    fn left(&self) -> i64 {
        self.cpu.general[BUDGET] as i64
    }

    fn landing(&self, position: u64) -> Outcome<usize> {
        let index = self.program.starts.get(position as usize).copied();
        match index.flatten() {
            Some(index) => Ok(index as usize),
            None => Err(format!("命令の先頭でない {position:#x} へ進む")),
        }
    }

    /// 1 命令を動かす。条件分岐では、逆の側も投機実行として進める
    fn step(&mut self, at: usize) -> Outcome<Step> {
        let inst = self.program.insts[at];
        let raw = &inst.raw;
        self.world.record(inst.start as u64);
        let next = match inst.meaning {
            Meaning::Breakpoint => return Err("INT3 に届いた".into()),
            Meaning::Jump => {
                if let Some(stub) = inst.stub {
                    return self.leave(stub).map(Step::End);
                }
                raw.near_branch64()
            }
            Meaning::JumpIf(condition) => {
                let sides = [inst.end as u64, raw.near_branch64()];
                let taken = usize::from(self.cpu.holds(condition));
                self.speculate(sides[1 - taken])?;
                sides[taken]
            }
            Meaning::JumpMemory => {
                let address = self.cpu.address(raw);
                self.check_pins()?;
                let (index, left) = (self.cpu.general[RCX], self.left());
                let end = self.world.follow_link(self.pc, address, index, left)?;
                return Ok(Step::End(end));
            }
            _ => {
                self.compute(&inst)?;
                inst.end as u64
            }
        };
        if next == 0 {
            self.check_pins()?;
            return Ok(Step::End(self.world.looped(self.left())?));
        }
        Ok(Step::To(self.landing(next)?))
    }

    fn compute(&mut self, inst: &Inst) -> Outcome {
        let raw = &inst.raw;
        // 番地を計算するだけの LEA RIP は、機械語の中の番地になる
        if inst.meaning == Meaning::Address && raw.is_ip_rel_memory_operand() {
            let address = self.world.secrets.code.wrapping_add(self.cpu.address(raw));
            self.cpu.set(raw.op0_register(), address);
            return Ok(());
        }
        let kinds = (0..raw.op_count()).map(|at| (at, raw.op_kind(at)));
        for (at, kind) in kinds {
            let used = match kind {
                OpKind::Register => vec![raw.op_register(at)],
                OpKind::Memory => vec![raw.memory_base(), raw.memory_index()],
                _ => vec![],
            };
            let stack = |reg: &Register| {
                reg.is_gpr() && [RSP, RBP].contains(&reg.full_register().number()) && !is_high(*reg)
            };
            if used.iter().any(stack) {
                return Err("ホストのスタックのレジスタを使う".into());
            }
        }
        // 残りが足りないのに書くと、戻った後にもう一度動いて、2 回書く
        if raw.op_count() > 0
            && raw.op0_kind() == OpKind::Memory
            && !matches!(inst.meaning, Meaning::Sum { keep: false, .. })
            && self.left() < 0
            && !self.world.speculative
        {
            return Err("残りが足りないのに書く".into());
        }
        self.cpu.compute(inst, &mut self.world)?;
        if self.cpu.general[STATE] != self.world.secrets.base {
            return Err("状態の基準を壊した".into());
        }
        Ok(())
    }

    fn check_pins(&self) -> Outcome {
        for (guest, host) in pins() {
            if self.cpu.general[host] != self.world.fields[guest] {
                return Err(format!("ゲストの {guest} 番が、状態の欄と違う"));
            }
        }
        Ok(())
    }

    fn leave(&mut self, stub: Stub) -> Outcome<End> {
        if stub == Stub::Dispatch {
            self.check_pins()?;
        }
        let [reason, argument] = [RAX, RCX].map(|reg| self.cpu.general[reg]);
        self.world
            .at_stub(self.pc, stub, argument, reason, self.left())
    }

    /// 予測が外れたときに進む側。読み書きの番地だけを確かめ、何も残さない
    fn speculate(&mut self, from: u64) -> Outcome {
        if self.world.speculative || from == 0 {
            return Ok(());
        }
        let (cpu, noise) = (self.cpu.clone(), Rng(self.world.noise.0));
        self.world.speculative = true;
        let result = self.wander(from);
        self.world.speculative = false;
        self.world.noise = noise;
        self.cpu = cpu;
        result.map_err(|reason| format!("予測が外れた先の {reason}"))
    }

    fn wander(&mut self, from: u64) -> Outcome {
        let mut at = self.landing(from)?;
        for _ in 0..SPECULATIVE_STEPS {
            let inst = self.program.insts[at];
            let next = match inst.meaning {
                Meaning::Breakpoint | Meaning::JumpMemory => return Ok(()),
                Meaning::Jump if inst.stub.is_some() => return Ok(()),
                Meaning::Jump => inst.raw.near_branch64(),
                Meaning::JumpIf(condition) => {
                    // ここでの予測も外れうる
                    let wrong = self.world.noise.below(4) == 0;
                    if self.cpu.holds(condition) != wrong {
                        inst.raw.near_branch64()
                    } else {
                        inst.end as u64
                    }
                }
                Meaning::Divide { .. } => match self.compute(&inst) {
                    Ok(()) => inst.end as u64,
                    Err(_) => return Ok(()),
                },
                _ => {
                    self.compute(&inst)
                        .map_err(|reason| format!("{} ({:?}): {reason}", inst.start, inst.raw))?;
                    inst.end as u64
                }
            };
            if next == 0 {
                return Ok(());
            }
            at = self.landing(next)?;
        }
        Ok(())
    }
}

enum Step {
    To(usize),
    End(End),
}

const _: () = assert!(FIELDS == 40);

/// 知っている命令の名前の全て
#[cfg(test)]
pub fn known() -> std::collections::BTreeSet<String> {
    Mnemonic::values()
        .filter(|mnemonic| meaning(*mnemonic).is_some())
        .map(|mnemonic| format!("{mnemonic:?}"))
        .collect()
}

#[cfg(all(test, target_arch = "x86_64"))]
pub mod native;
