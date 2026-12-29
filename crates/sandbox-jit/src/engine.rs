//! 実行ループ。`kw_run` の代わりに、変換したブロックと kwemu を切り替えながらゲストを動かす。
//!
//! go-linux の `internal/translate/cpu.go` を手本にした (`LICENSE-go-linux`)。
//!
//! # 古いコードを動かさない仕組み
//!
//! 機械語に入る前に、毎回ページテーブルをたどり、今のコードを、変換したときの内容と比べる ([`Blocks::find`])。
//! 入った機械語は、自分の先頭へ戻る他は、1 ブロックで必ずここに戻る。連結とジャンプキャッシュを使わないため。
//! 機械語は、実行したページには書けない ([`crate::tlb`])。kwemu もカーネルもその間は動かないので、動いている間に、
//! そのブロックのコードは変わらない。kwemu の覚えたコードが古くなることもない。
//!
//! そのため、ゲストやカーネルが何を書いても、フラッシュや IC IVAU を忘れても、古い機械語は動かない。フラッシュでは、
//! TLB だけを無効にする。カーネルがフラッシュせずに書いた場合だけは、kwemu より早く新しいコードが見えることがある。
//! いつ見えるかは決まっていない (`kw_emu.h`)。
//!
//! 照合を省く、連結と版による再利用は #55 で足す。そのときは、連結で進む先のページにも、入る前に印を付けておく必要が
//! ある ([`Tlb::execute`])。
//!
//! # 出来事
//!
//! SVC の他の出来事 (命令数の上限、割り込み、フォールトなど) は、どれも kwemu に作らせる。命令数の上限と割り込みでは、
//! その状態で kwemu を呼べば、すぐに戻る。

use std::cell::Cell;
use std::io;

use crate::block::{ExitReason, MAX_INSNS, Translation};
use crate::blocks::{Block, Blocks, Code, Limits, Metered};
use crate::code::{CodeArea, Unplaced};
use crate::contract::*;
use crate::decode::decode;
use crate::features::Features;
use crate::guest::{Guest, untag};
use crate::insn::Insn;
use crate::tlb::{Tlb, target};
use crate::x86::translate as host;
use crate::{Flush, Settings, Stats};

/// CRC32 も LSE も解読せず、kwemu に任せる。有効でない拡張の命令は `KW_EV_ILLEGAL` になるため、有効と仮定しては
/// ならない。有効な拡張は、kwemu にゲストの ID_AA64ISAR0_EL1 と ID_AA64ISAR1_EL1 を読ませれば分かるが、まだ読んで
/// いない (#56 で足す)
const FEATURES: Features = Features::NONE;

pub struct Engine {
    pub area: CodeArea,
    blocks: Blocks,
    tlb: Tlb,
    /// 何回目の実行から変換するか。1 以上
    translate_from: u32,
    /// 変換した結果を、検証器に渡す前に壊す
    #[cfg(test)]
    pub(crate) sabotage: Option<fn(&mut Translation)>,
}

/// `kw_run` 1 回分の状態。kwemu が trap すると、そのまま捨てられるため、解放の要る物は持たない
#[derive(Clone, Copy)]
pub struct Run<'a> {
    stats: &'a Cell<Stats>,
    interrupt_word: *const u32,
    /// 残りの命令数。`kw_cpu` の `budget` には、kwemu に任せた分だけを書く
    left: u64,
    /// kwemu に任せた命令数
    lent: u64,
    pc: u64,
    /// レジスタの最新の値が、`kw_regs` ではなく [`crate::state::State`] にある
    held: bool,
    /// 直前に機械語が TLB で外れ、補充してから、まだ 1 命令も進んでいない
    filled: bool,
    /// kwemu に、どのページか分からない所を任せた
    blind: bool,
}

/// 次にすること
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    /// 元の `kw_run` を呼び、[`Engine::returned`] に渡す
    Kwemu,
    /// カーネルに戻る
    Event(u32),
}

/// 次に動かす物
enum Plan {
    /// この番号のブロック
    Block(u32),
    /// kwemu で、この数の命令
    Kwemu(u64),
    /// 場所を空けるために全て捨てた。探し直す
    Again,
}

fn decoded(word: u32) -> Option<Insn> {
    decode(word, FEATURES)
}

fn translatable(word: u32) -> Option<Insn> {
    decoded(word).filter(host::supports)
}

/// kwemu に続けて任せる命令の数。次に変換した物を動かせる所で終わらせる。
///
/// 分岐の後か、変換できる命令の前まで。`cold` は、変換できる命令も、まだ任せる。kwemu は何命令でも正しく動かすため、
/// 途中でコードが書き換わっても、数が違うだけで結果は変わらない。
fn stretch(words: &[u32], cold: bool) -> u64 {
    for (index, word) in words.iter().enumerate() {
        let insn = decoded(*word);
        if !cold && index > 0 && insn.as_ref().is_some_and(host::supports) {
            return index as u64;
        }
        let branches = matches!(
            insn,
            Some(
                Insn::Branch { .. }
                    | Insn::BranchIf { .. }
                    | Insn::CompareBranch { .. }
                    | Insn::TestBranch { .. }
                    | Insn::BranchRegister { .. }
                    | Insn::Syscall
            )
        );
        if branches {
            return index as u64 + 1;
        }
    }
    words.len() as u64
}

impl<'a> Run<'a> {
    /// `kw_run` を始める。引数か `kw_cpu` がおかしければ None。その呼び出しは、全て kwemu に任せる。
    pub fn begin(guest: &Guest, stats: &'a Cell<Stats>) -> Option<Self> {
        if !guest.is_valid() {
            return None;
        }
        Some(Self {
            stats,
            interrupt_word: guest.interrupt_word()?,
            left: guest.cpu(BUDGET),
            lent: 0,
            pc: untag(guest.regs(PC)),
            held: false,
            filled: false,
            blind: false,
        })
    }

    fn interrupted(&self) -> bool {
        // SAFETY: Guest が範囲を確かめた。線形メモリは縮まない
        unsafe { self.interrupt_word.read_volatile() != 0 }
    }

    fn count(&self, add: impl FnOnce(&mut Stats)) {
        let mut stats = self.stats.get();
        add(&mut stats);
        self.stats.set(stats);
    }
}

impl Engine {
    pub fn new(settings: Settings, limits: Limits) -> io::Result<Self> {
        Ok(Self {
            area: CodeArea::new()?,
            blocks: Blocks::new(limits),
            tlb: Tlb::default(),
            translate_from: settings.translate_from.clamp(1, u16::MAX.into()),
            #[cfg(test)]
            sabotage: None,
        })
    }

    /// kwemu かカーネルの番になるまで進める。戻った後、呼び出し側は借用を手放してから次へ進む。
    ///
    /// # Safety
    ///
    /// `guest` のメモリは、[`Guest::new`] の条件を満たすこと。`run` は、同じ `guest` の [`Run::begin`] で始めた物で
    /// あること。
    pub unsafe fn advance(&mut self, guest: &Guest, run: &mut Run) -> Next {
        self.tlb.enter(self.area.state(), guest);
        loop {
            // 出来事は kwemu に作らせる。どちらの場合も、1 命令も進めずに戻る
            if run.left == 0 || run.interrupted() {
                return self.lend(guest, run, 1);
            }
            let index = match self.plan(guest, run) {
                Plan::Block(index) => index,
                Plan::Kwemu(count) => return self.lend(guest, run, count),
                Plan::Again => continue,
            };
            // SAFETY: 今のコードと照合したブロックで、他は呼び出し側の条件による
            let (reason, ran) = unsafe { self.execute(guest, run, index) };
            let stuck = ran == 0 && run.filled;
            run.filled = false;
            match reason {
                ExitReason::Syscall => {
                    self.store(guest, run);
                    guest.set_cpu(BUDGET, run.left);
                    return Next::Event(guest.set_event(KIND_SYSCALL));
                }
                // 補充しても進まなければ、場所によらず kwemu で進める
                ExitReason::Miss if !stuck && self.fill(guest, run) => run.filled = true,
                // その 1 命令は、機械語では終えられない
                ExitReason::Miss | ExitReason::Step => return self.lend(guest, run, 1),
                // 1 つも進まない戻りを繰り返すと、命令数の上限にも割り込みにも届かない。どこであっても、必ず進める
                _ if ran == 0 => return self.lend(guest, run, 1),
                _ => {}
            }
        }
    }

    /// kwemu から戻った。カーネルに戻るなら、その出来事を返す。
    pub fn returned(&mut self, guest: &Guest, run: &mut Run, kind: u32) -> Option<u32> {
        // ゲストが kw_cpu を書き換えられる状態だと、増えていることもある。そのときは、進まなかったことにする
        let retired = run.lent.saturating_sub(guest.cpu(BUDGET));
        run.left -= retired;
        if run.blind && retired > 0 {
            self.lose_track();
        }
        // budget が偽なら、合計は溢れうる
        run.count(|stats| stats.kwemu = stats.kwemu.wrapping_add(retired));
        if kind == KIND_BUDGET && run.left > 0 {
            run.pc = untag(guest.regs(PC));
            return None;
        }
        guest.set_cpu(BUDGET, run.left);
        Some(kind)
    }

    /// kwemu に、多くて `count` 命令を任せる。`run.pc` のページから出ない数にすること。出ると、印のないページを kwemu が
    /// 実行する。
    ///
    /// 例外は、今のページテーブルでは読めない所。kwemu が進めたかどうかを、[`Engine::returned`] で見る。
    fn lend(&mut self, guest: &Guest, run: &mut Run, count: u64) -> Next {
        run.filled = false;
        self.store(guest, run);
        let page = guest.code_page(run.pc);
        run.blind = page.is_none();
        if let Some(page) = page {
            self.tlb.execute(self.area.state(), page);
        }
        run.lent = count.min(run.left);
        guest.set_cpu(BUDGET, run.lent);
        Next::Kwemu
    }

    /// `run.pc` の読み書きのために、TLB を補充する。kwemu に任せるなら false
    fn fill(&mut self, guest: &Guest, run: &Run) -> bool {
        let Some(words) = guest.code(run.pc) else {
            return false;
        };
        let state = self.area.state();
        let insn = translatable(words.as_slice()[0]);
        let target = insn.and_then(|insn| target(state, run.pc, &insn));
        target.is_some_and(|target| self.tlb.fill(state, guest, target))
    }

    /// kwemu のフラッシュの後に呼ぶ。
    pub fn flush(&mut self, flush: Flush) {
        self.tlb.flush(self.area.state(), flush);
    }

    /// 印のないページを kwemu が実行したか、これから実行する。[`Engine::advance`] を通さずに kwemu を動かす前にも呼ぶ。
    pub fn lose_track(&mut self) {
        self.tlb.lose(self.area.state());
    }

    fn store(&mut self, guest: &Guest, run: &mut Run) {
        if !run.held {
            return; // pc も含めて、kw_regs の値が最新
        }
        run.held = false;
        let state = self.area.state();
        guest.set_registers(&state.registers);
        guest.set_regs(PC, run.pc);
        guest.set_nzcv(host::unpack_flags(state.flags));
        guest.set_regs(THREAD_POINTER, state.thread_pointer);
    }

    fn load(&mut self, guest: &Guest, run: &mut Run) {
        if run.held {
            return;
        }
        run.held = true;
        let state = self.area.state();
        state.registers = guest.registers();
        state.flags = host::pack_flags(guest.nzcv());
        state.thread_pointer = guest.regs(THREAD_POINTER);
    }

    fn plan(&mut self, guest: &Guest, run: &Run) -> Plan {
        // 読めなければ、kwemu がフォールトなどにする。フラッシュの前なら、kwemu は前の項目で動かし続けられるため、
        // まとめて任せる
        let Some(words) = guest.code(run.pc) else {
            return Plan::Kwemu(MAX_INSNS as u64);
        };
        let words = words.as_slice();
        if let Some(index) = self.blocks.find(run.pc, words) {
            return self.choose(index, words, run);
        }
        if translatable(words[0]).is_none() {
            return Plan::Kwemu(stretch(words, false));
        }
        if self.blocks.count(run.pc) < self.translate_from {
            return Plan::Kwemu(stretch(words, true));
        }
        self.translate(words, run)
    }

    /// 残りが足りれば `index` のブロックを、途中で尽きるなら、1 命令ごとに引く版を選ぶ。
    fn choose(&mut self, index: u32, words: &[u32], run: &Run) -> Plan {
        let Block { code, insns, .. } = *self.blocks.get(index);
        match code {
            Code::Whole { .. } if u64::from(insns) <= run.left => Plan::Block(index),
            Code::Whole { metered } => match metered {
                Metered::Made(metered) => Plan::Block(metered),
                Metered::Unmade => self.translate_metered(index, &words[..insns.into()], run),
                Metered::Refused => Plan::Kwemu(stretch(words, true)),
            },
            Code::Refused => Plan::Kwemu(stretch(words, true)),
            Code::Metered => unreachable!("番地では引けない"),
        }
    }

    /// `run.pc` から始まるブロックを変換して置く。先頭の命令は、変換できること。
    fn translate(&mut self, words: &[u32], run: &Run) -> Plan {
        let mut insns = Vec::with_capacity(MAX_INSNS);
        for word in words {
            let Some(insn) = translatable(*word) else {
                break;
            };
            insns.push(insn);
            if insn.ends_block() {
                break;
            }
        }
        let translation = self.make(run.pc, &insns, false);
        if !self
            .blocks
            .has_room(translation.insns, translation.sites.len())
        {
            return self.reset();
        }
        let next = self.area.next();
        let (address, code) = match self.area.place(run.pc, &translation, false) {
            Ok(placed) => (
                placed.code,
                Code::Whole {
                    metered: Metered::Unmade,
                },
            ),
            Err(Unplaced::Full) => return self.reset(),
            Err(Unplaced::Refused(_)) => {
                run.count(|stats| stats.refused += 1);
                (next, Code::Refused)
            }
        };
        let index = self
            .blocks
            .insert(run.pc, words, address, code, &translation);
        self.choose(index, words, run)
    }

    /// `whole` のブロックの、1 命令ごとに引く版を作る。`words` は、そのブロックの命令。
    fn translate_metered(&mut self, whole: u32, words: &[u32], run: &Run) -> Plan {
        let insns: Vec<_> = words.iter().map_while(|word| translatable(*word)).collect();
        let translation = self.make(run.pc, &insns, true);
        if !self.blocks.has_room(0, translation.sites.len()) {
            return self.reset();
        }
        match self.area.place(run.pc, &translation, true) {
            Ok(placed) => {
                let index = self.blocks.insert_metered(whole, placed.code, &translation);
                Plan::Block(index)
            }
            Err(Unplaced::Full) => self.reset(),
            Err(Unplaced::Refused(_)) => {
                run.count(|stats| stats.refused += 1);
                self.blocks.set_metered(whole, Metered::Refused);
                Plan::Kwemu(stretch(words, true))
            }
        }
    }

    fn make(&self, pc: u64, insns: &[Insn], metered: bool) -> Translation {
        let translation = host::translate(pc, insns, metered);
        #[cfg(test)]
        if let Some(sabotage) = self.sabotage {
            let mut translation = translation;
            sabotage(&mut translation);
            return translation;
        }
        translation
    }

    /// 全て捨てる。空の領域には、どのブロックも、その 1 命令ごとに引く版と一緒に入るため、やり直しは続かない。
    fn reset(&mut self) -> Plan {
        self.area.clear();
        self.blocks.clear();
        Plan::Again
    }

    /// `index` のブロックを動かす。戻った理由と、終えた命令の数を返す。
    ///
    /// # Safety
    ///
    /// [`Engine::advance`] と同じ。
    unsafe fn execute(&mut self, guest: &Guest, run: &mut Run, index: u32) -> (ExitReason, u64) {
        self.load(guest, run);
        // 今のコードと照合したばかりなので、必ず読める
        if let Some(page) = guest.code_page(run.pc) {
            self.tlb.execute(self.area.state(), page);
        }
        let given = run.left.min(i64::MAX as u64);
        let icount = guest.cpu(ICOUNT);
        // 別のタスクが動いた後かもしれないため、番地の入る欄は毎回置く
        let state = self.area.state();
        state.interrupt_word = run.interrupt_word as u64;
        state.vector_registers = guest.vectors();
        state.counter = icount.wrapping_add(given);
        // SAFETY: この番号のブロックは、置いてから捨てていない。ジャンプキャッシュは空で、連結はしない。
        // TLB は、このゲストのメモリの物だけを持つ (Tlb::enter)。番地の入る欄は、上で置いた
        let rest = unsafe { self.area.run(self.blocks.get(index).address, given as i64) };
        let (reason, pc, unused) = self.exit();
        let rest = u64::try_from(rest + unused).ok();
        let ran = rest.and_then(|rest| given.checked_sub(rest));
        let ran = ran.expect("機械語が、課金より多く戻した");
        run.pc = pc;
        run.left -= ran;
        guest.set_cpu(ICOUNT, icount.wrapping_add(ran));
        run.count(|stats| stats.translated += ran);
        (reason, ran)
    }

    /// 機械語から戻った理由と、次の pc、課金したのに終えていない命令の数
    fn exit(&mut self) -> (ExitReason, u64, i64) {
        let state = self.area.state();
        let (reason, at) = (state.exit_reason, state.exit_pc);
        let reason = ExitReason::from_value(reason).expect("機械語が、知らない理由で戻った");
        match reason {
            ExitReason::Interrupt | ExitReason::Lookup | ExitReason::Syscall => {
                return (reason, at, 0);
            }
            ExitReason::Budget
            | ExitReason::Miss
            | ExitReason::Step
            | ExitReason::LoopInterrupt => {}
        }
        // `at` はホストの番地
        let place = self.blocks.containing(at).and_then(|block| {
            let insn = match (reason, block.code) {
                (ExitReason::LoopInterrupt, _) => return Some((block, None)),
                (ExitReason::Budget, Code::Whole { .. }) => 0,
                _ => self.blocks.site(block, at)?,
            };
            Some((block, Some(insn)))
        });
        let (block, insn) = place.expect("機械語が、知らない所から戻った");
        match insn {
            // 全て終えて、先頭へ戻る所
            None => (reason, block.pc, 0),
            Some(insn) => {
                let unused = match block.code {
                    Code::Metered => 1,
                    _ => i64::from(block.insns) - insn as i64,
                };
                (reason, block.pc.wrapping_add(4 * insn as u64), unused)
            }
        }
    }
}

#[cfg(test)]
mod tests;
