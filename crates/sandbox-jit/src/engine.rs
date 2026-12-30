//! 実行ループ。`kw_run` の代わりに、変換したブロックと kwemu を切り替えながらゲストを動かす。
//!
//! go-linux の `internal/translate/cpu.go` を手本にした (`LICENSE-go-linux`)。
//!
//! # 古いコードを動かさない仕組み
//!
//! 機械語は、連結とジャンプキャッシュで、ここに戻らずに次のブロックへ進む。進めるのは、内容の版が分かっているページの、
//! その版のブロックだけ ([`crate::versions`])。ページは、次の時に分かっている物になる ([`Engine::look_up`])。
//!
//! 1. ページテーブルをたどり、実行できることを確かめる
//! 2. そのページに「実行した」印を付ける。機械語は、印のあるページに書けない ([`crate::tlb`])
//! 3. 内容を、変換したときの写しと比べる
//!
//! 分かっている間、機械語はその内容を変えられない。他に変わりうるのは次の時で、どれでも、全てのページを「分からない」に
//! 戻し、別のページへの連結を全て外す ([`Engine::doubt`])。同じページの中の連結は、同じ版の中なので残す。
//!
//! | 起きたこと | 見つける所 |
//! | --- | --- |
//! | 全体と範囲のフラッシュ、`kw_set_pgd` (貼り替え、権限の変化、カーネルの書いたコード) | [`Engine::flush`] |
//! | kwemu が、実行したページに書く (別名からも)。範囲の分からない書き込み、IC IVAU | [`crate::lend`] |
//! | kwemu が、どこを実行したか分からない | [`Engine::lose_track`] |
//! | 別のメモリか `kw_cpu` に移った | [`Engine::advance`] |
//!
//! 範囲のフラッシュでも全てを戻すのは、カーネルの書いたコードが、同じページを指す他の番地からも見えるようにするため。
//! 比べ直すのは、1 ページにつき 1 度で済む。
//!
//! 機械語の領域、記録、版のどれかが一杯になったら、ジャンプキャッシュも含めて全て捨てる。版の番号を使い回すのは、
//! このときだけ。
//!
//! カーネルがフラッシュせずに書いたコードは、変換した所なら、フラッシュか IC IVAU まで前のまま動きうる。kwemu でも
//! 決まっておらず (`kw_emu.h`)、JIT の有無で変わりうる。まだ変換していない所は、今のメモリと比べてから動かすため、
//! 書いたとおりに動く ([`Engine::read`])。
//!
//! # 排他モニタ
//!
//! モニタは 1 つだけで、`kw_cpu` の中の kwemu の物を使う ([`crate::contract::MONITOR_ADDRESS`])。レジスタと同じく、
//! 機械語に入る前に読み、出た後に書き戻す。そのため、LDXR から STXR までの間に、どの命令を kwemu に任せても、
//! フォールト、割り込み、命令数の上限で戻っても、タスクを切り替えても、kwemu だけで動かしたときと同じ状態が続く。
//! 例外からの復帰と `kw_set_pgd` でカーネルが閉じたことも、そのまま見える。
//!
//! # 浮動小数点
//!
//! x86_64 では、ゲストの丸めは、入るたびに FPCR から MXCSR に入れる。起きた例外は MXCSR のフラグに残し、出た後に FPSR に足す。
//! Rust と C のコードには、[`crate::x86::stubs::enter`] が、いつも元の MXCSR に戻して返す。FPCR と FPSR に書く
//! 命令では、一度ここに戻る。aarch64 では、[`crate::arm64::stubs::enter`] が、ホストの FPCR と FPSR を同じように入れ替えて戻す。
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
use crate::features::Features;
use crate::guest::{Guest, Words, untag};
use crate::host::translate as host;
use crate::insn::Insn;
use crate::lend::{Extent, stretch, translatable};
use crate::state;
use crate::tlb::{Tlb, target};
use crate::versions::Versions;
use crate::{Flush, Settings, Stats};

/// 全て捨ててから次に捨てるまでに、機械語で動いた命令がこれより少なければ、変換を控える。
///
/// 32 MiB を作るのに約 6 秒かかり、kwemu ならその間に約 3 億命令を動かせる
const WORTHWHILE: u64 = 1 << 26;
/// 控えている間、変換を始める回数に掛ける数
const PATIENCE: u32 = 256;
/// 控えるのをやめるまでに動かす命令の数。kwemu で 10 秒ほど。後で動く普通のプログラムも、それまでは遅い
const CALM: u64 = 1 << 27;

/// 残りが途中で尽きるブロックの、1 命令ごとに引く版を、何回目に作るか。それまでは kwemu で済ませる。
///
/// 尽きるのは `kw_run` 1 回につき 1 度で、残りは [`MAX_INSNS`] より少ない。aarch64 では、作るのに約 15 µs、kwemu で
/// 済ませるのに約 0.5 µs かかり、多くのブロックでは 1、2 度しか起きない
const METERED_FROM: u8 = if cfg!(target_arch = "aarch64") { 33 } else { 1 };

pub struct Engine {
    pub area: CodeArea,
    blocks: Blocks,
    versions: Versions,
    tlb: Tlb,
    /// 何回目の実行から変換するか。1 以上
    translate_from: u32,
    /// 前に全て捨てたときの数
    reset_at: Stats,
    /// 作っては捨てているため、[`PATIENCE`] 倍の回数まで変換しない
    patient: bool,
    /// ゲストで有効な拡張。最初に動かす前に決め、その後は変えない
    pub features: Features,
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
#[expect(clippy::large_enum_variant, reason = "1 つだけ作り、すぐに使う")]
enum Plan {
    /// この番号のブロック
    Block(u32),
    Kwemu(Option<Words>, Extent),
    /// 変換したか、場所を空けるために全て捨てた。探し直す
    Again,
}

/// `pc` のページ
#[derive(Clone, Copy)]
enum Place {
    /// この版の内容だと分かっている
    Known(u16),
    /// 実行できるが、合う版がない。値は線形アドレス
    New(u64),
    /// 今のページテーブルでは実行できないか、揃っていない番地
    Unreadable,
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
        host::detect_processor();
        Ok(Self {
            area: CodeArea::new()?,
            blocks: Blocks::new(limits),
            versions: Versions::new(limits.versions),
            tlb: Tlb::default(),
            translate_from: settings.translate_from.clamp(1, u16::MAX.into()),
            reset_at: Stats::default(),
            patient: false,
            features: Features::NONE,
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
        if self.tlb.enter(self.area.state(), guest) {
            self.doubt();
        }
        loop {
            // 出来事は kwemu に作らせる。どちらの場合も、1 命令も進めずに戻る
            if run.left == 0 || run.interrupted() {
                return self.lend_one(guest, run);
            }
            let index = match self.plan(guest, run) {
                Plan::Block(index) => index,
                Plan::Kwemu(words, extent) => {
                    return self.lend(guest, run, words.as_ref(), extent);
                }
                Plan::Again => continue,
            };
            // SAFETY: 分かっているページのブロックで、他は呼び出し側の条件による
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
                ExitReason::Miss | ExitReason::Step => return self.lend_one(guest, run),
                // 1 つも進まない戻りを繰り返すと、命令数の上限にも割り込みにも届かない。どこであっても、必ず進める
                _ if ran == 0 => return self.lend_one(guest, run),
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

    /// `pc` のページの内容を調べる。[`Place::Unreadable`] でなければ、実行した印を付ける。
    fn look_up(&mut self, guest: &Guest, pc: u64) -> Place {
        if !pc.is_multiple_of(4) {
            return Place::Unreadable;
        }
        let page = pc >> 12;
        let state = self.area.state();
        if let Some(version) = self.versions.known(state, page) {
            return Place::Known(version);
        }
        let Some(linear) = guest.code_page(pc) else {
            return Place::Unreadable;
        };
        if state.epochs[state::epoch_entry(page)] != 0 {
            // 別のページが欄を使い、`page` を忘れていた。`page` の前の版のブロックへは、まだ別のページからつながっている。
            // そこから進むと、これから覚える版のブロックを、同じページの中の連結としてつなぎ、以後は外れない
            self.area.unlink_far();
        }
        let state = self.area.state();
        self.tlb.execute(state, linear);
        match self.versions.recall(state, guest, page, linear) {
            Some(version) => Place::Known(version),
            None => Place::New(linear),
        }
    }

    /// `pc` のページと、`pc` からの命令。
    ///
    /// 分かっているページでも、カーネルは、フラッシュせずに書ける (read(2) など)。kwemu が初めて動かす命令は今のメモリの
    /// 物なので、写しと違えば、ページを調べ直す。写しのまま進むと、前の内容を変換し、ゲストのストアも見落とす。
    fn read(&mut self, guest: &Guest, pc: u64) -> (Place, Option<Words>) {
        let place = self.look_up(guest, pc);
        let Place::Known(version) = place else {
            return (place, guest.code(pc));
        };
        if self.versions.is_current(guest, version, pc) {
            return (place, Some(self.versions.words(version, pc)));
        }
        self.doubt();
        // 調べ直した版は、今の内容と同じ
        (self.look_up(guest, pc), guest.code(pc))
    }

    /// どのページの内容も、変わったかもしれない。確かめ直すまで、機械語はどのページにも進まない。
    fn doubt(&mut self) {
        // 分かっているページがなければ、別のページへの連結もない
        if self.versions.knows_any() {
            self.versions.forget(self.area.state());
            self.area.unlink_far();
        }
    }

    /// `run.pc` の 1 命令を、kwemu に任せる。
    fn lend_one(&mut self, guest: &Guest, run: &mut Run) -> Next {
        let (_, words) = self.read(guest, run.pc);
        self.lend(guest, run, words.as_ref(), Extent::One)
    }

    /// kwemu に、`run.pc` からの `words` を、多くて `extent` まで任せる。
    ///
    /// 今のページテーブルでは読めなければ、`words` は None にする。kwemu がフォールトなどにするが、フラッシュの前なら、
    /// 前の項目で動かし続けられるため、まとめて任せる。進めたかどうかは、[`Engine::returned`] で見る。
    fn lend(
        &mut self,
        guest: &Guest,
        run: &mut Run,
        words: Option<&Words>,
        extent: Extent,
    ) -> Next {
        run.filled = false;
        self.store(guest, run);
        run.blind = words.is_none();
        run.lent = match words {
            None => MAX_INSNS as u64,
            Some(words) => {
                let reaches_code = |target| self.tlb.reaches_code(guest, target);
                let registers = guest.registers();
                let words = words.as_slice();
                let stretch = stretch(
                    run.pc,
                    words,
                    self.features,
                    extent,
                    &registers,
                    reaches_code,
                );
                if stretch.changes_code {
                    // kwemu が動く間はここに戻らないため、先に戻しておく
                    self.doubt();
                }
                stretch.count
            }
        };
        run.lent = run.lent.min(run.left);
        guest.set_cpu(BUDGET, run.lent);
        Next::Kwemu
    }

    /// `run.pc` の読み書きのために、TLB を補充する。kwemu に任せるなら false
    fn fill(&mut self, guest: &Guest, run: &Run) -> bool {
        let (_, Some(words)) = self.read(guest, run.pc) else {
            return false;
        };
        let state = self.area.state();
        let insn = translatable(words.as_slice()[0], self.features);
        let target = insn.and_then(|insn| target(&state.registers, run.pc, &insn));
        target.is_some_and(|target| self.tlb.fill(state, guest, target))
    }

    /// kwemu のフラッシュの後に呼ぶ。
    pub fn flush(&mut self, flush: Flush) {
        self.tlb.flush(self.area.state(), flush);
        self.doubt();
    }

    /// kwemu が、知らない所を実行したか、これから実行する。そこで何を書いたかも分からない。[`Engine::advance`] を
    /// 通さずに kwemu を動かす前にも呼ぶ。
    pub fn lose_track(&mut self) {
        self.tlb.lose(self.area.state());
        self.doubt();
    }

    fn store(&mut self, guest: &Guest, run: &mut Run) {
        if !run.held {
            return; // pc も含めて、kw_regs の値が最新
        }
        run.held = false;
        let state = self.area.state();
        guest.set_registers(&state.registers);
        guest.set_regs(PC, run.pc);
        guest.set_regs_half(NZCV, host::unpack_flags(state.flags));
        guest.set_regs_half(FPCR, state.fp_control as u32);
        guest.set_regs_half(FPSR, state.fp_status as u32);
        guest.set_regs(THREAD_POINTER, state.thread_pointer);
        guest.set_cpu(MONITOR_ADDRESS, state.monitor_address);
        guest.set_monitor_size(state.monitor_size as u32);
    }

    fn load(&mut self, guest: &Guest, run: &mut Run) {
        if run.held {
            return;
        }
        run.held = true;
        let state = self.area.state();
        state.registers = guest.registers();
        state.flags = host::pack_flags(guest.regs_half(NZCV));
        state.fp_control = guest.regs_half(FPCR).into();
        state.fp_status = guest.regs_half(FPSR).into();
        state.thread_pointer = guest.regs(THREAD_POINTER);
        // 前に戻った後に、カーネルか kwemu が変えているかもしれない
        state.monitor_address = guest.cpu(MONITOR_ADDRESS);
        state.monitor_size = guest.monitor_size().into();
    }

    fn plan(&mut self, guest: &Guest, run: &Run) -> Plan {
        let place = self.look_up(guest, run.pc);
        if let Place::Known(version) = place
            && let Some(index) = self.blocks.find(run.pc, version)
        {
            let block = *self.blocks.get(index);
            if let Code::Whole { .. } = block.code {
                self.area.state().cache_jump(run.pc, block.address);
            }
            return self.choose(guest, index, version, run);
        }
        let (place, words) = self.read(guest, run.pc);
        let Some(words) = words else {
            return Plan::Kwemu(None, Extent::Cold);
        };
        if translatable(words.as_slice()[0], self.features).is_none() {
            return Plan::Kwemu(Some(words), Extent::Untranslated);
        }
        if self.blocks.count(run.pc) < self.threshold(run) {
            return Plan::Kwemu(Some(words), Extent::Cold);
        }
        let version = match place {
            Place::Known(version) => Some(version),
            Place::New(linear) => {
                let (state, page) = (self.area.state(), run.pc >> 12);
                self.versions.create(state, guest, page, linear)
            }
            Place::Unreadable => unreachable!("命令を読めた"),
        };
        match version {
            Some(version) => self.translate(words.as_slice(), version, run),
            None => self.reset(run),
        }
    }

    /// 残りが足りれば `index` のブロックを、途中で尽きるなら、1 命令ごとに引く版を選ぶ。
    fn choose(&mut self, guest: &Guest, index: u32, version: u16, run: &Run) -> Plan {
        let Block { code, insns, .. } = *self.blocks.get(index);
        match code {
            Code::Whole { .. } if u64::from(insns) <= run.left => return Plan::Block(index),
            Code::Whole {
                metered: Metered::Made(metered),
            } => return Plan::Block(metered),
            Code::Whole {
                metered: Metered::Unmade(times),
            } if times + 1 < METERED_FROM && self.translate_from > 1 => {
                self.blocks.set_metered(index, Metered::Unmade(times + 1));
            }
            Code::Whole {
                metered: Metered::Unmade(_),
            } => {
                let words = self.versions.words(version, run.pc);
                return self.translate_metered(index, &words.as_slice()[..insns.into()], run);
            }
            Code::Whole {
                metered: Metered::Refused,
            }
            | Code::Refused => {}
            Code::Metered => unreachable!("番地では引けない"),
        }
        Plan::Kwemu(self.read(guest, run.pc).1, Extent::Cold)
    }

    /// `run.pc` から始まるブロックを変換して置く。先頭の命令は、変換できること。`words` は `version` の内容。
    fn translate(&mut self, words: &[u32], version: u16, run: &Run) -> Plan {
        let mut insns = Vec::with_capacity(MAX_INSNS);
        for word in words {
            let Some(insn) = translatable(*word, self.features) else {
                break;
            };
            insns.push(insn);
            if insn.ends_block() {
                break;
            }
        }
        let translation = self.make(run.pc, &insns, false);
        if !self.blocks.has_room(translation.sites.len()) {
            return self.reset(run);
        }
        let next = self.area.next();
        let (address, code) = match self.area.place(run.pc, &translation, false) {
            Ok(placed) => (
                placed.code,
                Code::Whole {
                    metered: Metered::Unmade(0),
                },
            ),
            Err(Unplaced::Full) => return self.reset(run),
            Err(Unplaced::Refused(_)) => {
                run.count(|stats| stats.refused += 1);
                (next, Code::Refused)
            }
        };
        self.versions.cover(version, run.pc, translation.insns);
        self.blocks
            .insert(run.pc, version, address, code, &translation);
        // 今度は見つかる
        Plan::Again
    }

    /// 今、何回目の実行から変換するか
    fn threshold(&mut self, run: &Run) -> u32 {
        let now = run.stats.get();
        // 数は、カーネルのメモリが壊れていると一周しうる
        let total = |stats: Stats| stats.translated.wrapping_add(stats.kwemu);
        let since = total(now).wrapping_sub(total(self.reset_at));
        self.patient &= since < CALM;
        if self.patient {
            self.translate_from.saturating_mul(PATIENCE)
        } else {
            self.translate_from
        }
    }

    /// `whole` のブロックの、1 命令ごとに引く版を作る。`words` は、そのブロックの命令。
    fn translate_metered(&mut self, whole: u32, words: &[u32], run: &Run) -> Plan {
        let insns: Vec<_> = words
            .iter()
            .map_while(|word| translatable(*word, self.features))
            .collect();
        let translation = self.make(run.pc, &insns, true);
        if !self.blocks.has_room(translation.sites.len()) {
            return self.reset(run);
        }
        match self.area.place(run.pc, &translation, true) {
            Ok(placed) => {
                let index = self.blocks.insert_metered(whole, placed.code, &translation);
                return Plan::Block(index);
            }
            Err(Unplaced::Full) => return self.reset(run),
            Err(Unplaced::Refused(_)) => {
                run.count(|stats| stats.refused += 1);
                self.blocks.set_metered(whole, Metered::Refused);
            }
        }
        Plan::Again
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
    fn reset(&mut self, run: &Run) -> Plan {
        let now = run.stats.get();
        // 機械語が動いた分より、作る手間の方が大きかった。1 回目から変換する設定 (テスト用) では、いつも変換する
        self.patient = now.translated.wrapping_sub(self.reset_at.translated) < WORTHWHILE
            && self.translate_from > 1;
        self.reset_at = now;
        if self.patient {
            self.blocks.forget_counts();
        }
        self.versions.clear(self.area.state());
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
        let given = run.left.min(i64::MAX as u64);
        let icount = guest.cpu(ICOUNT);
        // 別のタスクが動いた後かもしれないため、番地の入る欄は毎回置く
        let state = self.area.state();
        state.interrupt_word = run.interrupt_word as u64;
        state.vector_registers = guest.vectors();
        state.counter = icount.wrapping_add(given);
        host::set_rounding(state);
        // SAFETY: この番号のブロックは、置いてから捨てていない。ジャンプキャッシュと連結も、捨てるときに同時に空にする。
        // TLB は、このゲストのメモリの物だけを持つ (Tlb::enter)。番地の入る欄は、上で置いた
        let rest = unsafe { self.area.run(self.blocks.get(index).address, given as i64) };
        let (reason, pc, unused) = self.exit();
        // FPSR に書いた後なら、それより前に起きた分は残さない
        if reason != ExitReason::Status {
            host::collect_float_flags(self.area.state());
        }
        let rest = u64::try_from(rest + unused).ok();
        let ran = rest.and_then(|rest| given.checked_sub(rest));
        let ran = ran.expect("機械語が、課金より多く戻した");
        run.pc = pc;
        run.left -= ran;
        guest.set_cpu(ICOUNT, icount.wrapping_add(ran));
        let linked = self.area.linked();
        run.count(|stats| {
            stats.translated += ran;
            stats.entered += 1;
            stats.linked = linked;
        });
        (reason, ran)
    }

    /// 機械語から戻った理由と、次の pc、課金したのに終えていない命令の数
    fn exit(&mut self) -> (ExitReason, u64, i64) {
        let state = self.area.state();
        let (reason, at) = (state.exit_reason, state.exit_pc);
        let reason = ExitReason::from_value(reason).expect("機械語が、知らない理由で戻った");
        match reason {
            ExitReason::Interrupt
            | ExitReason::Lookup
            | ExitReason::Syscall
            | ExitReason::Control
            | ExitReason::Status => {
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
