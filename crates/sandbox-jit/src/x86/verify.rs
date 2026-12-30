//! 検証器。変換した 1 ブロックを、実行できる領域に置く前に確かめる (PRD §5.4)。
//!
//! go-linux の `internal/translate/x86verify.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 変換器を信用しない。[`Translation`] の中身は、機械語も `stubs`、`sites`、`links` も、嘘でありうるものとして
//! 扱う。[`verify()`] が Ok を返したブロックでは、次が成り立つ。
//!
//! - 全てのバイトが先頭から順に復号できる。分岐は、このブロックの命令の先頭、共通コード、自分に割り当てられた
//!   [`crate::state::LinkSlot`] だけに進む。
//! - ゲストのメモリには、読み書きの別が合う TLB の照合を通った番地だけで触り、照合した範囲に収まる。ただし、
//!   書き込みの照合を通った番地は、読んでもよい。条件分岐の予測が外れて先へ進んだ間も、番地は「TLB にあるページ
//!   (空きなら 0) + 4096 未満 + 照合した大きさ」に収まる。
//! - ベクトルレジスタには、[`state::VECTOR_REGISTERS`] から決まった距離の、V0〜V31 に収まる番地だけで触る。
//! - XMM は、このブロックで書いてから読む。入ったときに残っている値は、ゲストに届かない。XMM とメモリの間で直接
//!   読み書きする命令は復号しない ([`crate::x86::decode`])。
//! - ホストの CPU にある命令だけを使う。
//! - MXCSR は書き換えず、今の値を [`state::MXCSR`] に書き出すだけ。入るときに決まった値にするため、フラグは
//!   ゲストの計算の結果だけになる。
//! - 状態は、[`crate::state`] の表で許した欄だけを触る。ホストの番地と、残りや TLB から作ったフラグは、
//!   ゲストのレジスタ、フラグ、メモリ、分岐の条件に入らない。
//! - RSP、RBP、状態のレジスタを書かない。残りは、課金と払い戻しだけで変わる。
//! - 先頭で必ず課金し、足りなければ何もせずに戻る。どの繰り返しも先頭を通り、1 回につき 1 以上減る。
//! - 除算の例外が起きない。
//! - 無条件の分岐の直後は INT3 か機械語の終わりで、投機実行がそのまま先へ進んでも止まる。INT3 には届かない。
//! - 次のブロックへ進む所では、[`PINS`] のレジスタが、状態の欄と同じゲストの値を持つ。
//!
//! 次は確かめない。
//!
//! - ゲストの命令の意味どおりに計算しているか、`sites` と `links` の pc が合っているか。差分テストの役目になる。
//!   間違っていても、ゲストが自分の状態を壊すだけで、外には出ない
//! - 間接分岐 (連結と、共通コードの中の分岐) の予測が外れた先の投機実行。CPU は他のブロックの途中など、
//!   ここで確かめた流れにない所へも進みうる
//! - 飛ばした命令の数。[`Translation`] からは分からず、払い戻しの上限だけを確かめる
//!
//! # 前提
//!
//! 実行ループと共通コードが、次を守ること。
//!
//! - TLB のタグは、その組に入るページ番号か空き ([`TlbEntry::EMPTY`])。ページは、その向きに触れるゲストの
//!   メモリだけを指し、書けるページは読める。機械語が動く間は変えない
//! - [`state::INTERRUPT_WORD`] は、読める 4 バイトを指す。[`state::VECTOR_REGISTERS`] は、ゲストの V0〜V31 だけの
//!   512 バイトを指す。[`state::COUNTER`] に番地を入れない
//! - ブロックに入るとき、[`STATE`] と [`BUDGET`] を置き、[`PINS`] を状態の欄から読む
//! - 入るとき、MXCSR のフラグは空で、例外は全て止めてある
//! - 入るときの残りは 0 以上。負の数から引くと、あふれて正になり、残りがあると見なされうる
//! - [`Stub::Miss`] と [`Stub::Step`] で戻した後に、進んだ命令の数が 0 の戻りが続いたら、場所によらず kwemu で
//!   1 命令進める。この 2 つは課金を全て戻しうるため、検証器だけでは、進むことを保証できない。同じ場所かどうかで
//!   判断すると、2 つの [`crate::block::Site`] を交互に使って、いつまでも繰り返せる
//! - 機械語を置く側は、その後ろに続く物との間を INT3 で区切る
//!
//! # 仕組み
//!
//! 先頭への分岐を除くと、命令の間の流れには輪がない (あれば拒否する)。そこで、前の命令を全て調べ終えた順に、
//! 1 命令を 1 度ずつ、レジスタとフラグの中身の種類 ([`State`]) を追う。合流では、両方で成り立つことだけを残す。
//! ブロックの 1 回の実行では、どの命令も 1 度しか動かない。そのため、値を作った場所ごとの番号 ([`Version`]) が
//! 同じなら、値も同じになる。

use std::mem::{offset_of, size_of};
use std::ops::Range;

use super::decode::{Decoded, Flow, decode};
use super::processor::Processor;
use super::registers::{ARGUMENT, BUDGET, PINS, REASON, STATE};
use super::*;
use crate::block::{ExitReason, MAX_CODE, MAX_INSNS, Stub, Translation};
use crate::insn::Reg;
use crate::state::{self, TLB_SETS, TLB_WAYS, TlbEntry};

/// 1 度に照合できる大きさ。DC ZVA の 64 バイトが最大
const MAX_CHECKED: i32 = 64;

/// V0〜V31 の大きさ
const VECTOR_BYTES: i64 = 32 * 16;

/// 通さなかった理由
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// 命令の数、ページ、版、長さが決まりに合わない
    Shape,
    /// 変換器が作らないバイト列
    Undecodable,
    /// ホストの CPU にない命令
    Processor,
    /// [`Translation::stubs`] が、飛び先を書き込む前の JMP を指さない
    StubRef,
    /// [`Translation::sites`] が、命令の先頭を位置の順に指さない
    Site,
    /// [`Translation::links`] が、自分の番号を入れる命令を指さない
    LinkRef,
    /// 命令の先頭でない所への分岐か、終わりを越えて進む
    Target,
    /// 決まった形でない間接分岐
    IndirectBranch,
    /// 無条件の分岐の直後が INT3 でないか、INT3 に届く
    Breakpoint,
    /// 先頭を通らない輪
    UnchargedLoop,
    /// 課金の形か量が違う
    Charge,
    /// 課金の直後に、足りるかを確かめない
    BudgetTest,
    /// 残りが足りないときに、戻る以外のことをする
    BudgetExit,
    /// 払い戻しの形が違うか、飛ばせる命令の数より多い
    Refund,
    /// 前の番地や別のページへ、割り込みを確かめずに進む
    Interrupt,
    /// 書いてはならないレジスタ
    ReservedRegister,
    /// ゲストの値でない物を、計算、保存、分岐先に使う
    HostValue,
    /// ゲストの計算でないフラグを使う
    HostFlags,
    /// 許していない状態の欄か、欄の一部
    StateAccess,
    /// TLB の照合が決まった形でない
    TlbCheck,
    /// 照合していないか、照合した範囲を越えるアクセス
    GuestAccess,
    /// ベクトルレジスタの範囲を越えるか、決まった距離でない番地
    VectorAccess,
    /// 例外を起こしうる除算
    Division,
    /// 固定したレジスタが、状態の欄と同じ値を持たない
    PinnedRegister,
    /// 共通コードに渡す値が違う
    StubArgument,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// 機械語の中の位置
    pub at: usize,
    pub reason: Reason,
}

/// `pc` から始まるブロックを確かめる。
///
/// `links` は、このブロックに割り当てた [`crate::state::LinkSlot`] の範囲。呼ぶ前に、[`Translation::links`] の番号を
/// 機械語に書き込んでおく。[`Translation::stubs`] の飛び先は、確かめた後に書き込む。他のバイトと `sites`、`links`、
/// `insns`、`metered` は、その後変えてはならない。
///
/// `metered` は、呼び出し側がどちらの版として動かすか。
pub fn verify(
    pc: u64,
    translation: &Translation,
    metered: bool,
    links: Range<u32>,
) -> Result<(), Refusal> {
    verify_for(Processor::current(), pc, translation, metered, links)
}

/// `processor` で動かす物としての [`verify()`]
fn verify_for(
    processor: Processor,
    pc: u64,
    translation: &Translation,
    metered: bool,
    links: Range<u32>,
) -> Result<(), Refusal> {
    let verifier = Verifier::new(pc, translation, metered, links)?;
    let missing = |decoded: &&Decoded| !processor.runs(&decoded.inst);
    if let Some(decoded) = verifier.insts.iter().find(missing) {
        return refuse(decoded.start, Reason::Processor);
    }
    verifier.run()
}

/// ゲストの値の番号。同じ番号なら、同じ値
type Version = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    /// ホストの値かもしれない物。読めない
    Unknown,
    Guest(Guest),
    /// AH だけがゲストのフラグ (LAHF の後の RAX)
    FlagsHigh,
    /// 下位 16 ビットだけがゲストのフラグ (続けて SETcc AL)
    FlagsWord,
    State,
    Budget,
    /// [`state::COUNTER`]。残りを引くまでは、ゲストの値ではない
    Counter,
    /// 割り込みのワードの番地
    InterruptPointer,
    InterruptWord,
    /// [`state::VECTOR_REGISTERS`]。V0 の番地
    VectorPointer,
    /// 照合していないページ
    Page {
        of: Version,
        place: Place,
    },
    /// `of` から `last` バイト先までが、このページにあると確かめた
    Checked {
        of: Version,
        last: u8,
        half: Half,
    },
    /// 機械語の中の位置
    Code(i64),
    /// [`Translation::links`] の何番目か
    Link(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Guest {
    version: Version,
    derived: Derived,
    known: Option<u64>,
    /// 0 でないと確かめた幅 ([`width_index`] の順)
    nonzero: [bool; 2],
    /// -1 でないと確かめた幅
    not_minus_one: [bool; 2],
}

/// ゲストの値が、番地 `of` から何を計算した物か
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Derived {
    Nothing,
    /// of + last
    LastByte {
        of: Version,
        last: u8,
    },
    /// of のページ番号。`end` があれば、その番地に大きさを足した番地のページ番号でもある
    PageNumber {
        of: Version,
        end: Option<(Version, u8)>,
    },
    /// TLB の組の番号
    Set {
        of: Version,
    },
    /// TLB の先頭から組までの距離
    SetOffset {
        of: Version,
    },
    /// 下位 32 ビット
    Low {
        of: Version,
    },
    /// ページの中の位置
    Offset {
        of: Version,
    },
    /// 全ビットが of の符号
    Sign {
        of: Version,
        width: Width,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Half {
    Read,
    Write,
}

/// TLB の 1 組の中の場所
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Place {
    way: u8,
    half: Half,
}

/// 今のフラグが何の結果か
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fact {
    Nothing,
    /// この位置の課金。直後に JS が要る
    Charged(usize),
    /// TLB のタグの比較。`equal` なら、一致した側にいる
    Tag {
        of: Version,
        last: u8,
        place: Place,
        equal: bool,
    },
    /// 割り込みのワードが 0 か
    Interrupt,
    /// ゲストの値が 0 か
    Zero {
        version: Version,
        width: Width,
    },
    /// ゲストの値が -1 か
    MinusOne {
        version: Version,
        width: Width,
    },
}

/// 命令の前で成り立つこと
#[derive(Clone, Copy, Debug)]
struct State {
    /// [`Gpr`] の順
    registers: [Value; 16],
    /// 状態の欄が持つ、[`PINS`] のゲストのレジスタの値
    slots: [Version; PINS.len()],
    /// [`Xmm`] の順に、128 ビットの全てがゲストの値か
    xmm: [bool; 3],
    /// ゲストの計算から決まったフラグ。他は、残りや TLB の比較の結果かもしれない
    flags: Flags,
    fact: Fact,
    /// 割り込みのワードが 0 だった
    quiet: bool,
    /// 今のゲストの命令は、少なくともこの番目
    floor: usize,
    /// 1 命令ごとに引く版で、今課金した命令
    insn: Option<usize>,
    /// この位置の課金で、残りが足りなかった。[`Stub::Budget`] へ進むしかない
    exhausted: Option<usize>,
}

impl State {
    fn get(&self, reg: Gpr) -> Value {
        self.registers[reg as usize]
    }

    fn set(&mut self, reg: Gpr, value: Value) {
        self.registers[reg as usize] = value;
    }

    /// 残りや TLB の比較の結果のフラグにする
    fn host_flags(&mut self, fact: Fact) {
        self.flags = Flags::NONE;
        self.fact = fact;
    }

    /// 番号が `version` の値について分かったことを、それを持つ全てのレジスタに書く
    fn learn(&mut self, version: Version, learn: impl Fn(&mut Guest)) {
        for value in &mut self.registers {
            if let Value::Guest(guest) = value
                && guest.version == version
            {
                learn(guest);
            }
        }
    }

    /// 照合が一致した側で、読んであったページを使えるようにする
    fn tag_matched(&mut self) {
        let Fact::Tag {
            of, last, place, ..
        } = self.fact
        else {
            return;
        };
        for value in &mut self.registers {
            if *value == (Value::Page { of, place }) {
                *value = Value::Checked {
                    of,
                    last,
                    half: place.half,
                };
            }
        }
        self.fact = Fact::Tag {
            of,
            last,
            place,
            equal: true,
        };
    }
}

impl Guest {
    fn new(version: Version) -> Self {
        Self {
            version,
            derived: Derived::Nothing,
            known: None,
            nonzero: [false; 2],
            not_minus_one: [false; 2],
        }
    }
}

impl Value {
    /// `part` がゲストの値だけでできている
    fn is_guest(self, part: Part) -> bool {
        match self {
            Self::Guest(_) => true,
            Self::FlagsHigh => part == Part::High8,
            Self::FlagsWord => matches!(part, Part::Low8 | Part::High8 | Part::Low16),
            _ => false,
        }
    }
}

/// 合流した値の番号。2 つの道で同じ組になる値は、合流の後も互いに等しい
struct Merge<'a> {
    pairs: Vec<(Version, Version, Version)>,
    versions: &'a mut Version,
}

impl Merge<'_> {
    fn version(&mut self, a: Version, b: Version) -> Version {
        if a == b {
            return a;
        }
        let known = self.pairs.iter().find(|pair| (pair.0, pair.1) == (a, b));
        if let Some((_, _, merged)) = known {
            return *merged;
        }
        *self.versions += 1;
        self.pairs.push((a, b, *self.versions));
        *self.versions
    }

    fn value(&mut self, a: Value, b: Value) -> Value {
        match (a, b) {
            _ if a == b => a,
            (Value::Guest(a), Value::Guest(b)) => {
                let both = |a: [bool; 2], b: [bool; 2]| [a[0] && b[0], a[1] && b[1]];
                Value::Guest(Guest {
                    version: self.version(a.version, b.version),
                    derived: if a.derived == b.derived {
                        a.derived
                    } else {
                        Derived::Nothing
                    },
                    known: a.known.filter(|_| a.known == b.known),
                    nonzero: both(a.nonzero, b.nonzero),
                    not_minus_one: both(a.not_minus_one, b.not_minus_one),
                })
            }
            _ => Value::Unknown,
        }
    }
}

/// 命令の後に進む先
#[expect(
    clippy::large_enum_variant,
    reason = "すぐに分解する。分岐のたびに確保しない"
)]
enum Next {
    Stop,
    Fall,
    Jump(usize),
    /// 飛ぶ側の先と、そこで成り立つこと。飛ばない側は、渡した [`State`] に残す
    Branch(usize, State),
}

struct Verifier<'a> {
    pc: u64,
    translation: &'a Translation,
    insts: Vec<Decoded>,
    /// 位置から、そこで始まる命令の番号 (1 から)。0 なら、命令の先頭ではない
    starts: Vec<u32>,
    /// 命令ごとの共通コード
    stubs: Vec<Option<Stub>>,
    /// 命令ごとの、[`Translation::links`] の番号
    links: Vec<Option<u32>>,
    /// まだ調べていない、前の命令の数
    waiting: Vec<u32>,
    /// 合流を待つ命令の、`states` の番号
    held: Vec<Option<u32>>,
    states: Vec<State>,
    free: Vec<u32>,
    /// 前の命令を全て調べ終えた命令
    ready: Vec<usize>,
    versions: Version,
    /// 1 命令ごとに引く版で、課金のあった命令
    charged: Vec<bool>,
}

fn refuse<T>(at: usize, reason: Reason) -> Result<T, Refusal> {
    Err(Refusal { at, reason })
}

fn width_index(width: Width) -> usize {
    match width {
        Width::W32 => 0,
        Width::W64 => 1,
    }
}

/// 状態の欄。`mem` が基準からの決まった距離なら、その距離
fn field(mem: Mem) -> Option<i32> {
    (mem.base == STATE && mem.index.is_none()).then_some(mem.displacement)
}

fn is_register(offset: i32) -> bool {
    let (Some(first), Some(last)) = (state::register(Reg::X(0)), state::register(Reg::Sp)) else {
        return false;
    };
    (first..=last).contains(&offset) && (offset - first) % 8 == 0
}

fn pin_slot(offset: i32) -> Option<usize> {
    PINS.iter()
        .position(|(reg, _)| state::register(*reg) == Some(offset))
}

/// 基準 + レジスタ + 距離の形なら、そのレジスタと、TLB の組の中の場所。`page` なら、タグではなくページの方
fn tlb_place(mem: Mem, page: bool) -> Option<(Gpr, Place)> {
    let (index, Scale::One) = mem.index? else {
        return None;
    };
    if mem.base != STATE {
        return None;
    }
    let (read, write) = if page {
        (
            offset_of!(TlbEntry, read_page),
            offset_of!(TlbEntry, write_page),
        )
    } else {
        (
            offset_of!(TlbEntry, read_tag),
            offset_of!(TlbEntry, write_tag),
        )
    };
    let offset = usize::try_from(i64::from(mem.displacement) - i64::from(state::TLB)).ok()?;
    let half = match offset % size_of::<TlbEntry>() {
        at if at == read => Half::Read,
        at if at == write => Half::Write,
        _ => return None,
    };
    let way = offset / size_of::<TlbEntry>();
    let place = Place {
        way: u8::try_from(way).ok()?,
        half,
    };
    (way < TLB_WAYS).then_some((index, place))
}

impl<'a> Verifier<'a> {
    fn new(
        pc: u64,
        translation: &'a Translation,
        metered: bool,
        links: Range<u32>,
    ) -> Result<Self, Refusal> {
        let code = &translation.code;
        let rest_of_page = (4096 - pc % 4096) / 4;
        if translation.metered != metered
            || !(1..=MAX_INSNS.min(rest_of_page as usize)).contains(&translation.insns)
            || !pc.is_multiple_of(4)
            || !(1..=MAX_CODE).contains(&code.len())
        {
            return refuse(0, Reason::Shape);
        }
        let mut insts = Vec::new();
        let mut starts = vec![0; code.len()];
        let mut at = 0;
        while at < code.len() {
            let Some(decoded) = decode(code, at) else {
                return refuse(at, Reason::Undecodable);
            };
            insts.push(decoded);
            starts[at] = insts.len() as u32;
            at = decoded.end;
        }
        let count = insts.len();
        let mut verifier = Self {
            pc,
            translation,
            insts,
            starts,
            stubs: vec![None; count],
            links: vec![None; count],
            waiting: vec![0; count],
            held: vec![None; count],
            states: Vec::new(),
            free: Vec::new(),
            ready: Vec::new(),
            versions: 0,
            charged: vec![false; if metered { translation.insns } else { 0 }],
        };
        verifier.read_stubs()?;
        verifier.read_sites()?;
        verifier.read_links(links)?;
        verifier.count_edges()?;
        Ok(verifier)
    }

    /// この位置から始まる命令
    fn at(&self, position: usize) -> Option<usize> {
        (*self.starts.get(position)? as usize).checked_sub(1)
    }

    /// 分岐の飛び先
    fn landing(&self, position: i64) -> Option<usize> {
        self.at(usize::try_from(position).ok()?)
    }

    /// 4 バイトの値が `at` にある、長さ 5 の命令
    fn with_value_at(&self, at: usize) -> Option<usize> {
        let index = self.at(at.checked_sub(1)?)?;
        (self.insts[index].end == at.checked_add(4)?).then_some(index)
    }

    fn read_stubs(&mut self) -> Result<(), Refusal> {
        for reference in &self.translation.stubs {
            let index = self
                .with_value_at(reference.at)
                .filter(|index| self.insts[*index].inst == Inst::Jump { relative: 0 });
            let Some(index) = index else {
                return refuse(reference.at, Reason::StubRef);
            };
            // 同じ所に 2 つあると、どちらを書き込むかが決まらない
            if self.stubs[index].replace(reference.stub).is_some() {
                return refuse(reference.at, Reason::StubRef);
            }
        }
        Ok(())
    }

    /// 位置の順に並び、重ならない。実行ループは、位置から 1 つを探す
    fn read_sites(&self) -> Result<(), Refusal> {
        let mut last = None;
        for site in &self.translation.sites {
            if last >= Some(site.at)
                || self.at(site.at).is_none()
                || site.insn >= self.translation.insns
            {
                return refuse(site.at, Reason::Site);
            }
            last = Some(site.at);
        }
        Ok(())
    }

    fn read_links(&mut self, slots: Range<u32>) -> Result<(), Refusal> {
        // 1 命令につき 1 つと、終わりの 1 つ
        let links = &self.translation.links;
        if links.len() > self.translation.insns + 1 {
            return refuse(0, Reason::LinkRef);
        }
        let mut used = Vec::with_capacity(links.len());
        for (number, link) in links.iter().enumerate() {
            let slot = self
                .with_value_at(link.at)
                .and_then(|index| match self.insts[index].inst {
                    Inst::MoveImmediate { dst, value } if dst == ARGUMENT => {
                        let slot = value.checked_sub(state::link_index(0).into())?;
                        let slot = (slot % 2 == 0).then_some(slot / 2)?;
                        Some((index, u32::try_from(slot).ok()?))
                    }
                    _ => None,
                });
            let Some((index, slot)) = slot else {
                return refuse(link.at, Reason::LinkRef);
            };
            // 2 つが同じ番号だと、片方の pc で上書きされる
            if !slots.contains(&slot) || used.contains(&slot) {
                return refuse(link.at, Reason::LinkRef);
            }
            used.push(slot);
            self.links[index] = Some(number as u32);
        }
        Ok(())
    }

    fn count_edges(&mut self) -> Result<(), Refusal> {
        for index in 0..self.insts.len() {
            let decoded = self.insts[index];
            let (target, falls) = match decoded.flow() {
                _ if self.stubs[index].is_some() => (None, false),
                Flow::Next => (None, true),
                Flow::Jump(target) => (Some(target), false),
                Flow::Branch(target) => (Some(target), true),
                Flow::Indirect | Flow::Stop => (None, false),
            };
            // 分岐と分かる前に、直後のバイトが投機実行されることがある
            let leaves = matches!(decoded.flow(), Flow::Jump(_) | Flow::Indirect);
            if leaves
                && let Some(after) = self.insts.get(index + 1)
                && after.inst != Inst::Breakpoint
            {
                return refuse(after.start, Reason::Breakpoint);
            }
            if let Some(target) = target {
                let Some(target) = self.landing(target) else {
                    return refuse(decoded.start, Reason::Target);
                };
                self.waiting[target] += 1;
            }
            if falls {
                let Some(waiting) = self.waiting.get_mut(index + 1) else {
                    return refuse(decoded.start, Reason::Target);
                };
                *waiting += 1;
            }
        }
        for (decoded, waiting) in self.insts.iter().zip(&self.waiting) {
            if decoded.inst == Inst::Breakpoint && *waiting != 0 {
                return refuse(decoded.start, Reason::Breakpoint);
            }
        }
        // 先頭へ戻る所では、ブロックの入口の条件を確かめ、何も引き継がない
        self.waiting[0] = 0;
        Ok(())
    }

    fn fresh(&mut self) -> Guest {
        self.versions += 1;
        Guest::new(self.versions)
    }

    /// ブロックの入口。`flags` は、ゲストの値と見なすフラグ
    fn entry(&mut self, flags: Flags) -> State {
        let mut state = State {
            registers: [Value::Unknown; 16],
            slots: [0; PINS.len()],
            xmm: [false; 3],
            flags,
            fact: Fact::Nothing,
            quiet: false,
            floor: 0,
            insn: None,
            exhausted: None,
        };
        state.set(STATE, Value::State);
        state.set(BUDGET, Value::Budget);
        for (slot, (_, reg)) in PINS.iter().enumerate() {
            let value = self.fresh();
            state.slots[slot] = value.version;
            state.set(*reg, Value::Guest(value));
        }
        state
    }

    fn run(mut self) -> Result<(), Refusal> {
        let mut done = 0;
        for start in 0..self.insts.len() {
            if self.waiting[start] != 0 {
                continue;
            }
            // どこからも来ない命令は動かない (必ず成り立つ条件分岐の後など)。それでも同じ決まりを確かめる。
            // フラグだけは、直前のゲストの命令の結果を読むことがあるため、ゲストの物と見なす
            let flags = if start == 0 { Flags::NONE } else { Flags::ALL };
            let mut state = self.entry(flags);
            let mut index = start;
            self.waiting[start] = u32::MAX; // 2 度調べない
            loop {
                done += 1;
                let position = self.insts[index].start;
                match self.step(index, &mut state)? {
                    Next::Stop => {}
                    Next::Fall => {
                        if self.waiting[index + 1] == 1 && self.held[index + 1].is_none() {
                            self.waiting[index + 1] = u32::MAX;
                            index += 1;
                            continue;
                        }
                        self.deliver(position, index + 1, &state)?;
                    }
                    Next::Jump(target) => self.deliver(position, target, &state)?,
                    Next::Branch(target, taken) => {
                        self.deliver(position, target, &taken)?;
                        self.deliver(position, index + 1, &state)?;
                    }
                }
                let Some(next) = self.ready.pop() else {
                    break;
                };
                index = next;
                self.waiting[index] = u32::MAX;
                let Some(held) = self.held[index].take() else {
                    return refuse(self.insts[index].start, Reason::UnchargedLoop);
                };
                state = self.states[held as usize];
                self.free.push(held);
            }
        }
        if done != self.insts.len() {
            // 輪の中の命令は、前の命令が終わらないため調べられない
            let stuck = self.waiting.iter().position(|left| *left != u32::MAX);
            let at = stuck.map_or(0, |index| self.insts[index].start);
            return refuse(at, Reason::UnchargedLoop);
        }
        if self.charged.contains(&false) {
            return refuse(0, Reason::Charge);
        }
        Ok(())
    }

    /// `from` から `target` へ進む
    fn deliver(&mut self, from: usize, target: usize, state: &State) -> Result<(), Refusal> {
        if target == 0 {
            return self.leave(from, state, state.quiet);
        }
        if let Some(held) = self.held[target] {
            self.merge(from, held as usize, state)?;
        } else {
            let held = match self.free.pop() {
                Some(held) => {
                    self.states[held as usize] = *state;
                    held
                }
                None => {
                    self.states.push(*state);
                    self.states.len() as u32 - 1
                }
            };
            self.held[target] = Some(held);
        }
        self.waiting[target] -= 1;
        if self.waiting[target] == 0 {
            self.ready.push(target);
        }
        Ok(())
    }

    fn merge(&mut self, from: usize, held: usize, new: &State) -> Result<(), Refusal> {
        let old = &mut self.states[held];
        if old.exhausted != new.exhausted {
            return refuse(from, Reason::BudgetExit);
        }
        // 課金の直後に、他の道からは入れない。合流で忘れると、足りるかを確かめずに進める
        let charged = [old.fact, new.fact].map(|fact| matches!(fact, Fact::Charged(_)));
        if old.fact != new.fact && charged.contains(&true) {
            return refuse(from, Reason::BudgetTest);
        }
        let mut merge = Merge {
            pairs: Vec::new(),
            versions: &mut self.versions,
        };
        for (old, new) in old.registers.iter_mut().zip(new.registers) {
            *old = merge.value(*old, new);
        }
        for (old, new) in old.slots.iter_mut().zip(new.slots) {
            *old = merge.version(*old, new);
        }
        for (old, new) in old.xmm.iter_mut().zip(new.xmm) {
            *old &= new;
        }
        old.flags = old.flags.without(Flags::ALL.without(new.flags));
        if old.fact != new.fact {
            old.fact = Fact::Nothing;
        }
        old.quiet &= new.quiet;
        old.floor = old.floor.max(new.floor);
        old.insn = old.insn.filter(|_| old.insn == new.insn);
        Ok(())
    }

    /// 次のブロックか、自分の先頭へ進む。`calm` は、割り込みを確かめたか、確かめなくてよい
    fn leave(&self, at: usize, state: &State, calm: bool) -> Result<(), Refusal> {
        if state.exhausted.is_some() {
            return refuse(at, Reason::BudgetExit);
        }
        if !calm {
            return refuse(at, Reason::Interrupt);
        }
        for ((_, reg), slot) in PINS.iter().zip(state.slots) {
            match state.get(*reg) {
                Value::Guest(guest) if guest.version == slot => {}
                _ => return refuse(at, Reason::PinnedRegister),
            }
        }
        Ok(())
    }

    /// この位置を指す [`crate::block::Site`] の命令
    fn site(&self, at: usize) -> Option<usize> {
        let sites = &self.translation.sites;
        let index = sites.binary_search_by_key(&at, |site| site.at).ok()?;
        Some(sites[index].insn)
    }

    fn step(&mut self, index: usize, state: &mut State) -> Result<Next, Refusal> {
        let decoded = self.insts[index];
        let at = decoded.start;
        if state.exhausted.is_some() {
            return self.budget_exit(index, state);
        }
        if let Fact::Charged(charge) = state.fact {
            let (Inst::JumpIf { cond, .. }, Flow::Branch(target)) = (decoded.inst, decoded.flow())
            else {
                return refuse(at, Reason::BudgetTest);
            };
            let Some(target) = self.landing(target).filter(|_| cond == Cond::Sign) else {
                return refuse(at, Reason::BudgetTest);
            };
            state.fact = Fact::Nothing;
            let mut taken = *state;
            taken.exhausted = Some(charge);
            return Ok(Next::Branch(target, taken));
        }
        let metered = self.translation.metered;
        match decoded.inst {
            Inst::AluImmediate {
                width: Width::W64,
                op: AluOp::Sub,
                dst,
                imm,
            } if dst == BUDGET && (index == 0 || metered) => {
                return self.charge(index, state, imm);
            }
            _ if index == 0 => return refuse(at, Reason::Charge),
            _ => {}
        }
        if let Some(insn) = self.site(at) {
            if insn < state.floor || metered && state.insn != Some(insn) {
                return refuse(at, Reason::Site);
            }
            state.floor = insn;
        }
        match decoded.inst {
            Inst::AluImmediate {
                width,
                op,
                dst,
                imm,
            } if dst == BUDGET => {
                return self.refund(at, state, (width, op, imm));
            }
            Inst::Jump { .. } => {
                if let Some(stub) = self.stubs[index] {
                    self.leave_through(at, state, stub)?;
                    return Ok(Next::Stop);
                }
                return self.target(&decoded).map(Next::Jump);
            }
            Inst::JumpIf { cond, .. } => {
                let target = self.target(&decoded)?;
                let taken = branch(at, state, cond)?;
                return Ok(Next::Branch(target, taken));
            }
            Inst::JumpMemory { mem } => {
                self.follow_link(at, state, mem)?;
                return Ok(Next::Stop);
            }
            Inst::JumpRegister { .. } | Inst::Return => {
                return refuse(at, Reason::IndirectBranch);
            }
            // どこからも届かないことは count_edges で確かめた
            Inst::Breakpoint => return Ok(Next::Stop),
            _ => {}
        }
        for operand in decoded.inst.writes() {
            if matches!(operand.reg, Gpr::Rsp | Gpr::Rbp) || [STATE, BUDGET].contains(&operand.reg)
            {
                return refuse(at, Reason::ReservedRegister);
            }
        }
        match decoded.inst {
            Inst::CodeAddress { dst, .. } => {
                let position = decoded.code_address().unwrap_or(-1);
                state.set(dst, Value::Code(position));
            }
            Inst::MoveImmediate { dst, value } => {
                let value = match self.links[index] {
                    Some(link) => Value::Link(link),
                    None => Value::Guest(Guest {
                        known: Some(value),
                        ..self.fresh()
                    }),
                };
                state.set(dst, value);
            }
            Inst::Load {
                size,
                extend,
                dst,
                mem,
            } => {
                let value = self.load(at, state, (size, extend), mem)?;
                state.set(dst, value);
            }
            Inst::Store { size, mem, src } => store(at, state, size, mem, src)?,
            Inst::StoreControl { mem } => {
                if field(mem) != Some(state::MXCSR) {
                    return refuse(at, Reason::StateAccess);
                }
            }
            Inst::CompareMemory { reg, mem } => {
                let fact = tag_check(state, reg, mem);
                state.host_flags(fact.ok_or(Refusal {
                    at,
                    reason: Reason::TlbCheck,
                })?);
            }
            // CNTVCT_EL0。値は進んだ命令の数で、番地ではない。フラグは使わせない
            Inst::Alu {
                width: Width::W64,
                op: AluOp::Sub,
                dst,
                src,
            } if src == BUDGET && state.get(dst) == Value::Counter => {
                let value = self.fresh();
                state.set(dst, Value::Guest(value));
                state.host_flags(Fact::Nothing);
            }
            Inst::Test {
                width: Width::W32,
                a,
                b,
            } if a == b && state.get(a) == Value::InterruptWord => {
                state.host_flags(Fact::Interrupt);
            }
            inst => self.compute(at, state, inst)?,
        }
        Ok(Next::Fall)
    }

    fn target(&self, decoded: &Decoded) -> Result<usize, Refusal> {
        let target = match decoded.flow() {
            Flow::Jump(target) | Flow::Branch(target) => self.landing(target),
            Flow::Next | Flow::Indirect | Flow::Stop => None,
        };
        target.ok_or(Refusal {
            at: decoded.start,
            reason: Reason::Target,
        })
    }

    /// 残りが足りなかった後。課金した場所を渡して戻る他に、何もしない。途中で何かをすると、課金を取り消した後に
    /// もう一度実行され、同じ所を進まずに繰り返す
    fn budget_exit(&self, index: usize, state: &mut State) -> Result<Next, Refusal> {
        let decoded = &self.insts[index];
        let charge = state.exhausted.map(|at| Value::Code(at as i64));
        match decoded.inst {
            Inst::CodeAddress { dst, .. }
                if dst == ARGUMENT && decoded.code_address().map(Value::Code) == charge =>
            {
                state.registers[dst as usize] = Value::Code(decoded.code_address().unwrap_or(-1));
                Ok(Next::Fall)
            }
            Inst::Jump { .. } => match self.stubs[index] {
                Some(Stub::Budget) if Some(state.get(ARGUMENT)) == charge => Ok(Next::Stop),
                Some(_) => refuse(decoded.start, Reason::BudgetExit),
                None => self.target(decoded).map(Next::Jump),
            },
            _ => refuse(decoded.start, Reason::BudgetExit),
        }
    }

    fn charge(&mut self, index: usize, state: &mut State, imm: i32) -> Result<Next, Refusal> {
        let at = self.insts[index].start;
        if self.translation.metered {
            let Some(insn) = self.site(at) else {
                return refuse(at, Reason::Charge);
            };
            let follows = if index == 0 {
                insn == 0
            } else {
                insn > state.floor
            };
            if imm != 1 || !follows {
                return refuse(at, Reason::Charge);
            }
            state.floor = insn;
            state.insn = Some(insn);
            self.charged[insn] = true;
        } else if usize::try_from(imm) != Ok(self.translation.insns)
            || self.site(at).is_some_and(|insn| insn != 0)
        {
            return refuse(at, Reason::Charge);
        }
        state.host_flags(Fact::Charged(at));
        Ok(Next::Fall)
    }

    /// 分岐した命令の次から、飛び先の手前までの分を戻す。今の命令は少なくとも `floor` 番目なので、次の命令は
    /// 少なくとも `floor + 戻す数 + 1` 番目になり、ブロックの終わりを越えない。戻す合計は、必ず課金より少ない
    fn refund(
        &self,
        at: usize,
        state: &mut State,
        (width, op, imm): (Width, AluOp, i32),
    ) -> Result<Next, Refusal> {
        let skipped = usize::try_from(imm).unwrap_or(0);
        if self.translation.metered
            || (width, op) != (Width::W64, AluOp::Add)
            || skipped == 0
            || state.floor + 1 + skipped > self.translation.insns
        {
            return refuse(at, Reason::Refund);
        }
        state.floor += 1 + skipped;
        state.host_flags(Fact::Nothing);
        Ok(Next::Fall)
    }

    fn follow_link(&self, at: usize, state: &State, mem: Mem) -> Result<(), Refusal> {
        let slot = Mem {
            base: STATE,
            index: Some((ARGUMENT, Scale::Eight)),
            displacement: 0,
        };
        let (true, Value::Link(link)) = (mem == slot, state.get(ARGUMENT)) else {
            return refuse(at, Reason::IndirectBranch);
        };
        // 確かめなくてよいのは、同じページの前方だけ。進むたびに pc が増えるため、必ず終わる
        let pc = self.translation.links[link as usize].pc;
        let ahead = pc > self.pc && pc / 4096 == self.pc / 4096;
        self.leave(at, state, ahead || state.quiet)
    }

    fn leave_through(&self, at: usize, state: &State, stub: Stub) -> Result<(), Refusal> {
        let argument = state.get(ARGUMENT);
        let insns = self.translation.insns;
        let known = |value| match value {
            Value::Guest(guest) => guest.known,
            _ => None,
        };
        let valid = match stub {
            // SVC と、FPCR と FPSR に書く命令は、ブロックの最後の命令
            Stub::Exit => {
                [ExitReason::Syscall, ExitReason::Control, ExitReason::Status]
                    .iter()
                    .any(|reason| known(state.get(REASON)) == Some(*reason as u64))
                    && known(argument) == Some(self.pc.wrapping_add(4 * insns as u64))
                    && state.floor < insns
                    && (!self.translation.metered || state.insn == Some(insns - 1))
            }
            Stub::Dispatch => {
                if !argument.is_guest(Part::Full) {
                    return refuse(at, Reason::HostValue);
                }
                return self.leave(at, state, true); // 割り込みは共通コードが確かめる
            }
            Stub::LoopInterrupt => argument == Value::Code(0),
            // 実行ループが、`insn` 番目から後の分を戻す
            Stub::Miss | Stub::Step => {
                let insn = match argument {
                    Value::Code(site) => usize::try_from(site).ok().and_then(|at| self.site(at)),
                    _ => None,
                };
                insn.is_some_and(|insn| {
                    insn >= state.floor && (!self.translation.metered || state.insn == Some(insn))
                })
            }
            Stub::Budget => return refuse(at, Reason::BudgetExit),
            Stub::Unlinked => false,
        };
        if valid {
            Ok(())
        } else {
            refuse(at, Reason::StubArgument)
        }
    }

    fn load(
        &mut self,
        at: usize,
        state: &State,
        form: (Size, Extend),
        mem: Mem,
    ) -> Result<Value, Refusal> {
        const WHOLE: (Size, Extend) = (Size::B8, Extend::Zero);
        if let Some(offset) = field(mem) {
            return match (offset, form) {
                (state::FLAGS, (Size::B2, Extend::Zero))
                | (state::MXCSR, (Size::B4, Extend::Zero))
                | (
                    state::THREAD_POINTER
                    | state::MONITOR_ADDRESS
                    | state::MONITOR_SIZE
                    | state::FP_CONTROL
                    | state::FP_STATUS,
                    WHOLE,
                ) => Ok(Value::Guest(self.fresh())),
                (state::COUNTER, WHOLE) => Ok(Value::Counter),
                (state::INTERRUPT_WORD, WHOLE) => Ok(Value::InterruptPointer),
                (state::VECTOR_REGISTERS, WHOLE) => Ok(Value::VectorPointer),
                (_, WHOLE) if is_register(offset) => Ok(Value::Guest(match pin_slot(offset) {
                    Some(slot) => Guest::new(state.slots[slot]),
                    None => self.fresh(),
                })),
                _ => refuse(at, Reason::StateAccess),
            };
        }
        if mem.base == STATE {
            let (Some((index, place)), WHOLE) = (tlb_place(mem, true), form) else {
                return refuse(at, Reason::StateAccess);
            };
            let Value::Guest(Guest {
                derived: Derived::SetOffset { of },
                ..
            }) = state.get(index)
            else {
                return refuse(at, Reason::TlbCheck);
            };
            return Ok(match state.fact {
                Fact::Tag {
                    of: tagged,
                    last,
                    place: compared,
                    equal: true,
                } if (tagged, compared) == (of, place) => Value::Checked {
                    of,
                    last,
                    half: place.half,
                },
                _ => Value::Page { of, place },
            });
        }
        if state.get(mem.base) == Value::InterruptPointer {
            let word = mem.index.is_none() && mem.displacement == 0;
            return if word && form == (Size::B4, Extend::Zero) {
                Ok(Value::InterruptWord)
            } else {
                refuse(at, Reason::HostValue)
            };
        }
        if state.get(mem.base) == Value::VectorPointer {
            vector_access(at, mem, form.0)?;
        } else {
            guest_access(at, state, mem, form.0, Half::Read)?;
        }
        Ok(Value::Guest(self.fresh()))
    }

    /// ゲストの値だけの計算
    fn compute(&mut self, at: usize, state: &mut State, inst: Inst) -> Result<(), Refusal> {
        // 同じレジスタの XOR は、元の値によらず 0
        let clears = matches!(inst, Inst::Alu { op: AluOp::Xor, dst, src, .. } if dst == src);
        if !clears {
            for operand in inst.value_reads() {
                if !state.get(operand.reg).is_guest(operand.part) {
                    return refuse(at, Reason::HostValue);
                }
            }
        }
        if inst.xmm_reads().any(|reg| !state.xmm[reg as usize]) {
            return refuse(at, Reason::HostValue);
        }
        if let Some(reg) = inst.xmm_writes() {
            state.xmm[reg as usize] = true;
        }
        if inst.can_raise_divide_error() && !division_is_safe(state, inst) {
            return refuse(at, Reason::Division);
        }
        let effect = inst.flags();
        if !state.flags.contains(effect.reads) {
            return refuse(at, Reason::HostFlags);
        }

        let mut guest = self.fresh();
        guest.derived = derive(state, inst);
        if clears {
            guest.known = Some(0);
        }
        // 64 ビットの MOV は、同じ値の写し
        let copied = match inst {
            Inst::Move {
                width: Width::W64,
                src,
                ..
            } => Some(state.get(src)),
            _ => None,
        };
        let fact = compared(state, inst);

        for (number, operand) in inst.writes().enumerate() {
            let old = state.get(operand.reg);
            let value = match operand.part {
                Part::Full | Part::Low32 => copied.unwrap_or(Value::Guest(if number == 0 {
                    guest
                } else {
                    self.fresh() // MUL などの 2 つ目。1 つ目とは別の値
                })),
                // 他の部分は、元のまま残る
                Part::Low8 | Part::High8 | Part::Low16 => match (old, operand.part) {
                    (Value::Guest(_), _) => Value::Guest(guest),
                    (Value::FlagsHigh, Part::Low8) | (Value::FlagsWord, _) => Value::FlagsWord,
                    (_, Part::High8) => Value::FlagsHigh,
                    _ => Value::Unknown,
                },
            };
            state.set(operand.reg, value);
        }

        let changed = effect.defined.with(effect.unknown);
        if changed != Flags::NONE {
            state.flags = state.flags.with(effect.defined);
            // 仕様では不定だが、実際の CPU は 0 にし、前の値は残さない。LAHF が AF も読むため、ここで認める
            if clears_adjust(inst) {
                state.flags = state.flags.with(Flags::AF);
            }
            state.fact = fact;
        }
        Ok(())
    }
}

fn clears_adjust(inst: Inst) -> bool {
    matches!(
        inst,
        Inst::Test { .. }
            | Inst::TestImmediate { .. }
            | Inst::Alu {
                op: AluOp::And | AluOp::Or | AluOp::Xor,
                ..
            }
            | Inst::AluImmediate {
                op: AluOp::And | AluOp::Or | AluOp::Xor,
                ..
            }
    )
}

/// 条件分岐。飛ばない側を `state` に残し、飛ぶ側を返す
fn branch(at: usize, state: &mut State, cond: Cond) -> Result<State, Refusal> {
    let mut taken = *state;
    let (equal, different) = match cond {
        Cond::Equal => (&mut taken, state),
        Cond::NotEqual => (state, &mut taken),
        _ if state.flags.contains(cond.flags()) => return Ok(taken),
        _ => return refuse(at, Reason::HostFlags),
    };
    match equal.fact {
        Fact::Tag { .. } => equal.tag_matched(),
        Fact::Interrupt => equal.quiet = true,
        _ if !equal.flags.contains(cond.flags()) => return refuse(at, Reason::HostFlags),
        Fact::Zero { version, width } => {
            different.learn(version, |guest| guest.nonzero[width_index(width)] = true);
        }
        Fact::MinusOne { version, width } => {
            different.learn(version, |guest| {
                guest.not_minus_one[width_index(width)] = true;
            });
        }
        Fact::Nothing | Fact::Charged(_) => {}
    }
    Ok(taken)
}

fn store(at: usize, state: &mut State, size: Size, mem: Mem, src: Gpr) -> Result<(), Refusal> {
    let value = state.get(src);
    if !value.is_guest(size.into()) {
        return refuse(at, Reason::HostValue);
    }
    if state.get(mem.base) == Value::VectorPointer {
        return vector_access(at, mem, size);
    }
    let Some(offset) = field(mem) else {
        return guest_access(at, state, mem, size, Half::Write);
    };
    match (offset, size) {
        (state::FLAGS, Size::B2)
        | (
            state::THREAD_POINTER
            | state::MONITOR_ADDRESS
            | state::MONITOR_SIZE
            | state::FP_CONTROL
            | state::FP_STATUS,
            Size::B8,
        ) => {}
        (_, Size::B8) if is_register(offset) => {
            if let (Some(slot), Value::Guest(guest)) = (pin_slot(offset), value) {
                state.slots[slot] = guest.version;
            }
        }
        _ => return refuse(at, Reason::StateAccess),
    }
    Ok(())
}

/// V0〜V31 へのアクセス。番地は決まった距離だけで表し、ゲストの値を足させない
fn vector_access(at: usize, mem: Mem, size: Size) -> Result<(), Refusal> {
    let end = i64::from(mem.displacement) + i64::from(size.bytes());
    if mem.index.is_some() || mem.displacement < 0 || end > VECTOR_BYTES {
        return refuse(at, Reason::VectorAccess);
    }
    Ok(())
}

/// ゲストのメモリへのアクセス
fn guest_access(at: usize, state: &State, mem: Mem, size: Size, half: Half) -> Result<(), Refusal> {
    let Some((index, Scale::One)) = mem.index else {
        return refuse(at, Reason::GuestAccess);
    };
    let (
        Value::Checked {
            of,
            last,
            half: checked,
        },
        Value::Guest(Guest {
            derived: Derived::Offset { of: address },
            ..
        }),
    ) = (state.get(mem.base), state.get(index))
    else {
        return refuse(at, Reason::GuestAccess);
    };
    // 64 ビットで足す。2^31 に近い変位で負にならないようにする
    let end = i64::from(mem.displacement) + i64::from(size.bytes());
    // 書けるページは必ず読めるため、書き込みの照合だけで、読むこともできる (LSE のアトミックなど)。逆は許さない
    let allowed = half == checked || (half, checked) == (Half::Read, Half::Write);
    if of != address || !allowed || mem.displacement < 0 || end > i64::from(last) + 1 {
        return refuse(at, Reason::GuestAccess);
    }
    Ok(())
}

/// TLB のタグと、最後のバイトのページ番号の比較
fn tag_check(state: &State, reg: Gpr, mem: Mem) -> Option<Fact> {
    let (index, place) = tlb_place(mem, false)?;
    let (Value::Guest(page), Value::Guest(set)) = (state.get(reg), state.get(index)) else {
        return None;
    };
    match (page.derived, set.derived) {
        (
            Derived::PageNumber {
                end: Some((of, last)),
                ..
            },
            Derived::SetOffset { of: address },
        ) if of == address => Some(Fact::Tag {
            of,
            last,
            place,
            equal: false,
        }),
        _ => None,
    }
}

/// 割る数が 0 でなく、商があふれないと確かめてある
fn division_is_safe(state: &State, inst: Inst) -> bool {
    let Inst::Wide { width, op, operand } = inst else {
        return false;
    };
    let (Value::Guest(low), Value::Guest(high), Value::Guest(divisor)) =
        (state.get(Gpr::Rax), state.get(Gpr::Rdx), state.get(operand))
    else {
        return false;
    };
    let index = width_index(width);
    divisor.nonzero[index]
        && match op {
            WideOp::Div => high.known == Some(0),
            WideOp::Idiv => {
                let sign = Derived::Sign {
                    of: low.version,
                    width,
                };
                divisor.not_minus_one[index] && high.derived == sign
            }
            WideOp::Mul | WideOp::Imul => true,
        }
}

/// 番地の計算の途中と、割られる数の符号
fn derive(state: &State, inst: Inst) -> Derived {
    let guest = |reg| match state.get(reg) {
        Value::Guest(guest) => Some(guest),
        _ => None,
    };
    let page_bits = 12;
    let set_bytes = TLB_WAYS * size_of::<TlbEntry>();
    let derived = match inst {
        Inst::Address { mem, .. } if mem.index.is_none() => {
            let last = u8::try_from(mem.displacement)
                .ok()
                .filter(|last| i32::from(*last) < MAX_CHECKED);
            last.zip(guest(mem.base))
                .map(|(last, base)| Derived::LastByte {
                    of: base.version,
                    last,
                })
        }
        Inst::Move {
            width: Width::W32,
            src,
            ..
        } => guest(src).map(|src| Derived::Low { of: src.version }),
        Inst::Shift {
            width: Width::W64,
            op: ShiftOp::LogicalRight,
            dst,
            count,
        } if count == page_bits => guest(dst).map(|address| Derived::PageNumber {
            of: address.version,
            end: match address.derived {
                Derived::LastByte { of, last } => Some((of, last)),
                _ => None,
            },
        }),
        Inst::Shift {
            width: Width::W32,
            op: ShiftOp::Left,
            dst,
            count,
        } if 1 << count == set_bytes => guest(dst).and_then(|set| match set.derived {
            Derived::Set { of } => Some(Derived::SetOffset { of }),
            _ => None,
        }),
        Inst::AluImmediate {
            width: Width::W32,
            op: AluOp::And,
            dst,
            imm,
        } => guest(dst).and_then(|value| match (value.derived, imm) {
            (Derived::Low { of }, 0xfff) => Some(Derived::Offset { of }),
            (Derived::PageNumber { of, .. }, _) if imm == TLB_SETS as i32 - 1 => {
                Some(Derived::Set { of })
            }
            _ => None,
        }),
        Inst::SignOfRax { width } => guest(Gpr::Rax).map(|rax| Derived::Sign {
            of: rax.version,
            width,
        }),
        _ => None,
    };
    derived.unwrap_or(Derived::Nothing)
}

/// ゲストの値の比較のうち、除算の検査に使う物
fn compared(state: &State, inst: Inst) -> Fact {
    match inst {
        Inst::Test { width, a, b } if a == b => match state.get(a) {
            Value::Guest(guest) => Fact::Zero {
                version: guest.version,
                width,
            },
            _ => Fact::Nothing,
        },
        Inst::AluImmediate {
            width,
            op: AluOp::Cmp,
            dst,
            imm: -1,
        } => match state.get(dst) {
            Value::Guest(guest) => Fact::MinusOne {
                version: guest.version,
                width,
            },
            _ => Fact::Nothing,
        },
        _ => Fact::Nothing,
    }
}

#[cfg(test)]
mod tests;
