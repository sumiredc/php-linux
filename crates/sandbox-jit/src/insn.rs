//! 解読したゲストの命令。変換器は、命令の語ではなく、この型だけを見て機械語を作る。
//!
//! 意味は kwemu (ABI 7) に合わせてある。変換器が満たすこと:
//!
//! - `sf` が false なら 32 ビットの演算で、結果は 64 ビットにゼロ拡張して書く。
//! - `Reg::Zr` は 0 として読み、書き込みは捨てる。
//! - 命令が使うレジスタは、書き込む前に全て読む (書き込み先と重なることがある)。
//! - `offset` は、断りがなければ、その命令の pc からの距離。

use crate::features::Features;

/// 汎用レジスタ。符号の 31 番は、命令によって SP か XZR を指す。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reg {
    /// X0〜X30
    X(u8),
    Sp,
    Zr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Insn {
    /// 整数のデータ処理。メモリと pc には触らない
    Data(Data),
    /// ADR、ADRP。`page` なら、pc のページの先頭からの距離
    Address { rd: Reg, page: bool, offset: i64 },

    /// B、BL。`link` なら、次の命令の pc を X30 に書く
    Branch { link: bool, offset: i64 },
    /// B.cond
    BranchIf { condition: Condition, offset: i64 },
    /// CBZ、CBNZ (`nonzero`)
    CompareBranch {
        sf: bool,
        nonzero: bool,
        rt: Reg,
        offset: i64,
    },
    /// TBZ、TBNZ (`nonzero`)
    TestBranch {
        nonzero: bool,
        rt: Reg,
        bit: u8,
        offset: i64,
    },
    /// BR、BLR (`link`)、RET。飛び先は、ビット 55 が 0 なら、上位 8 ビットを 0 にした値で、
    /// その処理は共通コード ([`crate::block::Stub::Dispatch`]) が行う
    BranchRegister { link: bool, rn: Reg },
    /// SVC。pc を進め、`KW_EV_SYSCALL` で戻る
    Syscall,

    /// ヒント、バリア、プリフェッチ。CPU が 1 つなので、何もしない
    Nop,
    /// MRS
    ReadSystem { rt: Reg, value: SystemValue },
    /// MSR
    WriteSystem { rt: Reg, register: SystemRegister },

    /// 普通の読み書きと、LDAR、STLR、LDAPR
    Access(Access),
    /// DC ZVA。`address` を含む、64 バイト境界の 64 バイトを 0 にする。フォールトの番地は、揃える前の `address`
    ZeroBlock { address: Reg },
    /// LDXR、STXR、その組と、LDAXR、STLXR など。組なら全体の大きさに揃っていない番地は、
    /// `KW_EV_MISALIGNED` になる。読んだ値は 64 ビットにゼロ拡張する
    ///
    /// モニタは kwemu と同じ物を使う (`crate::engine`)
    Exclusive {
        op: ExclusiveOp,
        /// レジスタ 1 つ分のバイト数の log2
        size: u8,
        data: DataRegisters,
        base: Reg,
    },
    /// スカラーの浮動小数点
    Float(Float),
    /// ベクトルの浮動小数点
    FloatVector(FloatVector),
    /// AES、SHA など
    Crypto(Crypto),
    /// ベクトルの移動、並べ替え、論理演算、整数の計算
    Vector(Vector),
    /// LD1〜LD4、ST1〜ST4、LD1R〜LD4R
    Structure(Structure),
    /// CLREX。排他モニタを閉じる
    ClearExclusive,
    /// LSE の LDADD など。元の値を 64 ビットにゼロ拡張して `rt` に、演算の結果をメモリに書く。
    /// 演算は `1 << size` バイトの幅で行い、最大と最小の符号もその幅で見る。
    /// 揃っていない番地は `KW_EV_MISALIGNED` に、書けないページは書き込みのフォールトになる
    Atomic {
        op: AtomicOp,
        size: u8,
        rs: Reg,
        rt: Reg,
        base: Reg,
    },
    /// LSE の CAS、CASP。メモリが `expected` と同じなら `new` を書く。比較は `1 << size` バイトの
    /// 幅で行う。元の値は、一致したかに関係なく、64 ビットにゼロ拡張して `expected` に入る。
    /// 組なら全体の大きさに揃っていない番地は、`KW_EV_MISALIGNED` になる。
    /// 違っていて何も書かないときも、書けないページは書き込みのフォールトになる
    CompareSwap {
        size: u8,
        expected: DataRegisters,
        new: DataRegisters,
        base: Reg,
    },
}

/// 条件の符号 (0〜15)。14 と 15 は、どちらも常に成り立つ。
pub type Condition = u8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Data {
    /// ADD、SUB (`sub`)。`set_flags` なら NZCV も書く。引き算の C は、借りがなければ 1 (x86 の CF と逆)
    AddSub {
        sf: bool,
        sub: bool,
        set_flags: bool,
        rd: Reg,
        rn: Reg,
        operand: Operand,
    },
    /// AND、ORR、EOR と、`operand` を反転する (`invert`) BIC、ORN、EON。
    /// `set_flags` なら C と V は 0 になる
    Logic {
        sf: bool,
        op: LogicOp,
        invert: bool,
        set_flags: bool,
        rd: Reg,
        rn: Reg,
        operand: Operand,
    },
    /// MOVZ、MOVN。書く値はゼロ拡張まで済んでいる
    Move { rd: Reg, value: u64 },
    /// MOVK。`shift` からの 16 ビットだけを置き換える
    MoveKeep {
        sf: bool,
        rd: Reg,
        value: u16,
        shift: u8,
    },
    /// SBFM、BFM、UBFM。`rotate` は immr、`last` は imms
    Bitfield {
        sf: bool,
        op: BitfieldOp,
        rd: Reg,
        rn: Reg,
        rotate: u8,
        last: u8,
    },
    /// EXTR。`rn:rm` を `lsb` だけ右にずらした下位
    Extract {
        sf: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        lsb: u8,
    },
    /// ADC は `rn + rm + C`、SBC (`sub`) は `rn + !rm + C`
    AddSubCarry {
        sf: bool,
        sub: bool,
        set_flags: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    /// CCMN、CCMP (`sub`)。条件が成り立てば比較の、違えば `otherwise` (NZCV の 4 ビット) のフラグを書く
    CompareIf {
        sf: bool,
        sub: bool,
        condition: Condition,
        otherwise: u8,
        rn: Reg,
        operand: Operand,
    },
    /// CSEL、CSINC、CSINV、CSNEG。条件が成り立てば `rn`、違えば `rm` を反転、+1 の順に加工した値
    Select {
        sf: bool,
        condition: Condition,
        invert: bool,
        increment: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    /// RBIT、REV、CLZ など
    Unary {
        sf: bool,
        op: UnaryOp,
        rd: Reg,
        rn: Reg,
    },
    /// UDIV、SDIV。0 で割ると 0、SDIV の最小値 ÷ -1 は最小値
    Divide {
        sf: bool,
        signed: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    /// LSLV、LSRV、ASRV、RORV。ずらす量は `rm` をレジスタのビット数で割った余り
    ShiftBy {
        sf: bool,
        shift: Shift,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    /// MADD、MSUB (`sub`): `ra ± rn * rm`
    Multiply {
        sf: bool,
        sub: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        ra: Reg,
    },
    /// SMADDL、UMSUBL など: 64 ビットの `ra ± rn * rm`。`rn` と `rm` は下位 32 ビットを拡張して使う
    MultiplyLong {
        signed: bool,
        sub: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        ra: Reg,
    },
    /// SMULH、UMULH: 128 ビットの積の上位 64 ビット
    MultiplyHigh {
        signed: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    /// CRC32B〜X と、`castagnoli` なら CRC32CB〜CX。`rn` の下位 32 ビットに、`rm` の `1 << size` バイトを足す
    Crc32 {
        castagnoli: bool,
        size: u8,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    /// `sf` が false なら 32 ビットに収まる
    Immediate(u64),
    Shifted {
        rm: Reg,
        shift: Shift,
        amount: u8,
    },
    /// `rm` を拡張してから、左に `amount` だけずらす
    Extended {
        rm: Reg,
        extend: Extend,
        amount: u8,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    Left,
    LogicalRight,
    ArithmeticRight,
    RotateRight,
}

/// レジスタの下位 `1 << size` バイトを 64 ビットに拡張する。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extend {
    pub signed: bool,
    pub size: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicOp {
    And,
    Or,
    Xor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitfieldOp {
    Signed,
    /// 書き込み先の、他のビットを残す
    Insert,
    Unsigned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    ReverseBits,
    /// `1 << size` バイトごとに、バイトの順を逆にする
    ReverseBytes {
        size: u8,
    },
    LeadingZeros,
    /// 符号ビットと同じ値が続く数。符号ビット自身は数えない
    LeadingSigns,
}

/// EL0 から書けるシステムレジスタ
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemRegister {
    ThreadPointer,
    /// NZCV。ビット 31〜28 以外は、読むと 0 で、書いても捨てる
    Flags,
    /// 書くと [`FPCR_MASK`] のビットだけが残る
    Fpcr,
    /// 書くと [`FPSR_MASK`] のビットだけが残る
    Fpsr,
}

pub const FPCR_MASK: u32 = 0x07c0_0000;
pub const FPSR_MASK: u32 = 0x0800_009f;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemValue {
    Register(SystemRegister),
    /// CNTVCT_EL0。この命令より前に終えた命令の数 (`kw_cpu` の `icount`)
    Counter,
    Constant(u64),
}

/// 番地は、LDAR などの `aligned` を除き、揃っていなくてよい。フォールトした命令は何も変えない。
///
/// 書き込み先が重なる物 (`LDR X0, [X0], #8` など) は、解読の時点で kwemu に任せてある。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub op: AccessOp,
    /// レジスタ 1 つ分のバイト数の log2。組の 2 つ目は、その直後の番地にある
    pub size: u8,
    pub data: DataRegisters,
    pub address: AddressMode,
    /// 大きさに揃っていない番地は、`KW_EV_MISALIGNED` になる
    pub aligned: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessOp {
    Store,
    /// 残りの上位ビットを 0 にする。ベクトルレジスタは常にこれ
    Load,
    /// 32 ビットに符号拡張し、上位は 0 にする
    LoadSigned32,
    LoadSigned64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataRegisters {
    General(Reg),
    GeneralPair(Reg, Reg),
    /// V0〜V31
    Vector(u8),
    VectorPair(u8, u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressMode {
    /// `[base, #offset]`。`offset` は `base` からの距離
    Offset {
        base: Reg,
        offset: i64,
    },
    /// `[base, #offset]!`。成功したら、使った番地を `base` に書く
    PreIndex {
        base: Reg,
        offset: i64,
    },
    /// `[base], #offset`。`base` の番地を使い、成功したら `offset` を足す
    PostIndex {
        base: Reg,
        offset: i64,
    },
    /// `[base, index, extend #amount]`
    Indexed {
        base: Reg,
        index: Reg,
        extend: Extend,
        amount: u8,
    },
    Literal {
        offset: i64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExclusiveOp {
    /// 読んで、モニタを開く。組の 2 つが同じレジスタなら、2 つ目の値が残る
    Load,
    /// モニタの番地と大きさが同じなら書いて `status` を 0 に、違えばメモリに触らずに
    /// 1 にする。どちらでもモニタを閉じる
    Store { status: Reg },
}

/// メモリの値と `rs` から、メモリに書く値を作る演算
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtomicOp {
    Add,
    /// `rs` のビットを 0 にする
    Clear,
    Xor,
    Or,
    SignedMax,
    SignedMin,
    UnsignedMax,
    UnsignedMin,
    Swap,
}

/// スカラーの浮動小数点の命令。レジスタの番号は V0〜V31 の物で、`double` なら 64 ビット、違えば 32 ビットを使う。
/// V レジスタに書くと、残りの上位は 0 になる。
///
/// 丸め、非正規化数を 0 にするか、既定の NaN は FPCR で決まり、起きた例外は FPSR に足す。NaN の選び方は、変換器では
/// 扱わず、kwemu に任せる ([`crate::x86::translate`])。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Float {
    /// FMOV (即値)
    Constant { rd: u8, value: u64 },
    /// FMOV、FABS、FNEG。NaN でもビットを変えるだけで、FPCR によらない
    Sign {
        double: bool,
        op: SignOp,
        rd: u8,
        rn: u8,
    },
    /// FMOV。汎用レジスタの下位から V レジスタへ
    FromGeneral { place: Place, rd: u8, rn: Reg },
    /// FMOV。汎用レジスタの残りの上位は 0 になる
    ToGeneral { place: Place, rd: Reg, rn: u8 },
    /// FCSEL
    Select {
        double: bool,
        condition: Condition,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    /// FADD、FMAX など
    Binary {
        double: bool,
        op: BinaryOp,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    /// FSQRT
    SquareRoot { double: bool, rd: u8, rn: u8 },
    /// FMADD など。±`ra` ± `rn` × `rm` を 1 回だけ丸める
    MultiplyAdd {
        double: bool,
        negate_product: bool,
        negate_addend: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
    },
    /// FCMP、FCMPE (`signal`)。`rm` がなければ 0.0 と比べる。大小が決まらなければ NZCV は 0011
    Compare {
        double: bool,
        signal: bool,
        rn: u8,
        rm: Option<u8>,
    },
    /// FCCMP、FCCMPE。条件が違えば、比べずに `otherwise` を NZCV に書く
    CompareIf {
        double: bool,
        signal: bool,
        condition: Condition,
        otherwise: u8,
        rn: u8,
        rm: u8,
    },
    /// FCVT
    Convert {
        from: Format,
        to: Format,
        rd: u8,
        rn: u8,
    },
    /// FRINTN など。`exact` (FRINTX) なら、値が変わったときに IXC を立てる
    Round {
        double: bool,
        rounding: Rounding,
        exact: bool,
        rd: u8,
        rn: u8,
    },
    /// FCVTZS など。2 の `fraction` 乗を掛けてから丸める。範囲の外は一番近い端に、NaN は 0 になり、IOC を立てる
    ToInteger {
        double: bool,
        rounding: Rounding,
        unsigned: bool,
        sf: bool,
        fraction: u8,
        rd: IntegerRegister,
        rn: u8,
    },
    /// SCVTF、UCVTF。2 の `fraction` 乗で割った値を、1 回だけ丸める
    FromInteger {
        double: bool,
        unsigned: bool,
        sf: bool,
        fraction: u8,
        rd: u8,
        rn: IntegerRegister,
    },
    /// FJCVTZS。0 の向きに丸め、下位 32 ビットを取る。NZCV は、値が変わらなければ 0100、違えば 0000
    ToJavaScript { rd: Reg, rn: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignOp {
    Copy,
    /// 符号を 0 にする
    Absolute,
    Negate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Multiply,
    Divide,
    Add,
    Subtract,
    /// どちらかが NaN なら、NaN
    Maximum,
    Minimum,
    /// 片方だけが quiet NaN なら、もう片方
    MaximumNumber,
    MinimumNumber,
    /// 積の符号を変える。NaN でも変える
    MultiplyNegate,
}

/// 汎用レジスタとやり取りする、V レジスタの部分
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Low32,
    Low64,
    /// 上位 64 ビット。書いても、下位は残る
    High64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Half,
    Single,
    Double,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    /// 一番近い値。中間なら偶数
    Nearest,
    Up,
    Down,
    Zero,
    /// 一番近い値。中間なら 0 から遠い方
    NearestAway,
    /// FPCR の丸め
    Current,
}

/// 整数の置き場所。V レジスタなら、大きさは `double` と同じ
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntegerRegister {
    General(Reg),
    Vector(u8),
}

/// ベクトルの移動、並べ替え、論理演算、整数の計算。FPCR に関係なく、FPSR は [`Arithmetic`] の飽和でだけ変わる。
///
/// `q` なら 128 ビット、違えば下位の 64 ビットを計算し、上位を 0 にする。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vector {
    /// MOVI、MVNI、FMOV (即値)。どちらの 64 ビットも `value`
    Constant { q: bool, rd: u8, value: u64 },
    /// ORR と、`clear` なら BIC の即値
    ChangeBits {
        q: bool,
        clear: bool,
        rd: u8,
        value: u64,
    },
    /// DUP。`1 << size` バイトの同じ値を並べる
    Duplicate {
        q: bool,
        size: u8,
        rd: u8,
        from: ElementSource,
    },
    /// スカラーの DUP。残りの上位は 0 になる
    Scalar { rd: u8, from: Element },
    /// INS。他の要素は残る
    Insert { to: Element, from: ElementSource },
    /// UMOV と、`signed` なら SMOV。SMOV は `sf` の幅に符号拡張し、上位は 0 になる
    ToGeneral {
        signed: bool,
        sf: bool,
        rd: Reg,
        from: Element,
    },
    /// AND、BSL など
    Logic {
        q: bool,
        op: VectorLogic,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    /// NOT
    Not { q: bool, rd: u8, rn: u8 },
    /// REV16、REV32、REV64。`1 << container` バイトごとに、`1 << size` バイトの要素の順を逆にする
    Reverse {
        q: bool,
        size: u8,
        container: u8,
        rd: u8,
        rn: u8,
    },
    /// RBIT。バイトごとに、ビットの順を逆にする
    ReverseBits { q: bool, rd: u8, rn: u8 },
    /// EXT。`rm:rn` の、`start` バイト目から
    Extract {
        q: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        start: u8,
    },
    /// ZIP1、UZP1、TRN1 と、`second` なら ZIP2 など
    Permute {
        q: bool,
        op: PermuteOp,
        second: bool,
        size: u8,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    /// TBL と、`keep` なら TBX。`rn` から `count` 本 (V31 の次は V0) の表を、`rm` のバイトで引く。
    /// 表の外は、TBL では 0 になり、TBX では元の値が残る
    Lookup {
        q: bool,
        keep: bool,
        count: u8,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    /// 整数の計算
    Arithmetic(Arithmetic),
}

/// V レジスタの、`1 << size` バイトの要素の `index` 番目
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Element {
    pub register: u8,
    pub size: u8,
    pub index: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElementSource {
    /// 下位だけを使う
    General(Reg),
    Element(Element),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VectorLogic {
    And,
    /// BIC: rn & !rm
    AndNot,
    Or,
    /// ORN: rn | !rm
    OrNot,
    Xor,
    /// BSL: rd が 1 のビットは rn、0 なら rm
    Select,
    /// BIT: rm が 1 のビットだけを rn に替える
    InsertTrue,
    /// BIF: rm が 0 のビットだけを rn に替える
    InsertFalse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermuteOp {
    /// 2 つの前半 (`second` なら後半) の要素を、交互に並べる
    Zip,
    /// 2 つをつないだ物の、偶数番 (`second` なら奇数番) の要素
    Unzip,
    /// 偶数番 (`second` なら奇数番) の要素の組
    Transpose,
}

/// ベクトルの整数の計算。要素は `1 << size` バイトで、断りがなければ、要素の幅であふれた分を捨てる。
///
/// 書かない残りの上位は 0 になる。「飽和する」演算では、範囲の外の結果を一番近い端の値にし、1 つでもそうなれば
/// FPSR の QC を 1 にする。0 には戻さない。`signed` は、要素を符号付きと見るか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arithmetic {
    /// ADD、CMEQ、SMAX など。`rn` と `rm` の、同じ位置の要素から
    Binary {
        lanes: Lanes,
        size: u8,
        op: LaneOp,
        rd: u8,
        rn: u8,
        rm: LaneOperand,
    },
    /// ADDP、SMAXP など。`rm:rn` の、隣り合う 2 つずつから
    Pairwise {
        q: bool,
        size: u8,
        op: PairOp,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    /// ABS、CLZ など
    Unary {
        lanes: Lanes,
        size: u8,
        op: LaneUnary,
        rd: u8,
        rn: u8,
    },
    /// SSHR、SHL など。`amount` は、右なら 1〜要素のビット数、左なら 0〜その 1 つ前
    Shift {
        lanes: Lanes,
        size: u8,
        op: LaneShift,
        amount: u8,
        rd: u8,
        rn: u8,
    },
    /// SADDLP、UADDLP と、`accumulate` なら、和を `rd` に足す SADALP、UADALP。
    /// 隣り合う 2 つの和を、2 倍の幅で作る
    AddPairs {
        q: bool,
        size: u8,
        signed: bool,
        accumulate: bool,
        rd: u8,
        rn: u8,
    },
    /// ADDV、SMAXV など。全ての要素から 1 つを作る。`size` が 3 なのは、スカラーの ADDP
    Across {
        q: bool,
        size: u8,
        op: AcrossOp,
        rd: u8,
        rn: u8,
    },
    /// SADDL、UMLAL など。`source` の要素を 2 倍の幅に広げて計算する。`size` は、広げる前の大きさ
    Widen {
        source: Part,
        size: u8,
        signed: bool,
        op: WidenOp,
        rd: u8,
        rn: u8,
        rm: LaneOperand,
    },
    /// SSHLL、USHLL と SHLL。2 倍の幅に広げてから、左に `amount` (0〜広げる前のビット数) ずらす
    WidenShift {
        /// `rn` の上位 64 ビットを使う
        high: bool,
        size: u8,
        signed: bool,
        amount: u8,
        rd: u8,
        rn: u8,
    },
    /// XTN、SHRN、SQXTN など。2 倍の幅の要素を右に `amount` (0〜狭めた後のビット数) ずらして、狭める。
    /// `size` は、狭めた後の大きさ。`result` が上位なら、`rd` の下位は残る
    Narrow {
        result: Part,
        size: u8,
        amount: u8,
        /// 捨てるビットを四捨五入する。`amount` が 0 なら false
        round: bool,
        op: NarrowOp,
        rd: u8,
        rn: u8,
    },
    /// ADDHN、SUBHN (`sub`) と、`round` なら RADDHN、RSUBHN。2 倍の幅の計算の、上位の半分。
    /// `high` なら `rd` の上位に書き、下位は残る
    NarrowHigh {
        high: bool,
        size: u8,
        sub: bool,
        round: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    /// SDOT、UDOT。32 ビットの要素に、同じ位置の 4 つのバイトの積を足す。`rm` の要素は 4 バイト
    Dot {
        q: bool,
        signed: bool,
        rd: u8,
        rn: u8,
        rm: LaneOperand,
    },
}

impl Arithmetic {
    /// FPSR の QC を 1 にすることがある
    pub fn saturates(&self) -> bool {
        match self {
            Self::Binary { op, .. } => matches!(
                op,
                LaneOp::SaturatingAdd { .. }
                    | LaneOp::SaturatingSubtract { .. }
                    | LaneOp::DoublingHigh { .. }
                    | LaneOp::ShiftBy { saturate: true, .. }
            ),
            Self::Unary { op, .. } => matches!(
                op,
                LaneUnary::Absolute { saturate: true }
                    | LaneUnary::Negate { saturate: true }
                    | LaneUnary::Accumulate { .. }
            ),
            Self::Shift { op, .. } => matches!(op, LaneShift::SaturatingLeft { .. }),
            Self::Widen { op, .. } => matches!(
                op,
                WidenOp::Doubling | WidenOp::DoublingAdd | WidenOp::DoublingSubtract
            ),
            Self::Narrow { op, .. } => matches!(op, NarrowOp::Saturate { .. }),
            Self::Pairwise { .. }
            | Self::AddPairs { .. }
            | Self::Across { .. }
            | Self::WidenShift { .. }
            | Self::NarrowHigh { .. }
            | Self::Dot { .. } => false,
        }
    }
}

/// 計算する要素
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lanes {
    /// 一番下の 1 つ (スカラーの形)
    One,
    /// 下位の 64 ビット
    Half,
    Full,
}

/// 狭い方の要素がある場所
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// 一番下の 1 つ (スカラーの形)
    One,
    Low,
    /// 上位の 64 ビット。SADDL2、XTN2 など
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneOperand {
    Register(u8),
    /// どの要素にも、同じ 1 つを使う。掛け算だけにある
    Element(Element),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneOp {
    Add,
    Subtract,
    Multiply,
    /// MLA: rd + rn × rm
    MultiplyAdd,
    /// MLS: rd - rn × rm
    MultiplySubtract,
    /// PMUL。桁上がりのない積の下位
    MultiplyPolynomial,
    /// SHADD、URHADD (`round`) など。あふれない幅での和の半分。`round` なら 1 を足してから半分にする
    HalvingAdd {
        signed: bool,
        round: bool,
    },
    HalvingSubtract {
        signed: bool,
    },
    /// 飽和する
    SaturatingAdd {
        signed: bool,
    },
    SaturatingSubtract {
        signed: bool,
    },
    /// 成り立てば全てのビットが 1、違えば 0
    Compare(LaneCompare),
    /// SSHL、UQRSHL など。`rm` の要素の下位 8 ビットを符号付きの数と見て、正なら左、負なら右にずらす。
    /// `round` なら、右にずらすときに四捨五入する。`saturate` なら飽和する
    ShiftBy {
        signed: bool,
        round: bool,
        saturate: bool,
    },
    Maximum {
        signed: bool,
    },
    Minimum {
        signed: bool,
    },
    /// SABD、UABD と、`accumulate` なら、差の絶対値を `rd` に足す SABA、UABA
    Difference {
        signed: bool,
        accumulate: bool,
    },
    /// SQDMULH、SQRDMULH (`round`)。積の 2 倍の、上位の半分。飽和する
    DoublingHigh {
        round: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneCompare {
    Equal,
    /// CMTST: rn & rm が 0 でない
    AnyBit,
    Greater {
        signed: bool,
    },
    GreaterOrEqual {
        signed: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairOp {
    Add,
    Maximum { signed: bool },
    Minimum { signed: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneUnary {
    /// CLS。符号ビットと同じ値が続く数。符号ビット自身は数えない
    LeadingSigns,
    LeadingZeros,
    /// CNT。1 のビットの数
    CountOnes,
    /// ABS、SQABS。`saturate` なら飽和する
    Absolute {
        saturate: bool,
    },
    Negate {
        saturate: bool,
    },
    /// 符号付きの要素と 0 の比較
    CompareZero(ZeroCompare),
    /// SUQADD (`signed`) は符号付きの `rd` に符号なしの `rn` を、USQADD はその逆を足す。`rd` の範囲に飽和する
    Accumulate {
        signed: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZeroCompare {
    Greater,
    GreaterOrEqual,
    Equal,
    LessOrEqual,
    Less,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneShift {
    /// SSHR、URSRA など。`round` なら四捨五入し、`accumulate` なら `rd` に足す
    Right {
        signed: bool,
        round: bool,
        accumulate: bool,
    },
    Left,
    /// SRI。`rd` の、ずらした値が入らない上位のビットは残る
    InsertRight,
    /// SLI。`rd` の下位のビットは残る
    InsertLeft,
    /// SQSHL、UQSHL、SQSHLU。`from` と `to` は、元と結果が符号付きか。飽和する
    SaturatingLeft {
        from: bool,
        to: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcrossOp {
    Add,
    /// SADDLV、UADDLV。2 倍の幅の和
    AddLong {
        signed: bool,
    },
    Maximum {
        signed: bool,
    },
    Minimum {
        signed: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidenOp {
    Add,
    /// SADDW。`rn` の要素は、始めから 2 倍の幅
    AddWide,
    Subtract,
    SubtractWide,
    /// SABDL、SABAL (`accumulate`)
    Difference {
        accumulate: bool,
    },
    Multiply,
    MultiplyAdd,
    MultiplySubtract,
    /// SQDMULL。積の 2 倍。飽和する
    Doubling,
    /// SQDMLAL。飽和させた積の 2 倍を `rd` に足し、もう 1 度飽和させる
    DoublingAdd,
    DoublingSubtract,
    /// PMULL。桁上がりのない積
    Polynomial,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NarrowOp {
    /// 上位を捨てる
    Truncate,
    /// 飽和する。`from` と `to` は、元と結果が符号付きか
    Saturate { from: bool, to: bool },
}

/// ベクトルの浮動小数点の計算と、そのスカラーの形。FPCR に従い、起きた例外を FPSR に足す。
///
/// 書かない残りの上位は 0 になる。`double` なら要素は倍精度、違えば単精度。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatVector {
    /// FADD、FMLA、FCMEQ など。`rn` と `rm` の、同じ位置の要素から
    Binary {
        lanes: Lanes,
        double: bool,
        op: FloatLaneOp,
        rd: u8,
        rn: u8,
        /// 要素の指定は、積を作る演算だけにある
        rm: LaneOperand,
    },
    /// FADDP、FMAXP など。`rm:rn` の、隣り合う 2 つずつから
    Pairwise {
        q: bool,
        double: bool,
        op: BinaryOp,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    /// 全ての要素から 1 つを作る。FMAXV などの単精度の 4 つと、スカラーの FADDP などの 2 つ。隣どうしから順にまとめる
    Across {
        lanes: Lanes,
        double: bool,
        op: BinaryOp,
        rd: u8,
        rn: u8,
    },
    /// FNEG、FRINTN、SCVTF など
    Unary {
        lanes: Lanes,
        double: bool,
        op: FloatLaneUnary,
        rd: u8,
        rn: u8,
    },
    /// FCVTL。`rn` の下位か、`high` なら上位の 64 ビットの要素を、`from` の次に広い精度にする
    Lengthen {
        high: bool,
        from: Format,
        rd: u8,
        rn: u8,
    },
    /// FCVTN。`from` の要素を次に狭い精度にして、下位の 64 ビットに書く。`high` なら上位に書き、下位は残る
    Shorten {
        high: bool,
        from: Format,
        rd: u8,
        rn: u8,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatLaneOp {
    Basic(BinaryOp),
    /// FMULX。無限大と 0 の積を、例外なしに ±2 にする
    MultiplyExtended,
    /// FMLA と、`negate` なら FMLS。`rd` ± `rn` × `rm` を 1 回だけ丸める
    MultiplyAdd {
        negate: bool,
    },
    /// FABD。差の絶対値
    Difference,
    /// FCMEQ、FACGE (`absolute`) など。成り立てば全てのビットが 1、違うか NaN があれば 0
    Compare {
        compare: FloatCompare,
        absolute: bool,
    },
    /// FRECPS: 2 - `rn` × `rm`。無限大と 0 の積は 0 と見る。1 回だけ丸める
    ReciprocalStep,
    /// FRSQRTS: (3 - `rn` × `rm`) ÷ 2
    ReciprocalRootStep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatCompare {
    /// quiet NaN では IOC を立てない。他の 2 つは立てる
    Equal,
    GreaterOrEqual,
    Greater,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatLaneUnary {
    /// FABS、FNEG。NaN でもビットを変えるだけで、FPCR によらない
    Sign(SignOp),
    SquareRoot,
    /// [`Float::Round`] と同じ
    Round {
        rounding: Rounding,
        exact: bool,
    },
    /// 同じ幅の整数にする。[`Float::ToInteger`] と同じ
    ToInteger {
        rounding: Rounding,
        unsigned: bool,
        fraction: u8,
    },
    /// 同じ幅の整数から。[`Float::FromInteger`] と同じ
    FromInteger {
        unsigned: bool,
        fraction: u8,
    },
    CompareZero(ZeroCompare),
}

/// 暗号の拡張。FPCR と FPSR には関係しない。32 ビットか 64 ビットの要素の 0 番目が、レジスタの一番下にある
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Crypto {
    /// AESE など
    Aes { op: AesOp, rd: u8, rn: u8 },
    /// PMULL、PMULL2 (`high`)。64 ビットの要素の、桁上がりのない積
    Multiply { high: bool, rd: u8, rn: u8, rm: u8 },
    /// SHA1C、SHA1P、SHA1M。`rd` が a〜d、`rn` の一番下が e、`rm` が 4 回分の入力
    Sha1Hash { op: Sha1Op, rd: u8, rn: u8, rm: u8 },
    /// SHA1H。一番下の 32 ビットを左に 30 回し、残りは 0 にする
    Sha1Rotate { rd: u8, rn: u8 },
    /// SHA1SU0
    Sha1Start { rd: u8, rn: u8, rm: u8 },
    /// SHA1SU1
    Sha1Finish { rd: u8, rn: u8 },
    /// SHA256H は a〜d が `rd`、e〜h が `rn` で、新しい a〜d を作る。`second` の SHA256H2 は a〜d が `rn`、
    /// e〜h が `rd` で、新しい e〜h を作る。`rm` は 4 回分の入力
    Sha256Hash {
        second: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    /// SHA256SU0
    Sha256Start { rd: u8, rn: u8 },
    /// SHA256SU1
    Sha256Finish { rd: u8, rn: u8, rm: u8 },
    /// SHA512H、SHA512H2 (`second`)
    Sha512Hash {
        second: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    /// SHA512SU0
    Sha512Start { rd: u8, rn: u8 },
    /// SHA512SU1
    Sha512Finish { rd: u8, rn: u8, rm: u8 },
    /// EOR3: rn ^ rm ^ ra
    ExclusiveOr { rd: u8, rn: u8, rm: u8, ra: u8 },
    /// BCAX: rn ^ (rm & !ra)
    ClearExclusiveOr { rd: u8, rn: u8, rm: u8, ra: u8 },
    /// RAX1: 64 ビットの要素ごとに、rn ^ (rm を左に 1 回した値)
    RotateExclusiveOr { rd: u8, rn: u8, rm: u8 },
    /// XAR: 64 ビットの要素ごとに、rn ^ rm を右に `amount` 回す
    ExclusiveOrRotate { rd: u8, rn: u8, rm: u8, amount: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AesOp {
    /// AESE。`rd` ^ `rn` に、ShiftRows と SubBytes をする
    Encrypt,
    /// AESD。その逆の変換をする
    Decrypt,
    /// AESMC。`rn` の MixColumns
    MixColumns,
    /// AESIMC
    InverseMixColumns,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sha1Op {
    Choose,
    Parity,
    Majority,
}

/// 構造体の読み書き。フォールトした命令は何も変えない。番地は揃っていなくてよい
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Structure {
    pub load: bool,
    pub shape: Shape,
    /// 要素のバイト数の log2
    pub size: u8,
    /// 使うレジスタは、`first` から `count` 本。V31 の次は V0
    pub first: u8,
    pub count: u8,
    /// 最初のバイトの番地
    pub base: Reg,
    /// 成功したら `base` に足す
    pub advance: Option<Advance>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// LD1、ST1 の複数。レジスタの中身が、順に並ぶ。`q` が違えば、読むときに上位を 0 にする
    Whole { q: bool },
    /// LD2〜LD4、ST2〜ST4 の複数。全てのレジスタの 1 つ目の要素、2 つ目の要素、と並ぶ
    Interleaved { q: bool },
    /// 1 要素。他の要素は残る
    One { index: u8 },
    /// LD1R など。1 つの要素を、レジスタの全体に並べる
    Replicate { q: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Advance {
    /// 読み書きした大きさ ([`Structure::bytes`])
    Bytes,
    Register(Reg),
}

impl Structure {
    /// 読み書きする大きさ。64 以下
    pub fn bytes(&self) -> u8 {
        self.count
            * match self.shape {
                Shape::Whole { q } | Shape::Interleaved { q } => {
                    if q {
                        16
                    } else {
                        8
                    }
                }
                Shape::One { .. } | Shape::Replicate { .. } => 1 << self.size,
            }
    }

    /// `number` 本目のレジスタ
    pub fn register(&self, number: u8) -> u8 {
        (self.first + number) % 32
    }
}

impl Insn {
    /// この命令が属する拡張。kwemu で有効なときだけ実行できる
    pub fn features(&self) -> Features {
        match self {
            Self::Data(Data::Crc32 { .. }) => Features::CRC32,
            Self::Atomic { .. } | Self::CompareSwap { .. } => Features::LSE,
            Self::Float(Float::ToJavaScript { .. }) => Features::JSCVT,
            Self::Vector(Vector::Arithmetic(Arithmetic::Dot { .. })) => Features::DOTPROD,
            Self::Crypto(crypto) => match crypto {
                Crypto::Aes { .. } => Features::AES,
                Crypto::Multiply { .. } => Features::PMULL,
                Crypto::Sha1Hash { .. }
                | Crypto::Sha1Rotate { .. }
                | Crypto::Sha1Start { .. }
                | Crypto::Sha1Finish { .. } => Features::SHA1,
                Crypto::Sha256Hash { .. }
                | Crypto::Sha256Start { .. }
                | Crypto::Sha256Finish { .. } => Features::SHA2,
                Crypto::Sha512Hash { .. }
                | Crypto::Sha512Start { .. }
                | Crypto::Sha512Finish { .. } => Features::SHA512,
                Crypto::ExclusiveOr { .. }
                | Crypto::ClearExclusiveOr { .. }
                | Crypto::RotateExclusiveOr { .. }
                | Crypto::ExclusiveOrRotate { .. } => Features::SHA3,
            },
            _ => Features::NONE,
        }
    }

    /// 次の命令には続かない。条件分岐は、分岐しなければ続く
    pub fn ends_block(&self) -> bool {
        matches!(
            self,
            Self::Branch { .. }
                | Self::BranchRegister { .. }
                | Self::Syscall
                // 後の命令は、新しい MXCSR で動かす
                | Self::WriteSystem {
                    register: SystemRegister::Fpcr | SystemRegister::Fpsr,
                    ..
                }
        )
    }
}
