//! x86_64 の機械語。変換器と共通コードが使う形だけを持つ。
//!
//! go-linux の `internal/translate` の `x86asm.go` と `x86decode.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 検証器は変換器を信用しない。そのため [`asm`] と [`decode`] が共有するのは、このファイルの型だけにする。
//! 符号の表や番号をここに置くと、同じ誤りが両方に入り、検証器が気づけない。
//!
//! 命令を足すときは、[`Inst`] とその効果 ([`Inst::reads`] など)、[`asm`]、[`decode`]、テストの一覧に足す。
//! 効果は検証器の前提になるため、CPU の仕様書と照らす。
//!
//! どの処理もバイト列を扱うだけで、ホストの CPU によらない。両方の CPU でコンパイルし、テストする。

pub mod asm;
mod decode;
pub mod processor;
pub mod registers;
pub mod stubs;
#[cfg(test)]
mod tests;
pub mod translate;
pub mod verify;

use crate::features::Features;

/// ゲストで有効な拡張 `guest` のうち、変換してよい物。ホストの拡張が要る命令は、[`translate::supports`] が命令ごとに
/// 確かめる
pub fn usable(guest: Features) -> Features {
    guest
}

/// 汎用レジスタ。符号の番号は [`asm`] と [`decode`] が別々に持つ
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gpr {
    Rax,
    Rcx,
    Rdx,
    Rbx,
    Rsp,
    Rbp,
    Rsi,
    Rdi,
    R8,
    R9,
    R10,
    R11,
    R12,
    R13,
    R14,
    R15,
}

/// XMM レジスタ。1 命令の中の計算と並べ替えだけに使う。変換器が使う 3 つだけで、他は復号しない
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Xmm {
    Xmm0,
    Xmm1,
    Xmm2,
}

/// 浮動小数点の幅。値は XMM の下位にある
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precision {
    Single,
    Double,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatOp {
    Add,
    Mul,
    Sub,
    Div,
    /// dst = √src
    Sqrt,
}

/// 整数に丸める向き
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoundTo {
    /// 一番近い値。中間なら偶数
    Nearest,
    Down,
    Up,
    Zero,
    /// MXCSR の丸め
    Current,
}

/// XMM の中身の並べ替え。`dst` と `src` の両方を読み、`dst` の 128 ビットを書く
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShuffleOp {
    /// PUNPCKLBW。下位 64 ビットのバイトを、`dst` から交互に並べる
    InterleaveBytes,
    /// PUNPCKLWD。同じく 2 バイトずつ
    InterleaveWords,
    /// PUNPCKLDQ。同じく 4 バイトずつ
    InterleaveDoublewords,
    /// PUNPCKLQDQ。`dst` の下位 64 ビットの上に、`src` の下位を置く
    JoinLow,
    /// PUNPCKHQDQ。`dst` の上位 64 ビットの上に、`src` の上位を置く
    JoinHigh,
    /// PSHUFB (SSSE3)。各バイトを、`src` の下位 4 ビットが指す `dst` のバイトにする。ビット 7 が 1 なら 0 にする
    Bytes,
}

/// XMM の要素の大きさ
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Byte,
    Word,
    Doubleword,
}

/// XMM の、同じ位置の要素どうしの計算。`dst` と `src` の両方を読み、`dst` の 128 ビットを書く
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackedOp {
    /// PADDB など。あふれた分は捨てる
    Add,
    /// PSUBB など: dst - src
    Subtract,
    /// PCMPEQB など。等しければ全てのビットが 1、違えば 0
    Equal,
    /// PCMPGTB など。符号付きで dst > src
    Greater,
    /// PMAXSB など。[`Lane::Word`] の他は SSE4.1
    MaximumSigned,
    MinimumSigned,
    /// PMAXUB など。[`Lane::Byte`] の他は SSE4.1
    MaximumUnsigned,
    MinimumUnsigned,
    /// PMULLW、PMULLD (SSE4.1)。積の下位。[`Lane::Byte`] はない
    Multiply,
}

/// `src` は、最後に混ぜる鍵
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AesOp {
    /// AESENC
    Encrypt,
    /// AESENCLAST。MixColumns をしない
    EncryptLast,
    /// AESDECLAST
    DecryptLast,
    /// AESIMC。鍵はなく、`src` の InvMixColumns を `dst` に書く
    InverseMix,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sha256Op {
    /// SHA256RNDS2。XMM0 の下位の 2 つの入力で 2 回進める
    Rounds,
    /// SHA256MSG1
    Start,
    /// SHA256MSG2
    Finish,
}

/// 演算の幅。32 ビットの結果は、64 ビットにゼロ拡張して書かれる
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    W32,
    W64,
}

/// メモリか、レジスタの下位の大きさ
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    B1,
    B2,
    B4,
    B8,
}

impl Size {
    pub const fn bytes(self) -> u8 {
        match self {
            Self::B1 => 1,
            Self::B2 => 2,
            Self::B4 => 4,
            Self::B8 => 8,
        }
    }
}

/// 読んだ値の広げ方
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extend {
    /// 64 ビットまで 0 で埋める
    Zero,
    /// 32 ビットに符号拡張し、その上は 0 で埋める
    Sign32,
    /// 64 ビットに符号拡張する
    Sign64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scale {
    One,
    Eight,
}

/// メモリの番地。base + index × scale + displacement を 64 ビットで計算し、あふれは捨てる。
///
/// 範囲を確かめるときは、`displacement` を 64 ビットに広げてから足す。32 ビットのままでは、2^31 の近くで
/// 負に変わる。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mem {
    pub base: Gpr,
    /// RSP は使えない
    pub index: Option<(Gpr, Scale)>,
    pub displacement: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AluOp {
    Add,
    Or,
    /// CF も足す
    Adc,
    /// CF も引く
    Sbb,
    And,
    Sub,
    Xor,
    /// 引き算のフラグだけを作り、レジスタには書かない
    Cmp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShiftOp {
    RotateLeft,
    RotateRight,
    Left,
    LogicalRight,
    ArithmeticRight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Not,
    Neg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WideOp {
    /// rdx:rax = rax × オペランド (符号なし)
    Mul,
    /// 同じく符号付き
    Imul,
    /// rax = rdx:rax ÷ オペランド、rdx = 余り (符号なし)。0 で割るか、商があふれると例外になる
    Div,
    /// 同じく符号付き
    Idiv,
}

/// 条件
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cond {
    /// OF
    Overflow,
    NotOverflow,
    /// CF
    Below,
    AboveOrEqual,
    /// ZF
    Equal,
    NotEqual,
    /// CF か ZF
    BelowOrEqual,
    Above,
    /// SF
    Sign,
    NotSign,
    /// PF。浮動小数点の比較では、どちらかが NaN
    Parity,
    NotParity,
    /// SF ≠ OF
    Less,
    GreaterOrEqual,
    /// ZF か、SF ≠ OF
    LessOrEqual,
    Greater,
}

/// 命令。
///
/// `relative` は、その命令の直後からの距離。`count` は、1 以上で幅より小さい値だけにする
/// (0 はフラグの扱いが変わるため、代わりに `Move` を使う)。`imm` は、64 ビットの演算では符号拡張する。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inst {
    /// MOV。フラグは変わらない
    Move {
        width: Width,
        dst: Gpr,
        src: Gpr,
    },
    /// 64 ビット全体を `value` にする。一番短い符号を選ぶ。フラグは変わらない
    MoveImmediate {
        dst: Gpr,
        value: u64,
    },
    /// MOV、MOVZX、MOVSX、MOVSXD。[`Extend::Sign32`] は 2 バイトまで、[`Extend::Sign64`] は 4 バイトまで
    Load {
        size: Size,
        extend: Extend,
        dst: Gpr,
        mem: Mem,
    },
    /// `src` の下位を広げる。大きさは `Load` と同じだが、ゼロ拡張は 2 バイトまで (4 バイトは `Move`)
    ExtendRegister {
        size: Size,
        extend: Extend,
        dst: Gpr,
        src: Gpr,
    },
    Store {
        size: Size,
        mem: Mem,
        src: Gpr,
    },
    /// LEA。番地を計算するだけで、メモリには触らない
    Address {
        dst: Gpr,
        mem: Mem,
    },
    /// LEA (RIP 相対)。機械語の中の番地
    CodeAddress {
        dst: Gpr,
        relative: i32,
    },

    /// dst = dst op src
    Alu {
        width: Width,
        op: AluOp,
        dst: Gpr,
        src: Gpr,
    },
    /// dst = dst op imm
    AluImmediate {
        width: Width,
        op: AluOp,
        dst: Gpr,
        imm: i32,
    },
    /// CMP。`reg` から 8 バイトのメモリを引いたフラグを作る
    CompareMemory {
        reg: Gpr,
        mem: Mem,
    },
    /// `a` と `b` の AND のフラグを作る
    Test {
        width: Width,
        a: Gpr,
        b: Gpr,
    },
    TestImmediate {
        width: Width,
        reg: Gpr,
        imm: i32,
    },
    Shift {
        width: Width,
        op: ShiftOp,
        dst: Gpr,
        count: u8,
    },
    /// CL を幅で割った余りだけずらす
    ShiftByCl {
        width: Width,
        op: ShiftOp,
        dst: Gpr,
    },
    /// SHRD。`high`:`dst` を右にずらした下位
    ShiftRightDouble {
        width: Width,
        dst: Gpr,
        high: Gpr,
        count: u8,
    },
    Unary {
        width: Width,
        op: UnaryOp,
        reg: Gpr,
    },
    /// RAX と RDX を使う乗算と除算
    Wide {
        width: Width,
        op: WideOp,
        operand: Gpr,
    },
    /// IMUL。dst = dst × src の下位
    Multiply {
        width: Width,
        dst: Gpr,
        src: Gpr,
    },
    /// CDQ、CQO。RDX の全ビットを RAX の符号にする
    SignOfRax {
        width: Width,
    },
    /// BSWAP
    ReverseBytes {
        width: Width,
        reg: Gpr,
    },
    /// BSR。立っている一番上のビットの番号。`src` が 0 なら、ZF が立ち、`dst` は不定
    /// (実際の CPU では元の値が残り、32 ビットでも上位は 0 にならない)
    HighestBit {
        width: Width,
        dst: Gpr,
        src: Gpr,
    },

    /// CMOVcc。32 ビットなら、条件が偽でも `dst` の上位は 0 になる
    MoveIf {
        width: Width,
        cond: Cond,
        dst: Gpr,
        src: Gpr,
    },
    /// SETcc。`dst` の下位 8 ビットだけを 0 か 1 にする
    SetIf {
        cond: Cond,
        dst: Gpr,
    },
    /// BT。64 ビットのうちの `bit` 番を CF に入れる
    BitTest {
        reg: Gpr,
        bit: u8,
    },
    /// CMC。CF を反転する
    ComplementCarry,
    /// LAHF。SF、ZF、AF、PF、CF を AH に入れる
    FlagsToAh,
    /// SAHF。AH から SF、ZF、AF、PF、CF に入れる
    AhToFlags,
    /// ADD AL, imm。8 ビットの加算で、OF もその幅で決まる
    AddAl {
        imm: i8,
    },

    // 浮動小数点。XMM はメモリを読み書きせず、汎用レジスタとだけやり取りする。例外は全て MXCSR で止めてあり、
    // 起きたことは MXCSR のフラグに残る。`dst` の、書かない部分は元のまま残る
    /// MOVD、MOVQ。`dst` の残りは 0 になる
    GprToXmm {
        width: Width,
        dst: Xmm,
        src: Gpr,
    },
    /// MOVD、MOVQ
    XmmToGpr {
        width: Width,
        dst: Gpr,
        src: Xmm,
    },
    /// XORPS。128 ビットを 0 にする
    ClearXmm {
        reg: Xmm,
    },
    /// ADDSD など。dst = dst op src
    Float {
        precision: Precision,
        op: FloatOp,
        dst: Xmm,
        src: Xmm,
    },
    /// VFMADD231SD など (FMA)。dst = ±(a × b) ± dst を 1 回だけ丸める
    MultiplyAdd {
        precision: Precision,
        negate_product: bool,
        negate_addend: bool,
        dst: Xmm,
        a: Xmm,
        b: Xmm,
    },
    /// UCOMISD、`signal` なら COMISD。どちらかが NaN なら ZF、PF、CF が全て立つ。違いは MXCSR のフラグだけ
    CompareFloat {
        precision: Precision,
        signal: bool,
        a: Xmm,
        b: Xmm,
    },
    /// CVTSD2SS、CVTSS2SD。`from` からもう一方へ
    ConvertFloat {
        from: Precision,
        dst: Xmm,
        src: Xmm,
    },
    /// ROUNDSD、ROUNDSS (SSE4.1)。`inexact` なら、値が変わったことを MXCSR に残す
    RoundFloat {
        precision: Precision,
        to: RoundTo,
        inexact: bool,
        dst: Xmm,
        src: Xmm,
    },
    /// CVTTSD2SI。0 の向きに丸める。収まらないか NaN なら、最小値になる
    DoubleToInteger {
        width: Width,
        dst: Gpr,
        src: Xmm,
    },
    /// CVTSI2SD、CVTSI2SS。64 ビットの符号付きの整数から
    IntegerToFloat {
        precision: Precision,
        dst: Xmm,
        src: Gpr,
    },
    /// VCVTPH2PS (F16C)。下位の 4 つを変換する
    HalfToSingle {
        dst: Xmm,
        src: Xmm,
    },
    /// VCVTPS2PH (F16C)。4 つを MXCSR の丸めで変換する。上位の 64 ビットは 0 になる
    SingleToHalf {
        dst: Xmm,
        src: Xmm,
    },
    /// ベクトルの並べ替え。MXCSR には触らない
    Shuffle {
        op: ShuffleOp,
        dst: Xmm,
        src: Xmm,
    },
    /// 整数の計算。MXCSR には触らない。ない組は [`PackedOp`] にある
    Packed {
        op: PackedOp,
        lane: Lane,
        dst: Xmm,
        src: Xmm,
    },
    /// PMOVSXBW、PMOVZXWD など (SSE4.1)。`src` の下位 64 ビットの要素を 2 倍の幅に広げる。
    /// `from` は元の大きさで、[`Lane::Doubleword`] は使わない
    WidenPacked {
        signed: bool,
        from: Lane,
        dst: Xmm,
        src: Xmm,
    },
    /// AESENC など (AES-NI)
    Aes {
        op: AesOp,
        dst: Xmm,
        src: Xmm,
    },
    /// PCLMULQDQ。`dst` と `src` の下位 64 ビットの、桁上がりのない積
    CarrylessMultiply {
        dst: Xmm,
        src: Xmm,
    },
    /// SHA256RNDS2 など (SHA-NI)
    Sha256 {
        op: Sha256Op,
        dst: Xmm,
        src: Xmm,
    },
    /// STMXCSR
    StoreControl {
        mem: Mem,
    },

    Jump {
        relative: i32,
    },
    JumpIf {
        cond: Cond,
        relative: i32,
    },
    JumpRegister {
        reg: Gpr,
    },
    /// 8 バイトのメモリにある番地へ飛ぶ
    JumpMemory {
        mem: Mem,
    },
    Return,
    /// INT3。実行すると例外 (#BP) になるため、通常の実行では届かない所にだけ置く。
    ///
    /// CPU は、無条件の分岐の直後のバイトを、分岐と分かる前に投機実行することがある。INT3 はそこで止める
    Breakpoint,
}

/// 命令が読み書きする、レジスタの一部
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operand {
    pub reg: Gpr,
    pub part: Part,
}

/// レジスタの一部。書くとき、上位は [`Part::Low32`] では 0 になり、それより狭い物では元のまま残る
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Low8,
    /// ビット 8〜15。RAX だけ (LAHF、SAHF)
    High8,
    Low16,
    Low32,
    Full,
}

impl From<Width> for Part {
    fn from(width: Width) -> Self {
        match width {
            Width::W32 => Self::Low32,
            Width::W64 => Self::Full,
        }
    }
}

impl From<Size> for Part {
    fn from(size: Size) -> Self {
        match size {
            Size::B1 => Self::Low8,
            Size::B2 => Self::Low16,
            Size::B4 => Self::Low32,
            Size::B8 => Self::Full,
        }
    }
}

/// メモリアクセス
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub mem: Mem,
    pub size: Size,
    pub kind: AccessKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessKind {
    Read,
    Write,
    /// 1 つの命令で読んで書く
    ReadWrite,
}

/// フラグの集まり
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags(u8);

impl Flags {
    pub const NONE: Self = Self(0);
    pub const CF: Self = Self(1);
    pub const PF: Self = Self(1 << 1);
    pub const AF: Self = Self(1 << 2);
    pub const ZF: Self = Self(1 << 3);
    pub const SF: Self = Self(1 << 4);
    pub const OF: Self = Self(1 << 5);
    pub const ALL: Self = Self((1 << 6) - 1);

    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

/// フラグへの影響。`defined` にも `unknown` にもない物は、元のまま残る
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FlagEffect {
    pub reads: Flags,
    /// 結果から必ず決まる
    pub defined: Flags,
    /// 不定か、元の値が残りうる。前の値と混ざっていると見なす
    pub unknown: Flags,
}

impl Cond {
    pub const fn flags(self) -> Flags {
        match self {
            Self::Overflow | Self::NotOverflow => Flags::OF,
            Self::Below | Self::AboveOrEqual => Flags::CF,
            Self::Equal | Self::NotEqual => Flags::ZF,
            Self::BelowOrEqual | Self::Above => Flags::CF.with(Flags::ZF),
            Self::Sign | Self::NotSign => Flags::SF,
            Self::Parity | Self::NotParity => Flags::PF,
            Self::Less | Self::GreaterOrEqual => Flags::SF.with(Flags::OF),
            Self::LessOrEqual | Self::Greater => Flags::ZF.with(Flags::SF).with(Flags::OF),
        }
    }
}

const fn part(reg: Gpr, part: Part) -> Option<Operand> {
    Some(Operand { reg, part })
}

impl Mem {
    fn operands(self) -> [Option<Operand>; 2] {
        let index = self.index.and_then(|(index, _)| part(index, Part::Full));
        [part(self.base, Part::Full), index]
    }

    /// 番地の計算に使うレジスタ
    pub fn registers(self) -> impl Iterator<Item = Operand> + use<> {
        self.operands().into_iter().flatten()
    }
}

impl Inst {
    /// 読むレジスタの全て。同じ物が 2 回出ることがある
    pub fn reads(&self) -> impl Iterator<Item = Operand> + use<> {
        let address = self.memory().map(|access| access.mem.registers());
        self.value_reads().chain(address.into_iter().flatten())
    }

    /// 値として読むレジスタ。LAHF などの暗黙の物も含む。
    ///
    /// 触るメモリの番地だけに使う物は含まない ([`Inst::memory`] の `mem` を見る)。番地を計算するだけの
    /// [`Inst::Address`] では含む。
    pub fn value_reads(&self) -> impl Iterator<Item = Operand> + use<> {
        use Gpr::{Rax, Rcx, Rdx, Rsp};
        let operands = match *self {
            Self::Move { width, src, .. } => [part(src, width.into()), None, None],
            Self::ExtendRegister { size, src, .. } | Self::Store { size, src, .. } => {
                [part(src, size.into()), None, None]
            }
            Self::Address { mem, .. } => {
                let [base, index] = mem.operands();
                [base, index, None]
            }
            Self::Alu {
                width, dst, src, ..
            }
            | Self::Multiply { width, dst, src }
            | Self::MoveIf {
                width, dst, src, ..
            } => [part(dst, width.into()), part(src, width.into()), None],
            Self::AluImmediate { width, dst, .. } | Self::Shift { width, dst, .. } => {
                [part(dst, width.into()), None, None]
            }
            Self::CompareMemory { reg, .. } | Self::BitTest { reg, .. } => {
                [part(reg, Part::Full), None, None]
            }
            Self::Test { width, a, b } => [part(a, width.into()), part(b, width.into()), None],
            Self::TestImmediate { width, reg, .. }
            | Self::Unary { width, reg, .. }
            | Self::ReverseBytes { width, reg } => [part(reg, width.into()), None, None],
            Self::ShiftByCl { width, dst, .. } => {
                [part(dst, width.into()), part(Rcx, Part::Low8), None]
            }
            Self::ShiftRightDouble {
                width, dst, high, ..
            } => [part(dst, width.into()), part(high, width.into()), None],
            Self::Wide { width, op, operand } => {
                let high = match op {
                    WideOp::Mul | WideOp::Imul => None,
                    WideOp::Div | WideOp::Idiv => part(Rdx, width.into()),
                };
                [part(Rax, width.into()), part(operand, width.into()), high]
            }
            Self::SignOfRax { width } => [part(Rax, width.into()), None, None],
            // src が 0 なら、幅によらず dst の 64 ビットが残る
            Self::HighestBit { width, dst, src } => {
                [part(src, width.into()), part(dst, Part::Full), None]
            }
            Self::AhToFlags => [part(Rax, Part::High8), None, None],
            Self::AddAl { .. } => [part(Rax, Part::Low8), None, None],
            Self::JumpRegister { reg } => [part(reg, Part::Full), None, None],
            Self::Return => [part(Rsp, Part::Full), None, None],
            Self::GprToXmm { width, src, .. } => [part(src, width.into()), None, None],
            Self::IntegerToFloat { src, .. } => [part(src, Part::Full), None, None],
            Self::MoveImmediate { .. }
            | Self::Load { .. }
            | Self::CodeAddress { .. }
            | Self::SetIf { .. }
            | Self::ComplementCarry
            | Self::FlagsToAh
            | Self::ClearXmm { .. }
            | Self::Float { .. }
            | Self::MultiplyAdd { .. }
            | Self::CompareFloat { .. }
            | Self::ConvertFloat { .. }
            | Self::RoundFloat { .. }
            | Self::HalfToSingle { .. }
            | Self::SingleToHalf { .. }
            | Self::Shuffle { .. }
            | Self::Packed { .. }
            | Self::WidenPacked { .. }
            | Self::Aes { .. }
            | Self::CarrylessMultiply { .. }
            | Self::Sha256 { .. }
            | Self::XmmToGpr { .. }
            | Self::DoubleToInteger { .. }
            | Self::StoreControl { .. }
            | Self::Jump { .. }
            | Self::JumpIf { .. }
            | Self::JumpMemory { .. }
            | Self::Breakpoint => [None; 3],
        };
        operands.into_iter().flatten()
    }

    /// 書くレジスタ。書かない部分の扱いは [`Part`] にある
    pub fn writes(&self) -> impl Iterator<Item = Operand> + use<> {
        use Gpr::{Rax, Rdx, Rsp};
        let operands = match *self {
            Self::Alu { op: AluOp::Cmp, .. } | Self::AluImmediate { op: AluOp::Cmp, .. } => {
                [None; 2]
            }
            Self::Move { width, dst, .. }
            | Self::Alu { width, dst, .. }
            | Self::AluImmediate { width, dst, .. }
            | Self::Shift { width, dst, .. }
            | Self::ShiftByCl { width, dst, .. }
            | Self::ShiftRightDouble { width, dst, .. }
            | Self::Unary {
                width, reg: dst, ..
            }
            | Self::Multiply { width, dst, .. }
            | Self::ReverseBytes { width, reg: dst }
            | Self::XmmToGpr { width, dst, .. }
            | Self::DoubleToInteger { width, dst, .. }
            | Self::MoveIf { width, dst, .. } => [part(dst, width.into()), None],
            Self::MoveImmediate { dst, .. }
            | Self::Address { dst, .. }
            | Self::CodeAddress { dst, .. }
            // 32 ビットでも、上位が 0 になるとは限らない
            | Self::HighestBit { dst, .. } => [part(dst, Part::Full), None],
            Self::Load {
                size, extend, dst, ..
            }
            | Self::ExtendRegister {
                size, extend, dst, ..
            } => {
                let written = match (extend, size) {
                    (Extend::Sign64, _) | (Extend::Zero, Size::B8) => Part::Full,
                    (Extend::Sign32 | Extend::Zero, _) => Part::Low32,
                };
                [part(dst, written), None]
            }
            Self::Wide { width, .. } => [part(Rax, width.into()), part(Rdx, width.into())],
            Self::SignOfRax { width } => [part(Rdx, width.into()), None],
            Self::SetIf { dst, .. } => [part(dst, Part::Low8), None],
            Self::FlagsToAh => [part(Rax, Part::High8), None],
            Self::AddAl { .. } => [part(Rax, Part::Low8), None],
            Self::Return => [part(Rsp, Part::Full), None],
            Self::Store { .. }
            | Self::CompareMemory { .. }
            | Self::Test { .. }
            | Self::TestImmediate { .. }
            | Self::BitTest { .. }
            | Self::ComplementCarry
            | Self::AhToFlags
            | Self::ClearXmm { .. }
            | Self::Float { .. }
            | Self::MultiplyAdd { .. }
            | Self::CompareFloat { .. }
            | Self::ConvertFloat { .. }
            | Self::RoundFloat { .. }
            | Self::HalfToSingle { .. }
            | Self::SingleToHalf { .. }
            | Self::Shuffle { .. }
            | Self::Packed { .. }
            | Self::WidenPacked { .. }
            | Self::Aes { .. }
            | Self::CarrylessMultiply { .. }
            | Self::Sha256 { .. }
            | Self::GprToXmm { .. }
            | Self::IntegerToFloat { .. }
            | Self::StoreControl { .. }
            | Self::Jump { .. }
            | Self::JumpIf { .. }
            | Self::JumpRegister { .. }
            | Self::JumpMemory { .. }
            | Self::Breakpoint => [None; 2],
        };
        operands.into_iter().flatten()
    }

    /// 触るメモリ。どの命令も 1 か所まで
    pub fn memory(&self) -> Option<Access> {
        let (mem, size, kind) = match *self {
            Self::Load { size, mem, .. } => (mem, size, AccessKind::Read),
            Self::Store { size, mem, .. } => (mem, size, AccessKind::Write),
            Self::StoreControl { mem } => (mem, Size::B4, AccessKind::Write),
            Self::CompareMemory { mem, .. } | Self::JumpMemory { mem } => {
                (mem, Size::B8, AccessKind::Read)
            }
            Self::Return => {
                let top = Mem {
                    base: Gpr::Rsp,
                    index: None,
                    displacement: 0,
                };
                (top, Size::B8, AccessKind::Read)
            }
            Self::Move { .. }
            | Self::MoveImmediate { .. }
            | Self::ExtendRegister { .. }
            | Self::Address { .. }
            | Self::CodeAddress { .. }
            | Self::Alu { .. }
            | Self::AluImmediate { .. }
            | Self::Test { .. }
            | Self::TestImmediate { .. }
            | Self::Shift { .. }
            | Self::ShiftByCl { .. }
            | Self::ShiftRightDouble { .. }
            | Self::Unary { .. }
            | Self::Wide { .. }
            | Self::Multiply { .. }
            | Self::SignOfRax { .. }
            | Self::ReverseBytes { .. }
            | Self::HighestBit { .. }
            | Self::MoveIf { .. }
            | Self::SetIf { .. }
            | Self::BitTest { .. }
            | Self::ComplementCarry
            | Self::FlagsToAh
            | Self::AhToFlags
            | Self::AddAl { .. }
            | Self::GprToXmm { .. }
            | Self::XmmToGpr { .. }
            | Self::ClearXmm { .. }
            | Self::Float { .. }
            | Self::MultiplyAdd { .. }
            | Self::CompareFloat { .. }
            | Self::ConvertFloat { .. }
            | Self::RoundFloat { .. }
            | Self::HalfToSingle { .. }
            | Self::SingleToHalf { .. }
            | Self::Shuffle { .. }
            | Self::Packed { .. }
            | Self::WidenPacked { .. }
            | Self::Aes { .. }
            | Self::CarrylessMultiply { .. }
            | Self::Sha256 { .. }
            | Self::DoubleToInteger { .. }
            | Self::IntegerToFloat { .. }
            | Self::Jump { .. }
            | Self::JumpIf { .. }
            | Self::JumpRegister { .. }
            | Self::Breakpoint => return None,
        };
        Some(Access { mem, size, kind })
    }

    /// 読む XMM。下位だけを書く命令は、残りの部分が元のまま残るため、`dst` も含む
    pub fn xmm_reads(&self) -> impl Iterator<Item = Xmm> + use<> {
        let read = match *self {
            Self::XmmToGpr { src, .. }
            | Self::DoubleToInteger { src, .. }
            | Self::HalfToSingle { src, .. }
            | Self::SingleToHalf { src, .. }
            | Self::WidenPacked { src, .. }
            | Self::Aes {
                op: AesOp::InverseMix,
                src,
                ..
            } => [Some(src), None, None],
            Self::Float { dst, src, .. }
            | Self::Shuffle { dst, src, .. }
            | Self::Packed { dst, src, .. }
            | Self::Aes { dst, src, .. }
            | Self::CarrylessMultiply { dst, src }
            | Self::ConvertFloat { dst, src, .. }
            | Self::RoundFloat { dst, src, .. } => [Some(dst), Some(src), None],
            // 2 回分の入力は、必ず XMM0 から読む
            Self::Sha256 { op, dst, src } => {
                let input = matches!(op, Sha256Op::Rounds).then_some(Xmm::Xmm0);
                [Some(dst), Some(src), input]
            }
            Self::CompareFloat { a, b, .. } => [Some(a), Some(b), None],
            Self::MultiplyAdd { dst, a, b, .. } => [Some(dst), Some(a), Some(b)],
            Self::IntegerToFloat { dst, .. } => [Some(dst), None, None],
            _ => [None; 3],
        };
        read.into_iter().flatten()
    }

    /// 書く XMM。前の値が残る部分は [`Inst::xmm_reads`] にある
    pub fn xmm_writes(&self) -> Option<Xmm> {
        match *self {
            Self::GprToXmm { dst, .. }
            | Self::ClearXmm { reg: dst }
            | Self::Float { dst, .. }
            | Self::Shuffle { dst, .. }
            | Self::Packed { dst, .. }
            | Self::WidenPacked { dst, .. }
            | Self::Aes { dst, .. }
            | Self::CarrylessMultiply { dst, .. }
            | Self::Sha256 { dst, .. }
            | Self::MultiplyAdd { dst, .. }
            | Self::ConvertFloat { dst, .. }
            | Self::RoundFloat { dst, .. }
            | Self::IntegerToFloat { dst, .. }
            | Self::HalfToSingle { dst, .. }
            | Self::SingleToHalf { dst, .. } => Some(dst),
            _ => None,
        }
    }

    /// 値によっては、除算の例外 (#DE) を起こす。メモリのフォールトは含まない
    pub fn can_raise_divide_error(&self) -> bool {
        match *self {
            Self::Wide { op, .. } => match op {
                WideOp::Div | WideOp::Idiv => true,
                WideOp::Mul | WideOp::Imul => false,
            },
            Self::Move { .. }
            | Self::MoveImmediate { .. }
            | Self::Load { .. }
            | Self::ExtendRegister { .. }
            | Self::Store { .. }
            | Self::Address { .. }
            | Self::CodeAddress { .. }
            | Self::Alu { .. }
            | Self::AluImmediate { .. }
            | Self::CompareMemory { .. }
            | Self::Test { .. }
            | Self::TestImmediate { .. }
            | Self::Shift { .. }
            | Self::ShiftByCl { .. }
            | Self::ShiftRightDouble { .. }
            | Self::Unary { .. }
            | Self::Multiply { .. }
            | Self::SignOfRax { .. }
            | Self::ReverseBytes { .. }
            | Self::HighestBit { .. }
            | Self::MoveIf { .. }
            | Self::SetIf { .. }
            | Self::BitTest { .. }
            | Self::ComplementCarry
            | Self::FlagsToAh
            | Self::AhToFlags
            | Self::AddAl { .. }
            | Self::GprToXmm { .. }
            | Self::XmmToGpr { .. }
            | Self::ClearXmm { .. }
            | Self::Float { .. }
            | Self::MultiplyAdd { .. }
            | Self::CompareFloat { .. }
            | Self::ConvertFloat { .. }
            | Self::RoundFloat { .. }
            | Self::HalfToSingle { .. }
            | Self::SingleToHalf { .. }
            | Self::Shuffle { .. }
            | Self::Packed { .. }
            | Self::WidenPacked { .. }
            | Self::Aes { .. }
            | Self::CarrylessMultiply { .. }
            | Self::Sha256 { .. }
            | Self::DoubleToInteger { .. }
            | Self::IntegerToFloat { .. }
            | Self::StoreControl { .. }
            | Self::Jump { .. }
            | Self::JumpIf { .. }
            | Self::JumpRegister { .. }
            | Self::JumpMemory { .. }
            | Self::Return
            | Self::Breakpoint => false,
        }
    }

    pub fn flags(&self) -> FlagEffect {
        const CF: Flags = Flags::CF;
        const AF: Flags = Flags::AF;
        const OF: Flags = Flags::OF;
        const ALL: Flags = Flags::ALL;
        const AH: Flags = ALL.without(OF);
        // `defined` の他の物を、残すか (keeps)、全て不定にするか (rest_unknown)
        let keeps = |defined| FlagEffect {
            defined,
            ..FlagEffect::default()
        };
        let rest_unknown = |defined| FlagEffect {
            defined,
            unknown: ALL.without(defined),
            ..FlagEffect::default()
        };
        let reads = |reads| FlagEffect {
            reads,
            ..FlagEffect::default()
        };
        match *self {
            Self::Alu { op, .. } | Self::AluImmediate { op, .. } => match op {
                AluOp::Add | AluOp::Sub | AluOp::Cmp => keeps(ALL),
                AluOp::Adc | AluOp::Sbb => FlagEffect {
                    reads: CF,
                    ..keeps(ALL)
                },
                AluOp::And | AluOp::Or | AluOp::Xor => rest_unknown(ALL.without(AF)),
            },
            Self::Test { .. } | Self::TestImmediate { .. } => rest_unknown(ALL.without(AF)),
            Self::CompareMemory { .. }
            | Self::AddAl { .. }
            // OF、SF、AF は 0 になる
            | Self::CompareFloat { .. }
            | Self::Unary {
                op: UnaryOp::Neg, ..
            } => keeps(ALL),
            // OF は 1 だけずらすときに限り決まる
            Self::Shift { op, count, .. } => {
                let of = if count == 1 { OF } else { Flags::NONE };
                match op {
                    ShiftOp::RotateLeft | ShiftOp::RotateRight => FlagEffect {
                        defined: CF.with(of),
                        unknown: OF.without(of),
                        ..FlagEffect::default()
                    },
                    ShiftOp::Left | ShiftOp::LogicalRight | ShiftOp::ArithmeticRight => {
                        rest_unknown(AH.without(AF).with(of))
                    }
                }
            }
            Self::ShiftRightDouble { count, .. } => {
                let of = if count == 1 { OF } else { Flags::NONE };
                rest_unknown(AH.without(AF).with(of))
            }
            // CL が 0 なら、どのフラグも変わらない
            Self::ShiftByCl { op, .. } => FlagEffect {
                unknown: match op {
                    ShiftOp::RotateLeft | ShiftOp::RotateRight => CF.with(OF),
                    ShiftOp::Left | ShiftOp::LogicalRight | ShiftOp::ArithmeticRight => ALL,
                },
                ..FlagEffect::default()
            },
            Self::Multiply { .. }
            | Self::Wide {
                op: WideOp::Mul | WideOp::Imul,
                ..
            } => rest_unknown(CF.with(OF)),
            Self::Wide {
                op: WideOp::Div | WideOp::Idiv,
                ..
            } => rest_unknown(Flags::NONE),
            Self::HighestBit { .. } => rest_unknown(Flags::ZF),
            Self::BitTest { .. } => FlagEffect {
                defined: CF,
                unknown: AH.without(CF).without(Flags::ZF).with(OF),
                ..FlagEffect::default()
            },
            Self::ComplementCarry => FlagEffect {
                reads: CF,
                ..keeps(CF)
            },
            Self::FlagsToAh => reads(AH),
            Self::AhToFlags => keeps(AH),
            Self::MoveIf { cond, .. } | Self::SetIf { cond, .. } | Self::JumpIf { cond, .. } => {
                reads(cond.flags())
            }
            Self::Move { .. }
            | Self::MoveImmediate { .. }
            | Self::Load { .. }
            | Self::ExtendRegister { .. }
            | Self::Store { .. }
            | Self::Address { .. }
            | Self::CodeAddress { .. }
            | Self::Unary {
                op: UnaryOp::Not, ..
            }
            | Self::SignOfRax { .. }
            | Self::ReverseBytes { .. }
            | Self::GprToXmm { .. }
            | Self::XmmToGpr { .. }
            | Self::ClearXmm { .. }
            | Self::Float { .. }
            | Self::MultiplyAdd { .. }
            | Self::ConvertFloat { .. }
            | Self::RoundFloat { .. }
            | Self::HalfToSingle { .. }
            | Self::SingleToHalf { .. }
            | Self::Shuffle { .. }
            | Self::Packed { .. }
            | Self::WidenPacked { .. }
            | Self::Aes { .. }
            | Self::CarrylessMultiply { .. }
            | Self::Sha256 { .. }
            | Self::DoubleToInteger { .. }
            | Self::IntegerToFloat { .. }
            | Self::StoreControl { .. }
            | Self::Jump { .. }
            | Self::JumpRegister { .. }
            | Self::JumpMemory { .. }
            | Self::Return
            | Self::Breakpoint => FlagEffect::default(),
        }
    }
}
