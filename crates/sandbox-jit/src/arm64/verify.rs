//! 検証器。変換した 1 ブロックを、実行できる領域に置く前に確かめる (PRD §5.4)。
//!
//! go-linux の `internal/translate/verify.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 変換器を信用しない。[`Translation`] の中身は、機械語も `stubs`、`sites`、`links` も、嘘でありうるものとして
//! 扱う。[`verify()`] が Ok を返したブロックでは、次が成り立つ。
//!
//! - 全ての語が、変換器の作る形に復号できる。分岐は、このブロックの語と、決まった共通コードだけに進む。間接分岐はない。
//! - メモリは、[`crate::state`] の表で許した欄と、割り込みのワードだけを触る。
//! - ホストの番地と残りは、ゲストのレジスタ、フラグ、分岐の条件に入らない。
//! - X18、X25 (状態)、X28、X29、SP を書かず、X25 の他は読みもしない。残りは、課金と払い戻しだけで変わる。
//! - 先頭で必ず課金し、足りなければ何もせずに戻る。どの繰り返しも先頭を通り、割り込みを確かめ、1 回につき 1 以上減る。
//! - 無条件の分岐の直後は [`SPECULATION_BARRIER`] で、投機実行がそのまま先へ進んでも止まる。
//!
//! 次は確かめない。
//!
//! - ゲストの命令の意味どおりに計算しているか。差分テストの役目になる。間違っていても、ゲストが自分の状態を壊すだけで、
//!   外には出ない
//! - 間接分岐 (共通コードの中) の予測が外れた先の投機実行。CPU は他のブロックの途中など、ここで確かめた流れにない所へも
//!   進みうる
//! - 飛ばした命令の数。[`Translation`] からは分からず、払い戻しの上限だけを確かめる
//!
//! # 前提
//!
//! 実行ループと共通コードが、次を守ること。
//!
//! - [`state::INTERRUPT_WORD`] は、読める 4 バイトを指す。[`state::COUNTER`] に番地を入れない
//! - ブロックに入るとき、[`STATE`] と [`BUDGET`] を置き、[`home`] のレジスタと NZCV にゲストの値を置く
//! - 入るときの残りは 0 以上。負の数から引くと、あふれて正になり、残りがあると見なされうる
//!
//! # 仕組み
//!
//! 語の間の流れから、先頭への分岐を除いて、輪がないことを確かめる。その後、先頭から流れに沿って、作業用のレジスタの
//! 中身の種類 ([`Value`]) と払い戻しの合計を追う。合流では、両方で成り立つことだけを残す。
//!
//! 語の復号には、ゲストの命令の解読 ([`crate::decode`]) を使う。符号化 ([`super::asm`]) とは別に書いてあり、同じ誤りは
//! 入らない。ただし、解読が「何もしない」とまとめる物 (ヒント、バリア) と、ゲスト用の定数にする物 (ID レジスタなど) は、
//! ホストでは違う働きをするため、通さない。
//!
//! まだ変換しない物の決まりは、ここにもない。[`Stub::Miss`]、[`Stub::Step`]、連結、読み書きは、#63 で足す。

use std::ops::Range;

use super::registers::{ARGUMENT, BUDGET, REASON, SCRATCH, STATE, home};
use super::*;
use crate::block::{ExitReason, MAX_CODE, MAX_INSNS, Stub, Translation};
use crate::decode::decode;
use crate::features::Features;
use crate::insn::{
    Access, AccessOp, AddressMode, BitfieldOp, Data, DataRegisters, Operand, Shift, SystemRegister,
    SystemValue,
};
use crate::state;

#[cfg(test)]
mod tests;

/// 通さなかった理由
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// 命令の数、版、長さが決まりに合わない
    Shape,
    /// 変換器が作らない語
    Undecodable,
    /// [`Translation::stubs`] が、飛び先を書き込む前の B を指さないか、まだ使わない共通コードへ飛ぶ
    StubRef,
    /// [`Translation::sites`] が、課金の始まりを命令の順に指さない
    Site,
    /// 連結はまだ作らない
    LinkRef,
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
    /// 先頭へ、割り込みを確かめずに戻る
    Interrupt,
    /// 使ってはならないレジスタ
    ReservedRegister,
    /// ゲストの値でない物を、計算、保存、分岐の条件に使う
    HostValue,
    /// 許していないメモリアクセス
    Access,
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

/// レジスタの中身の種類。`usize` は、機械語の中の語の番号
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    /// 不定。読んではならない
    Unknown,
    /// ゲストに見せてよい値。定数なら、その値
    Guest(Option<u64>),
    /// [`state::COUNTER`] の値。残りを引くと、ゲストの値になる
    Counter,
    /// 割り込みのワードの番地
    InterruptPointer,
    /// 割り込みのワード
    Interrupt,
    /// 0 でないと分かった、割り込みのワード
    Interrupted,
    /// このブロックの語の番地
    Code(usize),
}

/// ある語の直前の状態
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
    scratch: [Value; 4],
    /// 先頭の課金から払い戻した数の、一番多い経路での合計
    refunded: usize,
    /// 残りが負になった課金。[`Stub::Budget`] で戻る他はない
    exhausted: Option<usize>,
}

impl State {
    const START: Self = Self {
        scratch: [Value::Unknown; 4],
        refunded: 0,
        exhausted: None,
    };

    fn value(&self, reg: Reg) -> Checked<Value> {
        if reg == Reg::Zr {
            return Ok(Value::Guest(Some(0)));
        }
        if home(reg) {
            return Ok(Value::Guest(None));
        }
        let scratch = SCRATCH.iter().position(|scratch| *scratch == reg);
        scratch
            .map(|index| self.scratch[index])
            .ok_or(Reason::ReservedRegister)
    }

    fn guest(&self, reg: Reg) -> Checked<Option<u64>> {
        match self.value(reg)? {
            Value::Guest(known) => Ok(known),
            _ => Err(Reason::HostValue),
        }
    }

    fn write(&mut self, reg: Reg, value: Value) -> Checked {
        if let Some(index) = SCRATCH.iter().position(|scratch| *scratch == reg) {
            self.scratch[index] = value;
            return Ok(());
        }
        if reg != Reg::Zr && !home(reg) {
            return Err(Reason::ReservedRegister);
        }
        match value {
            Value::Guest(_) => Ok(()),
            _ => Err(Reason::HostValue),
        }
    }

    /// 別の経路から来た状態と合わせる。変わったら true
    fn join(&mut self, other: &Self) -> Checked<bool> {
        if self.exhausted != other.exhausted {
            return Err(Reason::BudgetExit);
        }
        let before = *self;
        self.refunded = self.refunded.max(other.refunded);
        for (mine, theirs) in self.scratch.iter_mut().zip(other.scratch) {
            *mine = match (*mine, theirs) {
                (mine, theirs) if mine == theirs => mine,
                (Value::Guest(_), Value::Guest(_)) => Value::Guest(None),
                _ => Value::Unknown,
            };
        }
        Ok(*self != before)
    }
}

/// `pc` から始まるブロックを確かめる。
///
/// `metered` は、呼び出し側がどちらの版として動かすか。`links` は、このブロックに割り当てた連結の範囲で、まだ空だけを通す。
pub fn verify(
    _pc: u64,
    translation: &Translation,
    metered: bool,
    links: Range<u32>,
) -> Result<(), Refusal> {
    let Translation { code, insns, .. } = translation;
    let refused = |at, reason| Err(Refusal { at, reason });
    let (words, rest) = code.as_chunks::<4>();
    if translation.metered != metered
        || !(1..=MAX_INSNS).contains(insns)
        || code.len() > MAX_CODE
        || !rest.is_empty()
    {
        return refused(0, Reason::Shape);
    }
    if let Some(link) = translation.links.first() {
        return refused(link.at, Reason::LinkRef);
    }
    if !links.is_empty() {
        return refused(0, Reason::LinkRef);
    }
    let words: Vec<_> = words.iter().map(|word| u32::from_le_bytes(*word)).collect();
    Verifier::new(translation, words)?.run()
}

struct Verifier<'a> {
    translation: &'a Translation,
    words: Vec<Word>,
    /// 語ごとの、そこから始まる課金の命令の番号
    charges: Vec<Option<usize>>,
}

#[derive(Clone, Copy, Debug)]
enum Word {
    Insn(Insn),
    Stub(Stub),
    /// [`SPECULATION_BARRIER`] の 1 つ
    Barrier,
}

/// 語の次に進む所。`taken` は、条件分岐の飛び先か、B の飛び先
#[derive(Clone, Copy, Default)]
struct Next {
    through: Option<usize>,
    taken: Option<usize>,
}

impl<'a> Verifier<'a> {
    fn new(translation: &'a Translation, code: Vec<u32>) -> Result<Self, Refusal> {
        let refused = |at, reason| Refusal { at, reason };
        let mut stubs = vec![None; code.len()];
        for stub in &translation.stubs {
            let wrong = refused(stub.at, Reason::StubRef);
            let index = stub.at / 4;
            let known = matches!(
                stub.stub,
                Stub::Exit | Stub::Dispatch | Stub::Budget | Stub::LoopInterrupt
            );
            // 距離が 0 の B
            if !stub.at.is_multiple_of(4) || code.get(index) != Some(&0x1400_0000) || !known {
                return Err(wrong);
            }
            if stubs[index].replace(stub.stub).is_some() {
                return Err(wrong);
            }
        }
        let mut words = Vec::with_capacity(code.len());
        for (index, word) in code.iter().enumerate() {
            words.push(if let Some(stub) = stubs[index] {
                Word::Stub(stub)
            } else if SPECULATION_BARRIER.contains(word) {
                Word::Barrier
            } else {
                // 拡張の命令は、ホストにあるか分からないため通さない
                let insn = decode(*word, Features::NONE);
                Word::Insn(insn.ok_or(refused(4 * index, Reason::Undecodable))?)
            });
        }
        for (index, word) in words.iter().enumerate() {
            let leaves = match word {
                Word::Stub(_) => true,
                Word::Insn(insn) => insn.ends_block(),
                Word::Barrier => false,
            };
            let end = code.get(index + 1..index + 3);
            if leaves && end != Some(&SPECULATION_BARRIER) {
                return Err(refused(4 * index, Reason::Barrier));
            }
        }

        let mut charges = vec![None; code.len()];
        if translation.metered {
            if translation.sites.len() != translation.insns {
                return Err(refused(0, Reason::Site));
            }
            let mut from = 0;
            for (insn, site) in translation.sites.iter().enumerate() {
                let index = site.at / 4;
                let placed = site.at.is_multiple_of(4) && (from..code.len()).contains(&index);
                if !placed || site.insn != insn || insn == 0 && index != 0 {
                    return Err(refused(site.at, Reason::Site));
                }
                charges[index] = Some(insn);
                from = index + 1;
            }
        } else {
            // 途中で戻る所は、まだない
            if let Some(site) = translation.sites.first() {
                return Err(refused(site.at, Reason::Site));
            }
            if let Some(first) = charges.first_mut() {
                *first = Some(0);
            }
        }
        Ok(Self {
            translation,
            words,
            charges,
        })
    }

    fn run(&self) -> Result<(), Refusal> {
        let nexts = self.nexts()?;
        self.check_loops(&nexts)?;
        let mut states = vec![None; self.words.len()];
        let refused = |index: usize, reason| Refusal {
            at: 4 * index,
            reason,
        };
        if states.is_empty() {
            return Err(refused(0, Reason::Shape));
        }
        states[0] = Some(State::START);
        let mut waiting = vec![0];
        while let Some(index) = waiting.pop() {
            let Some(before) = states[index] else {
                continue;
            };
            let (through, taken) = self
                .step(index, before)
                .map_err(|reason| refused(index, reason))?;
            let next = nexts[index];
            for (to, state) in [(next.through, through), (next.taken, taken)] {
                // 先頭は、どの経路から来ても、始めの状態で調べてある
                let Some(to) = to.filter(|to| *to != 0) else {
                    continue;
                };
                let changed = match &mut states[to] {
                    Some(known) => known.join(&state).map_err(|reason| refused(to, reason))?,
                    empty => {
                        *empty = Some(state);
                        true
                    }
                };
                if changed {
                    waiting.push(to);
                }
            }
        }
        for (index, state) in states.iter().enumerate() {
            if state.is_none() && !matches!(self.words[index], Word::Barrier) {
                return Err(refused(index, Reason::Unreachable));
            }
        }
        Ok(())
    }

    fn nexts(&self) -> Result<Vec<Next>, Refusal> {
        let find = |index: usize, word: &Word| {
            let inside = |to: usize| (to < self.words.len()).then_some(to).ok_or(Reason::Target);
            let target = |offset: i64| {
                let to = (index as i64).checked_add(offset / 4);
                let to = to.and_then(|to| usize::try_from(to).ok());
                inside(to.ok_or(Reason::Target)?)
            };
            let mut next = Next::default();
            match *word {
                Word::Stub(_) => {}
                Word::Barrier => {
                    // 分岐の直後の他に置いた物は、次の語が届かないことで分かる
                }
                Word::Insn(Insn::Branch { link, offset }) => {
                    if link {
                        return Err(Reason::Undecodable);
                    }
                    next.taken = Some(target(offset)?);
                }
                Word::Insn(
                    Insn::BranchIf { offset, .. }
                    | Insn::CompareBranch { offset, .. }
                    | Insn::TestBranch { offset, .. },
                ) => {
                    next.through = Some(inside(index + 1)?);
                    next.taken = Some(target(offset)?);
                }
                Word::Insn(_) => next.through = Some(inside(index + 1)?),
            }
            Ok(next)
        };
        let words = self.words.iter().enumerate();
        words
            .map(|(index, word)| {
                find(index, word).map_err(|reason| Refusal {
                    at: 4 * index,
                    reason,
                })
            })
            .collect()
    }

    /// 先頭を通らない輪がないか。深さ優先でたどる
    fn check_loops(&self, nexts: &[Next]) -> Result<(), Refusal> {
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            New,
            Open,
            Done,
        }
        let mut marks = vec![Mark::New; nexts.len()];
        for root in 0..nexts.len() {
            if marks[root] != Mark::New {
                continue;
            }
            marks[root] = Mark::Open;
            // (語、次に見る行き先)
            let mut path = vec![(root, 0)];
            while let Some((index, edge)) = path.last_mut() {
                let index = *index;
                let next = [nexts[index].through, nexts[index].taken];
                let Some(to) = next.get(*edge) else {
                    marks[index] = Mark::Done;
                    path.pop();
                    continue;
                };
                *edge += 1;
                let Some(to) = to.filter(|to| *to != 0) else {
                    continue;
                };
                match marks[to] {
                    Mark::Done => {}
                    Mark::New => {
                        marks[to] = Mark::Open;
                        path.push((to, 0));
                    }
                    Mark::Open => {
                        return Err(Refusal {
                            at: 4 * index,
                            reason: Reason::UnchargedLoop,
                        });
                    }
                }
            }
        }
        Ok(())
    }

    /// 語 `index` を確かめ、次の語へ進むときと、分岐するときの状態を返す。
    fn step(&self, index: usize, state: State) -> Checked<(State, State)> {
        let on = |state| Ok((state, state));
        if let Some(start) = state.exhausted {
            return self.leave_exhausted(index, state, start);
        }
        // 課金が続いていても、試験のない課金を通さないように、先に見る
        if let Some(charge) = index.checked_sub(1)
            && self.charges[charge].is_some()
        {
            return self.test_budget(index, charge, state);
        }
        if self.charges[index].is_some() {
            // 先頭では払い戻しの合計も始めに戻る。`run` は、先頭を始めの状態でだけ調べる
            self.check_charge(index)?;
            return on(state);
        }
        let insn = match self.words[index] {
            Word::Insn(insn) => insn,
            Word::Stub(stub) => {
                Self::leave(&state, stub)?;
                return on(state);
            }
            Word::Barrier => return Err(Reason::Undecodable),
        };
        if self.goes_back(index, &insn) {
            return self.go_back(&insn, state);
        }
        match insn {
            Insn::Branch { .. } | Insn::BranchIf { .. } => on(state),
            Insn::CompareBranch { rt, .. } | Insn::TestBranch { rt, .. } => {
                state.guest(rt)?;
                on(state)
            }
            _ => {
                let mut after = state;
                self.compute(index, &insn, &mut after)?;
                on(after)
            }
        }
    }

    /// 残りが足りなかった後は、課金の番地を渡して戻るだけ。
    fn leave_exhausted(
        &self,
        index: usize,
        mut state: State,
        start: usize,
    ) -> Checked<(State, State)> {
        match self.words[index] {
            Word::Insn(insn @ Insn::Address { .. }) => {
                self.compute(index, &insn, &mut state)?;
            }
            Word::Stub(Stub::Budget) if state.value(ARGUMENT)? == Value::Code(start) => {}
            _ => return Err(Reason::BudgetExit),
        }
        Ok((state, state))
    }

    fn check_charge(&self, index: usize) -> Checked {
        let amount = if self.translation.metered {
            1
        } else {
            self.translation.insns
        };
        match self.words[index] {
            Word::Insn(Insn::Data(Data::AddSub {
                sf: true,
                sub: true,
                set_flags: false,
                rd: BUDGET,
                rn: BUDGET,
                operand: Operand::Immediate(value),
            })) if value == amount as u64 => Ok(()),
            _ => Err(Reason::Charge),
        }
    }

    /// 課金の直後の、残りが負なら分岐する命令
    fn test_budget(&self, index: usize, charge: usize, state: State) -> Checked<(State, State)> {
        match self.words[index] {
            // 次の語に飛ぶと、足りるときも足りないときも同じ所に進む。合流で断るが、理由が分かるようにここで断る
            Word::Insn(Insn::TestBranch {
                nonzero: true,
                rt: BUDGET,
                bit: 63,
                offset: 8..,
            }) => {
                let exhausted = State {
                    exhausted: Some(charge),
                    ..state
                };
                Ok((state, exhausted))
            }
            _ => Err(Reason::BudgetTest),
        }
    }

    fn goes_back(&self, index: usize, insn: &Insn) -> bool {
        match insn {
            Insn::Branch { offset, .. }
            | Insn::BranchIf { offset, .. }
            | Insn::CompareBranch { offset, .. }
            | Insn::TestBranch { offset, .. } => *offset == -4 * index as i64,
            _ => false,
        }
    }

    /// 先頭へは、割り込みのワードが 0 のときだけ戻る。
    fn go_back(&self, insn: &Insn, state: State) -> Checked<(State, State)> {
        let Insn::CompareBranch {
            sf: false,
            nonzero: false,
            rt,
            ..
        } = *insn
        else {
            return Err(Reason::Interrupt);
        };
        if state.value(rt)? != Value::Interrupt {
            return Err(Reason::Interrupt);
        }
        let mut through = state;
        through.write(rt, Value::Interrupted)?;
        Ok((through, state))
    }

    fn leave(state: &State, stub: Stub) -> Checked {
        let argument = state.value(ARGUMENT)?;
        let passes_a_pc = matches!(argument, Value::Guest(_));
        let correct = match stub {
            // 他の理由はホストの番地を渡すため、専用の共通コードが入れる
            Stub::Exit => {
                let reason = Value::Guest(Some(ExitReason::Syscall as u64));
                passes_a_pc && state.value(REASON)? == reason
            }
            Stub::Dispatch => passes_a_pc,
            Stub::LoopInterrupt => {
                argument == Value::Code(0) && state.scratch.contains(&Value::Interrupted)
            }
            // 足りないと分かった所からだけ届く
            Stub::Budget => return Err(Reason::BudgetExit),
            Stub::Miss | Stub::Step | Stub::Unlinked => false,
        };
        correct.then_some(()).ok_or(Reason::StubArgument)
    }

    /// 分岐しない命令
    fn compute(&self, index: usize, insn: &Insn, state: &mut State) -> Checked {
        match *insn {
            Insn::Data(data) => self.data(data, state),
            Insn::Address {
                rd: ARGUMENT,
                page: false,
                offset,
            } => {
                let target = index as i64 + offset / 4;
                let inside = (0..self.words.len() as i64).contains(&target);
                if offset % 4 != 0 || !inside {
                    return Err(Reason::Target);
                }
                state.write(ARGUMENT, Value::Code(target as usize))
            }
            Insn::ReadSystem {
                rt,
                value: SystemValue::Register(SystemRegister::Flags),
            } => state.write(rt, Value::Guest(None)),
            Insn::WriteSystem {
                rt,
                register: SystemRegister::Flags,
            } => state.guest(rt).map(|_| ()),
            Insn::Access(access) => Self::access(access, state),
            _ => Err(Reason::Undecodable),
        }
    }

    fn access(access: Access, state: &mut State) -> Checked {
        let Access {
            op,
            size,
            data: DataRegisters::General(rt),
            address: AddressMode::Offset { base, offset },
            aligned: false,
        } = access
        else {
            return Err(Reason::Access);
        };
        if base == STATE && size == 3 {
            // ホストのレジスタにある物の欄は、機械語が動く間は古い
            let mut slots = (0..=30).map(Reg::X).chain([Reg::Sp]);
            let is = |field: i32| offset == i64::from(field);
            let guest = is(state::THREAD_POINTER)
                || slots.any(|reg| !home(reg) && state::register(reg).is_some_and(is));
            return match op {
                AccessOp::Store if guest => state.guest(rt).map(|_| ()),
                AccessOp::Load if guest => state.write(rt, Value::Guest(None)),
                AccessOp::Load if is(state::COUNTER) => state.write(rt, Value::Counter),
                AccessOp::Load if is(state::INTERRUPT_WORD) => {
                    state.write(rt, Value::InterruptPointer)
                }
                _ => Err(Reason::Access),
            };
        }
        let word = op == AccessOp::Load && size == 2 && offset == 0;
        // 基準は SP のこともある
        if word && base != STATE && state.value(base)? == Value::InterruptPointer {
            return state.write(rt, Value::Interrupt);
        }
        Err(Reason::Access)
    }

    fn data(&self, data: Data, state: &mut State) -> Checked {
        // 残りに触る物は、払い戻しと、CNTVCT_EL0 の計算だけ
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
            let whole = Operand::Shifted {
                rm: BUDGET,
                shift: Shift::Left,
                amount: 0,
            };
            if sub && operand == whole {
                if state.value(rn)? != Value::Counter {
                    return Err(Reason::HostValue);
                }
                return state.write(rd, Value::Guest(None));
            }
        }
        let used = registers_of(&data);
        for reg in used.read.into_iter().flatten() {
            state.guest(reg)?;
        }
        let known = match data {
            Data::Move { value, .. } => Some(value),
            Data::MoveKeep {
                sf: true,
                rd,
                value,
                shift,
            } => state.guest(rd)?.map(|old| {
                let mask = 0xffff << shift;
                old & !mask | u64::from(value) << shift
            }),
            _ => None,
        };
        match used.written {
            Some(rd) => state.write(rd, Value::Guest(known)),
            None => Ok(()),
        }
    }

    /// 飛ばした命令の分を戻す。合計は課金より少なく、先頭を通るたびに 1 以上減る
    fn refund(&self, amount: u64, state: &mut State) -> Checked {
        let total = state.refunded as u64 + amount;
        if self.translation.metered || amount == 0 || total >= self.translation.insns as u64 {
            return Err(Reason::Refund);
        }
        state.refunded = total as usize;
        Ok(())
    }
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
