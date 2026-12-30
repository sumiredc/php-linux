//! 検証器。変換した 1 ブロックを、実行できる領域に置く前に確かめる (PRD §5.4)。
//!
//! go-linux の `internal/translate/verify.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 変換器を信用しない。[`Translation`] の中身は、機械語も `stubs`、`sites`、`links` も、嘘でありうるものとして
//! 扱う。[`verify()`] が Ok を返したブロックでは、次が成り立つ。
//!
//! - 全ての語が、変換器の作る形に復号できる。分岐は、このブロックの語、共通コード、自分に割り当てられた
//!   [`crate::state::LinkSlot`] だけに進む。
//! - ゲストのメモリには、読み書きの別が合う TLB の照合を通った番地だけで触り、照合した範囲に収まる。ただし、
//!   書き込みの照合を通った番地は、読んでもよい。条件分岐の予測が外れて先へ進んだ間も、番地は「TLB にあるページ
//!   (空きなら 0) + 4096 未満 + 照合した大きさ」に収まる。
//! - ベクトルレジスタには、[`state::VECTOR_REGISTERS`] から決まった距離の、V0〜V31 に収まる番地だけで触る。
//! - ホストの V レジスタは V0〜V7 だけを使い、このブロックで全体に書いた物だけを読む。そのため、Rust や前のブロックが
//!   残した値はゲストに届かず、呼び出し側のために残す V8〜V15 も変わらない ([`vector`])。
//! - FPCR と FPSR には書かない。ホストの値は [`super::stubs::enter`] が元に戻す。
//! - ホストにない拡張の命令は通さない。
//! - 他のメモリは、[`crate::state`] の表で許した欄と、割り込みのワードだけを触る。
//! - ホストの番地と残りは、ゲストのレジスタ、フラグ、分岐の条件に入らない。
//! - X18、X25 (状態)、SP を書かず、X25 の他は読みもしない。残りは、課金と払い戻しだけで変わる。
//! - 先頭で必ず課金し、足りなければ何もせずに戻る。どの繰り返しも先頭を通り、割り込みを確かめ、1 回につき 1 以上減る。
//!   他のブロックへも、同じページの前方の他は、割り込みを確かめてから進む。
//! - 無条件の分岐の直後は [`SPECULATION_BARRIER`] で、投機実行がそのまま先へ進んでも止まる。
//!
//! 次は確かめない。
//!
//! - ゲストの命令の意味どおりに計算しているか、`sites` と `links` の pc が合っているか。差分テストの役目になる。
//!   間違っていても、ゲストが自分の状態を壊すだけで、外には出ない
//! - 間接分岐 (連結と、共通コードの中の分岐) の予測が外れた先の投機実行。CPU は他のブロックの途中など、ここで確かめた流れにない所へも
//!   進みうる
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
//! - ブロックに入るとき、[`STATE`] と [`BUDGET`] を置き、[`home`] と NZCV にゲストの値を置く
//! - 入るときの残りは 0 以上。負の数から引くと、あふれて正になり、残りがあると見なされうる
//!
//! # 仕組み
//!
//! 先頭への分岐を除くと、語の間の流れには輪がない (あれば拒否する)。そこで、前の語を全て調べ終えた順に、1 語を 1 度ずつ、
//! レジスタの中身の種類 ([`Value`]) を追う。合流では、両方で成り立つことだけを残す。ブロックの 1 回の実行では、どの語も
//! 1 度しか動かない。そのため、値を作った語ごとの番号 ([`Version`]) が同じなら、値も同じになる。
//!
//! 語の復号には、ゲストの命令の解読 ([`crate::decode`]) を使う。符号化 ([`super::asm`]) とは別に書いてあり、同じ誤りは
//! 入らない。ただし、解読が「何もしない」とまとめる物 (ヒント、バリア) と、ゲスト用の定数にする物 (ID レジスタなど) は、
//! ホストでは違う働きをするため、通さない。
//!
//! # TLB の照合
//!
//! 照合は、番地の番号 `of` を最後まで追って確かめる。途中で番地のレジスタを書き換えると番号が変わり、合わなくなる。
//!
//! 1. `of` + 63 までの距離 ([`Derived::LastByte`]) と、`of` の組 ([`Derived::Set`]、[`Value::Set`])
//! 2. 組の 1 つの項目を LDP で読む。タグ ([`Value::Tag`]) とページ ([`Value::Page`])
//! 3. タグと最後のバイトのページ番号の XOR ([`Value::Compared`])。0 だった側でだけ、ページが [`Value::Checked`] になる
//! 4. ページに `of` の下位 12 ビット ([`Derived::Offset`]) を足した番地 ([`Value::Pointer`]) から、照合した大きさまで

use std::mem::{offset_of, size_of};
use std::ops::Range;

use super::registers::{ARGUMENT, BUDGET, REASON, SCRATCH, STATE, holds_guest, home};
use super::*;
use crate::block::{ExitReason, MAX_CODE, MAX_INSNS, Stub, Translation};
use crate::decode::decode;
use crate::insn::{
    Access, AccessOp, AddressMode, BitfieldOp, Data, DataRegisters, Extend, LogicOp, Operand,
    Shift, SystemRegister, SystemValue,
};
use crate::state::{self, TLB_SETS, TLB_WAYS, TlbEntry};

#[cfg(test)]
mod tests;
mod vector;

/// 1 度に照合できる大きさ。DC ZVA の 64 バイトが最大
const MAX_CHECKED: u64 = 64;

/// V0〜V31 の大きさ
const VECTOR_BYTES: i64 = 32 * 16;

/// 通さなかった理由
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// 命令の数、ページ、版、長さが決まりに合わない
    Shape,
    /// 変換器が作らない語
    Undecodable,
    /// [`Translation::stubs`] が、飛び先を書き込む前の B を指さない
    StubRef,
    /// [`Translation::sites`] が、語を位置の順に指さないか、命令の順に合わない
    Site,
    /// [`Translation::links`] が、自分の番号を入れる 2 語を指さない
    LinkRef,
    /// 決まった形でない間接分岐
    IndirectBranch,
    /// ブロックの外への分岐か、終わりを越えて進む
    Target,
    /// 無条件の分岐の直後が [`SPECULATION_BARRIER`] でない
    Barrier,
    /// 他の語から届かない
    Unreachable,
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
    /// 使ってはならないレジスタ
    ReservedRegister,
    /// ゲストの値でない物を、計算、保存、分岐の条件に使う
    HostValue,
    /// 使ってはならない V レジスタか、全体を書く前に読む
    VectorRegister,
    /// 許していない状態の欄か、変換器が作らない形のアクセス
    Access,
    /// TLB の照合が決まった形でない
    TlbCheck,
    /// 照合していないか、照合した範囲を越えるアクセス
    GuestAccess,
    /// ベクトルレジスタの範囲を越える番地
    VectorAccess,
    /// 共通コードに渡す値が違う
    StubArgument,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// 機械語の中の位置
    pub at: usize,
    pub reason: Reason,
}

type Checked<T = ()> = Result<T, Reason>;

/// `pc` から始まるブロックを確かめる。
///
/// `links` は、このブロックに割り当てた [`crate::state::LinkSlot`] の範囲。呼ぶ前に、[`Translation::links`] の番号を
/// 機械語に書き込んでおく。[`Translation::stubs`] の飛び先は、確かめた後に書き込む。他の語と `sites`、`links`、
/// `insns`、`metered` は、その後変えてはならない。
///
/// `metered` は、呼び出し側がどちらの版として動かすか。
pub fn verify(
    pc: u64,
    translation: &Translation,
    metered: bool,
    links: Range<u32>,
) -> Result<(), Refusal> {
    verify_for(extensions(), pc, translation, metered, links)
}

/// ホストの拡張が `host` のときの [`verify()`]
fn verify_for(
    host: Features,
    pc: u64,
    translation: &Translation,
    metered: bool,
    links: Range<u32>,
) -> Result<(), Refusal> {
    Verifier::new(host, pc, translation, metered, links)?.run()
}

/// ゲストの値の番号。同じ番号なら、同じ値
type Version = u32;

/// レジスタの中身の種類。`usize` は、機械語の中の語の番号
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    /// 不定。読んではならない
    Unknown,
    Guest(Guest),
    /// [`state::COUNTER`] の値。残りを引くと、ゲストの値になる
    Counter,
    /// 割り込みのワードの番地
    InterruptPointer,
    /// 割り込みのワード
    Interrupt,
    /// 0 でないと分かった、割り込みのワード
    Interrupted,
    /// [`state::VECTOR_REGISTERS`]。V0 の番地
    VectorPointer,
    /// 基準 + `of` の組までの距離
    Set {
        of: Version,
    },
    /// `of` の組の、`place` のタグ
    Tag {
        of: Version,
        place: Place,
    },
    /// 照合していないページ
    Page {
        of: Version,
        place: Place,
    },
    /// 0 なら、`of` から `last` バイト先までが、`place` のページにある
    Compared {
        of: Version,
        last: u8,
        place: Place,
    },
    /// `of` から `last` バイト先までが、このページにあると確かめた
    Checked {
        of: Version,
        last: u8,
        half: Half,
    },
    /// [`Value::Checked`] のページの中の、`of` の番地
    Pointer {
        of: Version,
        last: u8,
        half: Half,
    },
    /// このブロックの語の番地
    Code(usize),
    /// [`Translation::links`] の何番目かの番号の、下位 16 ビット
    LinkLow(u32),
    /// 番号の全体
    Link(u32),
    /// [`crate::state::LinkSlot::code`]
    LinkTarget(u32),
}

/// ゲストに見せてよい値
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Guest {
    version: Version,
    derived: Derived,
    known: Option<u64>,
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
    /// TLB の組の番号
    Set {
        of: Version,
    },
    /// ページの中の位置
    Offset {
        of: Version,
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

/// いつも 0 の値の番号。XZR が持つ
const ZERO: Version = 0;

impl Guest {
    fn new(version: Version) -> Self {
        Self {
            version,
            derived: Derived::Nothing,
            known: None,
        }
    }
}

/// ある語の直前の状態
#[derive(Clone, Copy, Debug)]
struct State {
    /// X0〜X30。[`holds_guest`] のレジスタは、いつも [`Value::Guest`]
    registers: [Value; 31],
    /// 全体を書いた、ホストの V レジスタ
    vectors: vector::Written,
    /// この語が課金で、直後に残りの試験が要る
    charged: Option<usize>,
    /// この語の課金で、残りが足りなかった。[`Stub::Budget`] で戻る他はない
    exhausted: Option<usize>,
    /// 割り込みのワードが 0 だった
    quiet: bool,
    /// 今のゲストの命令は、少なくともこの番目
    floor: usize,
    /// 1 命令ごとに引く版で、今課金した命令
    insn: Option<usize>,
}

/// `reg` の欄。触ってはならないレジスタなら Err
fn place_of(reg: Reg) -> Checked<usize> {
    match reg {
        Reg::X(number) if holds_guest(reg) || SCRATCH.contains(&reg) => Ok(number.into()),
        _ => Err(Reason::ReservedRegister),
    }
}

impl State {
    fn value(&self, reg: Reg) -> Checked<Value> {
        if reg == Reg::Zr {
            return Ok(Value::Guest(Guest {
                known: Some(0),
                ..Guest::new(ZERO)
            }));
        }
        Ok(self.registers[place_of(reg)?])
    }

    fn guest(&self, reg: Reg) -> Checked<Guest> {
        match self.value(reg)? {
            Value::Guest(guest) => Ok(guest),
            _ => Err(Reason::HostValue),
        }
    }

    fn write(&mut self, reg: Reg, value: Value) -> Checked {
        if !SCRATCH.contains(&reg) {
            if reg != Reg::Zr {
                place_of(reg)?;
            }
            if !matches!(value, Value::Guest(_)) {
                return Err(Reason::HostValue);
            }
            if reg == Reg::Zr {
                return Ok(());
            }
        }
        self.registers[place_of(reg)?] = value;
        Ok(())
    }

    /// タグが合った側で、同じ項目のページを使えるようにする
    fn tag_matched(&mut self, of: Version, last: u8, place: Place) {
        for value in &mut self.registers {
            if *value == (Value::Page { of, place }) {
                let half = place.half;
                *value = Value::Checked { of, last, half };
            }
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
            (Value::Guest(a), Value::Guest(b)) => Value::Guest(Guest {
                version: self.version(a.version, b.version),
                derived: if a.derived == b.derived {
                    a.derived
                } else {
                    Derived::Nothing
                },
                known: a.known.filter(|_| a.known == b.known),
            }),
            _ => Value::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Word {
    Insn(Insn),
    Stub(Stub),
    /// [`SPECULATION_BARRIER`] の 1 つ
    Barrier,
}

/// 語の次に進む所
#[derive(Clone, Copy, Default)]
struct Next {
    /// 次の語へ続く
    falls: bool,
    /// 条件分岐か B の飛び先
    taken: Option<usize>,
}

struct Verifier<'a> {
    pc: u64,
    translation: &'a Translation,
    code: Vec<u32>,
    words: Vec<Word>,
    nexts: Vec<Next>,
    /// 語ごとの [`crate::block::Site`] の命令
    sites: Vec<Option<usize>>,
    /// 語ごとの、[`Translation::links`] の番号と、2 語目か
    links: Vec<Option<(u32, bool)>>,
    /// まだ調べていない、前の語の数
    waiting: Vec<u32>,
    /// 合流を待つ語の、`states` の番号
    held: Vec<Option<u32>>,
    states: Vec<State>,
    free: Vec<u32>,
    /// 前の語を全て調べ終えた語
    ready: Vec<usize>,
    versions: Version,
    /// 1 命令ごとに引く版で、課金のあった命令
    charged: Vec<bool>,
}

fn refuse<T>(index: usize, reason: Reason) -> Result<T, Refusal> {
    let at = 4 * index;
    Err(Refusal { at, reason })
}

impl<'a> Verifier<'a> {
    fn new(
        host: Features,
        pc: u64,
        translation: &'a Translation,
        metered: bool,
        links: Range<u32>,
    ) -> Result<Self, Refusal> {
        let Translation { code, insns, .. } = translation;
        let (code, rest) = code.as_chunks::<4>();
        let rest_of_page = (4096 - pc % 4096) / 4;
        if translation.metered != metered
            || !(1..=MAX_INSNS.min(rest_of_page as usize)).contains(insns)
            || !pc.is_multiple_of(4)
            || !(1..=MAX_CODE / 4).contains(&code.len())
            || !rest.is_empty()
        {
            return refuse(0, Reason::Shape);
        }
        let code: Vec<_> = code.iter().map(|word| u32::from_le_bytes(*word)).collect();
        let count = code.len();
        let stubs = read_stubs(translation, &code)?;
        let words = read_words(&code, &stubs, host)?;
        let mut verifier = Self {
            pc,
            translation,
            nexts: Vec::with_capacity(count),
            sites: read_sites(translation, count)?,
            links: read_links(translation, &code, links)?,
            code,
            words,
            waiting: vec![0; count],
            held: vec![None; count],
            states: Vec::new(),
            free: Vec::new(),
            ready: Vec::new(),
            versions: ZERO,
            charged: vec![false; if metered { *insns } else { 0 }],
        };
        for index in 0..count {
            let next = match verifier.next(index) {
                Ok(next) => next,
                Err(reason) => return refuse(index, reason),
            };
            if next.falls {
                verifier.waiting[index + 1] += 1;
            }
            if let Some(target) = next.taken {
                verifier.waiting[target] += 1;
            }
            verifier.nexts.push(next);
        }
        // 先頭へ戻る所では、ブロックの入口の条件を確かめ、何も引き継がない
        verifier.waiting[0] = 0;
        Ok(verifier)
    }

    fn next(&self, index: usize) -> Checked<Next> {
        let (falls, offset) = match self.words[index] {
            // 分岐の直後の他に置いたバリアは、次の語が届かないことで分かる
            Word::Stub(_)
            | Word::Barrier
            | Word::Insn(Insn::BranchRegister { link: false, .. }) => (false, None),
            Word::Insn(Insn::Branch { link: true, .. }) => return Err(Reason::Undecodable),
            Word::Insn(Insn::Branch { offset, .. }) => (false, Some(offset)),
            Word::Insn(
                Insn::BranchIf { offset, .. }
                | Insn::CompareBranch { offset, .. }
                | Insn::TestBranch { offset, .. },
            ) => (true, Some(offset)),
            Word::Insn(_) => (true, None),
        };
        if falls && index + 1 >= self.words.len() {
            return Err(Reason::Target);
        }
        let taken = offset.map(|offset| self.landing(index, offset));
        Ok(Next {
            falls,
            taken: taken.transpose()?,
        })
    }

    /// 語 `index` から `offset` バイト先の語
    fn landing(&self, index: usize, offset: i64) -> Checked<usize> {
        let target = (index as i64).checked_add(offset / 4);
        target
            .filter(|_| offset % 4 == 0)
            .and_then(|target| usize::try_from(target).ok())
            .filter(|target| *target < self.words.len())
            .ok_or(Reason::Target)
    }

    fn fresh(&mut self) -> Guest {
        self.versions += 1;
        Guest::new(self.versions)
    }

    /// ブロックの入口
    fn entry(&mut self) -> State {
        let mut registers = [Value::Unknown; 31];
        for (number, value) in registers.iter_mut().enumerate() {
            if holds_guest(Reg::X(number as u8)) {
                *value = Value::Guest(self.fresh());
            }
        }
        State {
            registers,
            vectors: vector::Written::default(),
            charged: None,
            exhausted: None,
            quiet: false,
            floor: 0,
            insn: None,
        }
    }

    fn run(mut self) -> Result<(), Refusal> {
        let mut state = self.entry();
        let mut index = 0;
        self.waiting[0] = u32::MAX; // 2 度調べない
        loop {
            let taken = match self.step(index, &mut state) {
                Ok(taken) => taken,
                Err(reason) => return refuse(index, reason),
            };
            let next = self.nexts[index];
            if let Some(target) = next.taken {
                self.deliver(index, target, taken.as_ref().unwrap_or(&state))?;
            }
            if next.falls {
                if self.waiting[index + 1] == 1 && self.held[index + 1].is_none() {
                    index += 1;
                    self.waiting[index] = u32::MAX;
                    continue;
                }
                self.deliver(index, index + 1, &state)?;
            }
            let Some(next) = self.ready.pop() else {
                break;
            };
            index = next;
            self.waiting[index] = u32::MAX;
            let Some(held) = self.held[index].take() else {
                return refuse(index, Reason::UnchargedLoop);
            };
            state = self.states[held as usize];
            self.free.push(held);
        }
        let unreachable = |(index, waiting): (usize, &u32)| {
            let barrier = matches!(self.words[index], Word::Barrier);
            index > 0 && *waiting == 0 && !barrier
        };
        if let Some(index) = self.waiting.iter().enumerate().position(unreachable) {
            return refuse(index, Reason::Unreachable);
        }
        // 輪の中の語は、前の語が終わらないため調べられない
        let stuck = |(index, waiting): (usize, &u32)| {
            *waiting != u32::MAX && !matches!(self.words[index], Word::Barrier)
        };
        if let Some(index) = self.waiting.iter().enumerate().position(stuck) {
            return refuse(index, Reason::UnchargedLoop);
        }
        if self.charged.contains(&false) {
            return refuse(0, Reason::Charge);
        }
        Ok(())
    }

    /// `from` から `target` へ進む
    fn deliver(&mut self, from: usize, target: usize, state: &State) -> Result<(), Refusal> {
        if target == 0 {
            return match leave(state, state.quiet) {
                Ok(()) => Ok(()),
                Err(reason) => refuse(from, reason),
            };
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
        // 課金の直後にも、残りが足りないと分かった後にも、他の道からは入れない
        if old.exhausted != new.exhausted || old.charged != new.charged {
            return refuse(from, Reason::BudgetExit);
        }
        let mut merge = Merge {
            pairs: Vec::new(),
            versions: &mut self.versions,
        };
        for (old, new) in old.registers.iter_mut().zip(new.registers) {
            *old = merge.value(*old, new);
        }
        old.vectors = old.vectors.common(new.vectors);
        old.quiet &= new.quiet;
        old.floor = old.floor.max(new.floor);
        old.insn = old.insn.filter(|_| old.insn == new.insn);
        Ok(())
    }

    /// 語 `index` を確かめ、`state` を次の語の直前の物にする。分岐する側で違えば、その状態を返す。
    fn step(&mut self, index: usize, state: &mut State) -> Checked<Option<State>> {
        if state.exhausted.is_some() {
            return self.budget_exit(index, state).map(|()| None);
        }
        // 課金が続いていても、試験のない課金を通さないように、先に見る
        if let Some(charge) = state.charged.take() {
            return self.test_budget(index, charge, state).map(Some);
        }
        let word = self.words[index];
        if let Word::Insn(Insn::Data(Data::AddSub {
            sub: true,
            rd: BUDGET,
            ..
        })) = word
            && (index == 0 || self.translation.metered)
        {
            return self.charge(index, state).map(|()| None);
        }
        if index == 0 {
            return Err(Reason::Charge);
        }
        if let Some(insn) = self.sites[index] {
            if insn < state.floor || self.translation.metered && state.insn != Some(insn) {
                return Err(Reason::Site);
            }
            state.floor = insn;
        }
        if let Some((link, second)) = self.links[index] {
            if second && state.value(ARGUMENT)? != Value::LinkLow(link) {
                return Err(Reason::LinkRef);
            }
            let value = if second {
                Value::Link(link)
            } else {
                Value::LinkLow(link)
            };
            return state.write(ARGUMENT, value).map(|()| None);
        }
        let insn = match word {
            Word::Insn(insn) => insn,
            Word::Stub(stub) => return self.leave_through(state, stub).map(|()| None),
            Word::Barrier => return Err(Reason::Undecodable),
        };
        match insn {
            Insn::Branch { .. } | Insn::BranchIf { .. } => Ok(None),
            Insn::CompareBranch {
                sf, nonzero, rt, ..
            } => compare_branch(state, sf, nonzero, rt).map(Some),
            Insn::TestBranch { rt, .. } => state.guest(rt).map(|_| None),
            Insn::BranchRegister { rn, .. } => self.follow_link(index, state, rn).map(|()| None),
            _ => self.compute(index, &insn, state).map(|()| None),
        }
    }

    /// 残りが足りなかった後は、課金の番地を渡して戻るだけ。途中で何かをすると、課金を取り消した後にもう一度実行される
    fn budget_exit(&mut self, index: usize, state: &mut State) -> Checked {
        let charge = state.exhausted.map(Value::Code);
        match self.words[index] {
            Word::Insn(insn @ Insn::Address { .. }) => self.compute(index, &insn, state),
            Word::Stub(Stub::Budget) if Some(state.value(ARGUMENT)?) == charge => Ok(()),
            _ => Err(Reason::BudgetExit),
        }
    }

    fn charge(&mut self, index: usize, state: &mut State) -> Checked {
        let Word::Insn(Insn::Data(Data::AddSub {
            sf: true,
            sub: true,
            set_flags: false,
            rd: BUDGET,
            rn: BUDGET,
            operand: Operand::Immediate(amount),
        })) = self.words[index]
        else {
            return Err(Reason::Charge);
        };
        if self.translation.metered {
            let insn = self.sites[index].ok_or(Reason::Charge)?;
            let follows = if index == 0 {
                insn == 0
            } else {
                insn > state.floor
            };
            if amount != 1 || !follows {
                return Err(Reason::Charge);
            }
            state.floor = insn;
            state.insn = Some(insn);
            self.charged[insn] = true;
        } else if amount != self.translation.insns as u64
            || self.sites[index].is_some_and(|n| n > 0)
        {
            return Err(Reason::Charge);
        }
        state.charged = Some(index);
        Ok(())
    }

    /// 課金の直後の、残りが負なら分岐する命令
    fn test_budget(&self, index: usize, charge: usize, state: &State) -> Checked<State> {
        match self.words[index] {
            // 次の語に飛ぶと、足りるときも足りないときも同じ所に進む。合流で断るが、理由が分かるようにここで断る
            Word::Insn(Insn::TestBranch {
                nonzero: true,
                rt: BUDGET,
                bit: 63,
                offset: 8..,
            }) => Ok(State {
                exhausted: Some(charge),
                ..*state
            }),
            _ => Err(Reason::BudgetTest),
        }
    }

    /// 連結の表を通る分岐
    fn follow_link(&self, index: usize, state: &State, rn: Reg) -> Checked {
        let Value::LinkTarget(link) = state.value(rn)? else {
            return Err(Reason::IndirectBranch);
        };
        // つないでいない間は、共通コードが ARGUMENT の番号を使う。RET は、予測に使う履歴を壊すため通さない
        let branch = self.code[index] & !(0x1f << 5) == 0xd61f_0000;
        if !branch || state.value(ARGUMENT)? != Value::Link(link) {
            return Err(Reason::IndirectBranch);
        }
        // 確かめなくてよいのは、同じページの前方だけ。進むたびに pc が増えるため、必ず終わる
        let pc = self.translation.links[link as usize].pc;
        let ahead = pc > self.pc && pc / 4096 == self.pc / 4096;
        leave(state, ahead || state.quiet)
    }

    fn leave_through(&self, state: &State, stub: Stub) -> Checked {
        let argument = state.value(ARGUMENT)?;
        let insns = self.translation.insns;
        let metered = self.translation.metered;
        let is = |value, expected| matches!(value, Value::Guest(Guest { known: Some(known), .. }) if known == expected);
        let correct = match stub {
            // ブロックの最後の命令の後に戻る。他の理由はホストの番地を渡すため、専用の共通コードが入れる
            Stub::Exit => {
                // SVC と、FPCR か FPSR への書き込み
                let reason = state.value(REASON)?;
                [ExitReason::Syscall, ExitReason::Control, ExitReason::Status]
                    .into_iter()
                    .any(|known| is(reason, known as u64))
                    && is(argument, self.pc.wrapping_add(4 * insns as u64))
                    && state.floor < insns
                    && (!metered || state.insn == Some(insns - 1))
            }
            // 割り込みは共通コードが確かめる
            Stub::Dispatch => matches!(argument, Value::Guest(_)),
            Stub::LoopInterrupt => {
                argument == Value::Code(0) && state.registers.contains(&Value::Interrupted)
            }
            // 実行ループが、`insn` 番目から後の分を戻す
            Stub::Miss | Stub::Step => {
                let insn = match argument {
                    Value::Code(site) => self.sites[site],
                    _ => None,
                };
                insn.is_some_and(|insn| {
                    insn >= state.floor && (!metered || state.insn == Some(insn))
                })
            }
            // 足りないと分かった所からだけ届く
            Stub::Budget => return Err(Reason::BudgetExit),
            // 連結の表だけが指す
            Stub::Unlinked => false,
        };
        correct.then_some(()).ok_or(Reason::StubArgument)
    }

    /// 分岐しない命令
    fn compute(&mut self, index: usize, insn: &Insn, state: &mut State) -> Checked {
        match *insn {
            Insn::Data(data) => self.data(data, state),
            Insn::Address {
                rd: ARGUMENT,
                page: false,
                offset,
            } => {
                let target = self.landing(index, offset)?;
                state.write(ARGUMENT, Value::Code(target))
            }
            Insn::ReadSystem {
                rt,
                value: SystemValue::Register(SystemRegister::Flags | SystemRegister::Fpsr),
            } => state.write(rt, Value::Guest(self.fresh())),
            Insn::WriteSystem {
                rt,
                register: SystemRegister::Flags,
            } => state.guest(rt).map(|_| ()),
            Insn::Access(access) => self.access(access, state),
            Insn::Structure(structure) => self.structure(structure, state),
            Insn::Float(_) | Insn::Vector(_) | Insn::FloatVector(_) | Insn::Crypto(_) => {
                self.vector(insn, state)
            }
            _ => Err(Reason::Undecodable),
        }
    }

    fn access(&mut self, access: Access, state: &mut State) -> Checked {
        let Access {
            op,
            size,
            data,
            address,
            aligned: false,
        } = access
        else {
            return Err(Reason::Access);
        };
        let load = op != AccessOp::Store;
        let whole = size == 3 && matches!(op, AccessOp::Load | AccessOp::Store);
        let pair = matches!(
            data,
            DataRegisters::GeneralPair(..) | DataRegisters::VectorPair(..)
        );
        // 書き戻す形と、pc からの距離の形は、どこにも使わない
        let (base, index, offset) = match address {
            AddressMode::Offset { base, offset } => (base, None, offset),
            AddressMode::Indexed {
                base,
                index,
                extend:
                    Extend {
                        signed: false,
                        size: 3,
                    },
                amount,
            } => (base, Some((index, amount)), 0),
            _ => return Err(Reason::Access),
        };
        let bytes = i64::from(1 + u8::from(pair)) << size;
        if base == STATE {
            let DataRegisters::General(first) = data else {
                return Err(Reason::Access);
            };
            if !whole {
                return Err(Reason::Access);
            }
            let Some((index, amount)) = index else {
                return self.state_field(load, offset, first, state);
            };
            return match state.value(index)? {
                Value::Link(link) if load && amount == 3 => {
                    state.write(first, Value::LinkTarget(link))
                }
                _ => Err(Reason::Access),
            };
        }
        match state.value(base)? {
            Value::InterruptPointer => {
                let word = op == AccessOp::Load && size == 2 && offset == 0 && index.is_none();
                let (true, DataRegisters::General(first)) = (word, data) else {
                    return Err(Reason::Access);
                };
                return state.write(first, Value::Interrupt);
            }
            Value::Set { of } => {
                let place = tlb_place(offset).filter(|_| load && whole && index.is_none());
                let (Some(place), DataRegisters::GeneralPair(first, second)) = (place, data) else {
                    return Err(Reason::TlbCheck);
                };
                state.write(first, Value::Tag { of, place })?;
                return state.write(second, Value::Page { of, place });
            }
            Value::VectorPointer => {
                if index.is_some() || offset < 0 || offset + bytes > VECTOR_BYTES {
                    return Err(Reason::VectorAccess);
                }
            }
            Value::Checked { of, last, half } => {
                let Some((index, 0)) = index else {
                    return Err(Reason::GuestAccess);
                };
                if state.guest(index)?.derived != (Derived::Offset { of }) {
                    return Err(Reason::GuestAccess);
                }
                allows(load, half, bytes, last)?;
            }
            Value::Pointer { last, half, .. } => {
                if index.is_some() || offset < 0 {
                    return Err(Reason::GuestAccess);
                }
                allows(load, half, offset + bytes, last)?;
            }
            _ => return Err(Reason::GuestAccess),
        }
        let (first, second) = match data {
            DataRegisters::General(first) => (first, None),
            DataRegisters::GeneralPair(first, second) => (first, Some(second)),
            // 読むと、残りの上位は 0 になる
            DataRegisters::Vector(first) => return state.vectors.transfer(load, [first]),
            DataRegisters::VectorPair(first, second) => {
                return state.vectors.transfer(load, [first, second]);
            }
        };
        for reg in [Some(first), second].into_iter().flatten() {
            if load {
                let value = Value::Guest(self.fresh());
                state.write(reg, value)?;
            } else {
                state.guest(reg)?;
            }
        }
        Ok(())
    }

    /// 状態の欄の、64 ビットの読み書き
    fn state_field(&mut self, load: bool, offset: i64, rt: Reg, state: &mut State) -> Checked {
        let is = |field: i32| offset == i64::from(field);
        // ホストのレジスタにある物の欄は、機械語が動く間は古い
        let mut slots = (0..=30).map(Reg::X).chain([Reg::Sp]);
        let guest = is(state::THREAD_POINTER)
            || is(state::MONITOR_ADDRESS)
            || is(state::MONITOR_SIZE)
            || is(state::FP_CONTROL)
            || is(state::FP_STATUS)
            || is(state::SECOND_HITS)
            || slots.any(|reg| home(reg).is_none() && state::register(reg).is_some_and(is));
        if !load {
            return if guest {
                state.guest(rt).map(|_| ())
            } else {
                Err(Reason::Access)
            };
        }
        let value = if guest {
            Value::Guest(self.fresh())
        } else if is(state::COUNTER) {
            Value::Counter
        } else if is(state::INTERRUPT_WORD) {
            Value::InterruptPointer
        } else if is(state::VECTOR_REGISTERS) {
            Value::VectorPointer
        } else {
            return Err(Reason::Access);
        };
        state.write(rt, value)
    }

    fn data(&mut self, data: Data, state: &mut State) -> Checked {
        // 残りに触る物は、払い戻しと、CNTVCT_EL0 の計算だけ。状態の番地に触る物は、TLB の組の計算だけ
        if let Data::AddSub {
            sf: true,
            sub,
            set_flags: false,
            rd,
            rn,
            operand,
        } = data
        {
            if rd == BUDGET || rn == BUDGET {
                return match operand {
                    Operand::Immediate(amount) if rd == rn && !sub => self.refund(amount, state),
                    _ => Err(Reason::Refund),
                };
            }
            if let Operand::Shifted {
                rm,
                shift: Shift::Left,
                amount,
            } = operand
            {
                if sub && rm == BUDGET && amount == 0 {
                    if state.value(rn)? != Value::Counter {
                        return Err(Reason::HostValue);
                    }
                    let value = Value::Guest(self.fresh());
                    return state.write(rd, value);
                }
                if !sub && rn == STATE {
                    let set_bytes = TLB_WAYS * size_of::<TlbEntry>();
                    let Derived::Set { of } = state.guest(rm)?.derived else {
                        return Err(Reason::TlbCheck);
                    };
                    if 1 << amount != set_bytes {
                        return Err(Reason::TlbCheck);
                    }
                    return state.write(rd, Value::Set { of });
                }
                if !sub
                    && rn != STATE
                    && let Value::Checked { of, last, half } = state.value(rn)?
                {
                    let offset = state.guest(rm)?.derived;
                    if amount != 0 || offset != (Derived::Offset { of }) {
                        return Err(Reason::GuestAccess);
                    }
                    return state.write(rd, Value::Pointer { of, last, half });
                }
            }
        }
        if let Data::Logic {
            sf: true,
            op: LogicOp::Xor,
            invert: false,
            set_flags: false,
            rd,
            rn,
            operand:
                Operand::Shifted {
                    rm,
                    shift: Shift::LogicalRight,
                    amount: 12,
                },
        } = data
            && let Value::Tag { of, place } = state.value(rn)?
        {
            let address = state.guest(rm)?;
            let last = match address.derived {
                _ if address.version == of => 0,
                Derived::LastByte { of: from, last } if from == of => last,
                _ => return Err(Reason::TlbCheck),
            };
            return state.write(rd, Value::Compared { of, last, place });
        }

        let used = registers_of(&data);
        for reg in used.read.into_iter().flatten() {
            state.guest(reg)?;
        }
        let Some(rd) = used.written else {
            return Ok(());
        };
        let known = match data {
            Data::Move { value, .. } => Some(value),
            Data::MoveKeep {
                sf: true,
                rd,
                value,
                shift,
            } => state.guest(rd)?.known.map(|old| {
                let mask = 0xffff << shift;
                old & !mask | u64::from(value) << shift
            }),
            _ => None,
        };
        let derived = derive(state, data)?;
        let value = Guest {
            known,
            derived,
            ..self.fresh()
        };
        state.write(rd, Value::Guest(value))
    }

    /// 分岐した命令の次から、飛び先の手前までの分を戻す。今の命令は少なくとも `floor` 番目なので、次の命令は
    /// 少なくとも `floor + 戻す数 + 1` 番目になり、ブロックの終わりを越えない。戻す合計は、必ず課金より少ない
    fn refund(&self, amount: u64, state: &mut State) -> Checked {
        let next = usize::try_from(amount)
            .ok()
            .and_then(|skipped| (state.floor + 1).checked_add(skipped));
        let next = next.filter(|next| *next <= self.translation.insns);
        match next {
            Some(next) if amount > 0 && !self.translation.metered => {
                state.floor = next;
                Ok(())
            }
            _ => Err(Reason::Refund),
        }
    }
}

fn read_stubs(translation: &Translation, code: &[u32]) -> Result<Vec<Option<Stub>>, Refusal> {
    let mut stubs = vec![None; code.len()];
    for stub in &translation.stubs {
        let wrong = Refusal {
            at: stub.at,
            reason: Reason::StubRef,
        };
        let index = stub.at / 4;
        // 距離が 0 の B
        if !stub.at.is_multiple_of(4) || code.get(index) != Some(&0x1400_0000) {
            return Err(wrong);
        }
        // 同じ所に 2 つあると、どちらを書き込むかが決まらない
        if stubs[index].replace(stub.stub).is_some() {
            return Err(wrong);
        }
    }
    Ok(stubs)
}

/// `enabled` は、ホストの拡張
fn read_words(
    code: &[u32],
    stubs: &[Option<Stub>],
    enabled: Features,
) -> Result<Vec<Word>, Refusal> {
    let mut words = Vec::with_capacity(code.len());
    for (index, word) in code.iter().enumerate() {
        words.push(if let Some(stub) = stubs[index] {
            Word::Stub(stub)
        } else if SPECULATION_BARRIER.contains(word) {
            Word::Barrier
        } else if let Some(insn) = decode(*word, enabled) {
            Word::Insn(insn)
        } else {
            return refuse(index, Reason::Undecodable);
        });
    }
    for (index, word) in words.iter().enumerate() {
        let leaves = match word {
            Word::Stub(_) => true,
            Word::Insn(insn) => insn.ends_block(),
            Word::Barrier => false,
        };
        if leaves && code.get(index + 1..index + 3) != Some(&SPECULATION_BARRIER) {
            return refuse(index, Reason::Barrier);
        }
    }
    Ok(words)
}

/// 位置の順に並び、重ならない。実行ループは、位置から 1 つを探す
fn read_sites(translation: &Translation, count: usize) -> Result<Vec<Option<usize>>, Refusal> {
    let mut sites = vec![None; count];
    let mut from = 0;
    for site in &translation.sites {
        let index = site.at / 4;
        let placed = site.at.is_multiple_of(4) && (from..count).contains(&index);
        if !placed || site.insn >= translation.insns {
            return Err(Refusal {
                at: site.at,
                reason: Reason::Site,
            });
        }
        sites[index] = Some(site.insn);
        from = index + 1;
    }
    Ok(sites)
}

/// 番号を [`ARGUMENT`] に入れる MOVZ と MOVK の、即値の欄の他のビット
const LINK_WORDS: [u32; 2] = [0xd280_0011, 0xf2a0_0011];
const _: () = assert!(matches!(ARGUMENT, Reg::X(0x11)));

fn read_links(
    translation: &Translation,
    code: &[u32],
    slots: Range<u32>,
) -> Result<Vec<Option<(u32, bool)>>, Refusal> {
    let links = &translation.links;
    let mut places = vec![None; code.len()];
    // 1 命令につき 1 つと、終わりの 1 つ
    if links.len() > translation.insns + 1 {
        return refuse(0, Reason::LinkRef);
    }
    let mut used = Vec::with_capacity(links.len());
    for (number, link) in links.iter().enumerate() {
        let index = link.at / 4;
        let slot = code
            .get(index..)
            .and_then(|rest| rest.first_chunk())
            .filter(|_| link.at.is_multiple_of(4))
            .and_then(|words: &[u32; 2]| {
                let immediate = 0xffff << 5;
                let shape = words.map(|word| word & !immediate) == LINK_WORDS;
                let [low, high] = words.map(|word| (word & immediate) >> 5);
                let slot = (low | high << 16).checked_sub(state::link_index(0))?;
                (shape && slot.is_multiple_of(2)).then_some(slot / 2)
            });
        // 2 つが同じ番号だと、片方の pc で上書きされる
        let slot = slot.filter(|slot| slots.contains(slot) && !used.contains(slot));
        let Some(slot) = slot else {
            return Err(Refusal {
                at: link.at,
                reason: Reason::LinkRef,
            });
        };
        used.push(slot);
        places[index] = Some((number as u32, false));
        places[index + 1] = Some((number as u32, true));
    }
    Ok(places)
}

/// 次のブロックか、自分の先頭へ進む。`calm` は、割り込みを確かめたか、確かめなくてよい
fn leave(state: &State, calm: bool) -> Checked {
    if state.exhausted.is_some() || state.charged.is_some() {
        return Err(Reason::BudgetExit);
    }
    calm.then_some(()).ok_or(Reason::Interrupt)
}

/// CBZ と CBNZ。分岐しない側を `state` に残し、分岐する側を返す
fn compare_branch(state: &mut State, sf: bool, nonzero: bool, rt: Reg) -> Checked<State> {
    let mut taken = *state;
    let (zero, other) = if nonzero {
        (state, &mut taken)
    } else {
        (&mut taken, state)
    };
    match (zero.value(rt)?, sf) {
        (Value::Guest(_), _) => {}
        (Value::Interrupt, false) => {
            zero.quiet = true;
            other.write(rt, Value::Interrupted)?;
        }
        (Value::Compared { of, last, place }, true) => zero.tag_matched(of, last, place),
        (Value::Compared { .. }, false) => return Err(Reason::TlbCheck),
        _ => return Err(Reason::HostValue),
    }
    Ok(taken)
}

/// TLB の組の先頭から見た LDP の距離が、どの項目の、どちらの半分か
fn tlb_place(offset: i64) -> Option<Place> {
    let offset = usize::try_from(offset - i64::from(state::TLB)).ok()?;
    let way = offset / size_of::<TlbEntry>();
    let half = match offset % size_of::<TlbEntry>() {
        at if at == offset_of!(TlbEntry, read_tag) => Half::Read,
        at if at == offset_of!(TlbEntry, write_tag) => Half::Write,
        _ => return None,
    };
    (way < TLB_WAYS).then_some(Place {
        way: way as u8,
        half,
    })
}

// LDP で、タグの直後のページを読む
const _: () = assert!(
    offset_of!(TlbEntry, read_page) == offset_of!(TlbEntry, read_tag) + 8
        && offset_of!(TlbEntry, write_page) == offset_of!(TlbEntry, write_tag) + 8
);

/// 照合した番地から `end` バイト目の手前まで触ってよいか。
///
/// 書けるページは必ず読めるため、書き込みの照合だけで、読むこともできる (LSE のアトミックなど)。逆は許さない
fn allows(load: bool, checked: Half, end: i64, last: u8) -> Checked {
    let allowed = load || checked == Half::Write;
    if !allowed || end > i64::from(last) + 1 {
        return Err(Reason::GuestAccess);
    }
    Ok(())
}

/// 番地の計算の途中
fn derive(state: &State, data: Data) -> Checked<Derived> {
    const SET_LAST: u8 = 12 + TLB_SETS.ilog2() as u8 - 1;
    Ok(match data {
        Data::AddSub {
            sf: true,
            sub: false,
            rn,
            operand: Operand::Immediate(last @ 0..MAX_CHECKED),
            ..
        } => Derived::LastByte {
            of: state.guest(rn)?.version,
            last: last as u8,
        },
        Data::Bitfield {
            sf: true,
            op: BitfieldOp::Unsigned,
            rn,
            rotate,
            last,
            ..
        } => {
            let of = state.guest(rn)?.version;
            match (rotate, last) {
                (12, SET_LAST) => Derived::Set { of },
                (0, 11) => Derived::Offset { of },
                _ => Derived::Nothing,
            }
        }
        _ => Derived::Nothing,
    })
}

struct Used {
    read: [Option<Reg>; 3],
    written: Option<Reg>,
}

/// 命令が読み書きするレジスタ。変換器の物とは別に書き、誤りに気付けるようにする
fn registers_of(data: &Data) -> Used {
    let of = |operand| match operand {
        Operand::Immediate(_) => None,
        Operand::Shifted { rm, .. } | Operand::Extended { rm, .. } => Some(rm),
    };
    let (read, written) = match *data {
        Data::Move { rd, .. } => ([None; 3], Some(rd)),
        Data::MoveKeep { rd, .. } => ([Some(rd), None, None], Some(rd)),
        Data::Bitfield { op, rd, rn, .. } => {
            let kept = (op == BitfieldOp::Insert).then_some(rd);
            ([Some(rn), kept, None], Some(rd))
        }
        Data::Unary { rd, rn, .. } => ([Some(rn), None, None], Some(rd)),
        Data::CompareIf { rn, operand, .. } => ([Some(rn), of(operand), None], None),
        Data::AddSub {
            rd, rn, operand, ..
        }
        | Data::Logic {
            rd, rn, operand, ..
        } => ([Some(rn), of(operand), None], Some(rd)),
        Data::Extract { rd, rn, rm, .. }
        | Data::AddSubCarry { rd, rn, rm, .. }
        | Data::Select { rd, rn, rm, .. }
        | Data::Divide { rd, rn, rm, .. }
        | Data::ShiftBy { rd, rn, rm, .. }
        | Data::MultiplyHigh { rd, rn, rm, .. }
        | Data::Crc32 { rd, rn, rm, .. } => ([Some(rn), Some(rm), None], Some(rd)),
        Data::Multiply { rd, rn, rm, ra, .. } | Data::MultiplyLong { rd, rn, rm, ra, .. } => {
            ([Some(rn), Some(rm), Some(ra)], Some(rd))
        }
    };
    Used { read, written }
}
