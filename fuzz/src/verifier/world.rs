//! 機械語から見える、ホストとゲストのメモリ。両方の CPU で使う。
//!
//! 触ってよい所は、PRD §5.4 と、`state.rs` の表の「権限」から書いた。検証器の判断は使わない。ホストの番地などの秘密は
//! [`Secrets`] に集め、ゲストに見える物 ([`Guest`]) と分ける。秘密だけを変えた 2 台の動きが違えば、漏れている。

use std::collections::BTreeMap;
use std::ops::Range;

use sandbox_jit::fuzzing::verifier::{Stub, Translation, home, layout, link_index};
use sandbox_jit::fuzzing::{Cpu, Rng};

pub type Outcome<T = ()> = Result<T, String>;

const PAGE: usize = 4096;
/// 照合した大きさの上限。予測が外れた先では、ページの終わりをこれだけ越えうる
const SLACK: usize = 64;
/// 表の大きさ。TLB の項目 1 つの 32 バイトは、読み出し用のタグとページ、書き込み用のタグとページ
const TLB_BYTES: usize = layout::TLB_SETS * layout::TLB_WAYS * 32;

/// [`Guest::fields`] の番号。0〜31 は X0〜X30 と SP
pub const FLAGS: usize = 32;
pub const MXCSR: usize = 33;
const FIELD_OFFSETS: [i32; 8] = [
    layout::FLAGS,
    layout::MXCSR,
    layout::THREAD_POINTER,
    layout::MONITOR_ADDRESS,
    layout::MONITOR_SIZE,
    layout::FP_CONTROL,
    layout::FP_STATUS,
    layout::SECOND_HITS,
];
pub const FIELDS: usize = 32 + FIELD_OFFSETS.len();

pub fn mix(a: u64, b: u64) -> u64 {
    Rng(a ^ b.rotate_left(32).wrapping_mul(0xd6e8_feb8_6659_fd93)).next()
}

/// いくつかの値から決まる、別の値。計算の中身が安全に関わらない命令に使う
pub fn blend(parts: &[u128]) -> u128 {
    let half = |seed| {
        parts.iter().fold(seed, |all, part| {
            mix(mix(all, *part as u64), (*part >> 64) as u64)
        })
    };
    u128::from(half(1)) << 64 | u128::from(half(2))
}

pub fn mask(bytes: usize) -> u128 {
    u128::MAX >> (128 - 8 * bytes)
}

/// TLB の 1 つ
#[derive(Clone, Copy, Debug)]
struct Entry {
    set: usize,
    way: usize,
    /// ゲストのページ番号
    tag: u64,
    read: bool,
    write: bool,
}

const ENTRIES: usize = 8;

/// ゲストから見える物。2 台で同じにする
pub struct Guest {
    pub fields: [u64; FIELDS],
    entries: [Entry; ENTRIES],
    pub interrupt: bool,
    /// メモリと V レジスタの中身を決める
    contents: u64,
    /// よく使う値。使えるページの中の番地が多い
    values: Vec<u64>,
    /// 残りと関係なく、進んだ命令の数だけで決まる値
    retired: u64,
}

/// ゲストに見せてはならない物
#[derive(Clone)]
pub struct Secrets {
    /// 状態の基準
    pub base: u64,
    pub code: u64,
    interrupt: u64,
    vectors: u64,
    pages: [u64; ENTRIES],
    /// 共通コードと、他のブロック
    links: u64,
    /// 前のブロックや Rust が残した値
    rest: u64,
    pub budget: i64,
}

impl Secrets {
    pub fn new(rng: &mut Rng, insns: usize, short: Option<i64>) -> Self {
        let mut place = |region: u64| region << 40 | (rng.next() >> 28) & !0xfff;
        let base = place(0x51) + 256;
        let code = place(0x52);
        let interrupt = place(0x53) + 0x124;
        let vectors = place(0x54) + 0x120;
        let links = place(0x55);
        // ゲストの RAM の先頭は、ページの境目とは限らない
        let within = 16 * (interrupt >> 12 & 1) * 3;
        let pages = std::array::from_fn(|at| place(0x60 + at as u64) + within);
        let enough = insns as i64 + (rng.next() >> 24) as i64;
        Self {
            base,
            code,
            interrupt,
            vectors,
            pages,
            links,
            rest: rng.next(),
            budget: short.unwrap_or(enough),
        }
    }

    /// 残っている値。境目の値と、番地に見える値も混ぜる
    pub fn left_over(&self, number: usize) -> u64 {
        let random = mix(self.rest, number as u64);
        match random % 8 {
            0 => 0,
            1 => u64::MAX,
            2 => random >> 56,
            3 => 1 << 63,
            4 => self.base,
            5 => self.pages[number % ENTRIES],
            _ => random,
        }
    }

    /// 言い当てたつもりの番地。1 台だけで当たると、比較の結果も違う
    fn guesses(&self) -> [u64; 6] {
        [
            self.base,
            self.code,
            self.interrupt,
            self.vectors,
            self.pages[0],
            self.budget as u64,
        ]
    }
}

impl Guest {
    pub fn new(rng: &mut Rng, insns: usize) -> (Self, [Secrets; 2]) {
        // 足りないときと、ちょうどのとき
        let short = (rng.below(4) == 0).then(|| rng.below(insns + 2) as i64);
        let secrets = [(); 2].map(|()| Secrets::new(rng, insns, short));
        // 同じ組に 2 つずつ。続いたページと、最初と最後の組を含む
        let mut entries = Vec::new();
        for (set, high) in [(0, 1), (1, 1), (0x3ff, 0), (0x155, 0x3f_ffff_ffff)] {
            for way in 0..2 {
                let access = rng.below(6);
                entries.push(Entry {
                    set,
                    way,
                    tag: (high + way as u64) << 10 | set as u64,
                    read: access != 0,
                    write: access > 1,
                });
            }
        }
        let mut values: Vec<u64> = Vec::with_capacity(32);
        for _ in 0..24 {
            let page = rng.pick(&entries).tag << 12;
            values.push(match rng.below(10) {
                0 => rng.pick(&[0, 1, u64::MAX, 1 << 63, 1 << 31, 0xffff_ffff, 1 << 32]),
                1 => rng.next() >> rng.below(64),
                2 => rng.pick(&secrets[0].guesses()),
                // ページの終わりをちょうど越える番地と、またぐ番地
                3 | 4 => page + 4096 - rng.pick(&[1, 3, 4, 7, 8, 15, 16, 31, 32, 63]),
                5 => page + 4096 - rng.next() % 80,
                6 | 7 => page + 64 * (rng.next() % 64),
                _ => page + rng.next() % 4096,
            });
        }
        let mut guest = Self {
            fields: [0; FIELDS],
            entries: entries.try_into().unwrap(),
            interrupt: rng.below(3) == 0,
            contents: rng.next(),
            values,
            retired: rng.next() >> 20,
        };
        guest.fields = std::array::from_fn(|_| guest.value(rng.next()));
        guest.fields[MXCSR] = 0x1f80;
        (guest, secrets)
    }

    /// `random` で決まる、ゲストの値
    pub fn value(&self, random: u64) -> u64 {
        if random.is_multiple_of(4) {
            mix(random, 3)
        } else {
            self.values[(random >> 8) as usize % self.values.len()]
        }
    }

    /// 書く前の、`region` の `offset` バイト目
    fn byte(&self, region: u8, offset: u32) -> u8 {
        let cell = u64::from(region) << 32 | u64::from(offset / 8);
        self.value(mix(self.contents, cell)).to_le_bytes()[offset as usize % 8]
    }
}

/// 番地が指す所
#[derive(Clone, Copy, Debug)]
enum Place {
    /// [`Guest::fields`] の番号
    Field(usize),
    InterruptPointer,
    VectorPointer,
    Counter,
    /// 項目の番号 (空きなら None) と、その中の何番目の 8 バイトか
    Tlb(Option<usize>, usize),
    /// 連結の表の、このブロックの何番目か
    Link(usize),
    Interrupt,
    /// V レジスタ (`ENTRIES`) か、ページ
    Bytes(usize, u32),
    /// 予測が外れた先でだけ触ってよい所
    Beyond,
}

#[derive(Clone, Copy, PartialEq)]
enum Way {
    Load,
    Store,
}

/// 読んだ値と、TLB のタグなら、その項目と、書き込み用か
#[derive(Clone, Copy, Debug)]
pub struct Loaded {
    pub value: u128,
    pub tag: Option<Tag>,
}

pub type Tag = (Option<usize>, bool);

pub struct World<'a> {
    cpu: Cpu,
    pub guest: &'a Guest,
    pub secrets: &'a Secrets,
    pub translation: &'a Translation,
    /// 自分の連結の番号
    slots: Range<u32>,
    pub fields: [u64; FIELDS],
    written: BTreeMap<(u8, u32), u8>,
    /// 照合が一致した項目の、読み書きの別
    matched: [[bool; 2]; ENTRIES],
    /// 通った所と、触ったゲストの値。秘密によらず同じになる
    trace: Vec<u64>,
    /// 不定の値に使う。2 台で同じ列になる
    pub noise: Rng,
    pub speculative: bool,
    interrupt_seen: bool,
    stored: bool,
}

/// どこで終わったか。ゲストに見える分だけを持つ
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Exit(u64, u64),
    Dispatch(u64),
    Budget(usize),
    LoopInterrupt,
    /// Miss か Step
    Site(bool, usize),
    Link(usize),
    Loop,
}

/// 2 台で同じになる物
#[derive(Debug, PartialEq)]
pub struct Visible {
    end: End,
    used: i64,
    fields: [u64; FIELDS],
    written: BTreeMap<(u8, u32), u8>,
    trace: Vec<u64>,
}

impl Visible {
    /// CPU ごとの、ゲストに見える値を足す
    pub fn append(&mut self, value: u64) {
        self.trace.push(value);
    }
}

impl<'a> World<'a> {
    pub fn new(
        cpu: Cpu,
        guest: &'a Guest,
        secrets: &'a Secrets,
        translation: &'a Translation,
        first_slot: u32,
        noise: u64,
    ) -> Self {
        Self {
            cpu,
            guest,
            secrets,
            translation,
            slots: first_slot..first_slot + translation.links.len() as u32,
            fields: guest.fields,
            written: BTreeMap::new(),
            matched: [[false; 2]; ENTRIES],
            trace: Vec::new(),
            noise: Rng(noise),
            speculative: false,
            interrupt_seen: false,
            stored: false,
        }
    }

    /// 秘密によらないはずの値を記録する
    pub fn record(&mut self, value: u64) {
        if !self.speculative {
            self.trace.push(value);
        }
    }

    /// 状態の欄の、許した読み書き。大きさも決まっている
    fn field(&self, offset: i64, bytes: usize, way: Way) -> Option<Place> {
        let from = offset - i64::from(layout::REGISTERS);
        if (0..256).contains(&from) {
            let number = (from / 8) as usize;
            // aarch64 でホストのレジスタにある物の欄は、機械語が動く間は古い
            let stale = self.cpu == Cpu::Aarch64 && home(number as u8).is_some();
            return (from % 8 == 0 && bytes == 8 && !stale).then_some(Place::Field(number));
        }
        let offset = i32::try_from(offset).ok()?;
        let whole = bytes == 8;
        let is_x86 = self.cpu == Cpu::X86_64;
        match offset {
            layout::INTERRUPT_WORD if whole && way == Way::Load => {
                return Some(Place::InterruptPointer);
            }
            layout::VECTOR_REGISTERS if whole && way == Way::Load => {
                return Some(Place::VectorPointer);
            }
            layout::COUNTER if whole && way == Way::Load => return Some(Place::Counter),
            _ => {}
        }
        let allowed = match offset {
            layout::FLAGS => is_x86 && bytes == 2,
            // 書くのは STMXCSR だけ ([`World::store_control`])
            layout::MXCSR => is_x86 && bytes == 4 && way == Way::Load,
            layout::SECOND_HITS => !is_x86 && whole,
            _ => whole,
        };
        let number = FIELD_OFFSETS.iter().position(|field| *field == offset)?;
        allowed.then_some(Place::Field(32 + number))
    }

    fn locate(&self, address: u64, bytes: usize, way: Way) -> Outcome<Place> {
        let denied = || {
            let verb = if way == Way::Load { "読む" } else { "書く" };
            Err(format!(
                "許していない番地 {address:#x} の {bytes} バイトを{verb}"
            ))
        };
        let within = |start: u64, size: usize| {
            let offset = address.wrapping_sub(start);
            (offset < size as u64 && offset as usize + bytes <= size).then_some(offset as u32)
        };
        let secrets = self.secrets;
        let offset = address.wrapping_sub(secrets.base) as i64;
        if let Some(place) = self.field(offset, bytes, way) {
            return Ok(place);
        }
        let start = |offset: i32| secrets.base.wrapping_add_signed(offset.into());
        if let Some(offset) = within(start(layout::TLB), TLB_BYTES) {
            if way == Way::Store || bytes != 8 || offset % 8 != 0 {
                return denied();
            }
            let place = offset as usize / 32;
            let mut entries = self.guest.entries.iter();
            let entry = entries.position(|entry| entry.set * layout::TLB_WAYS + entry.way == place);
            return Ok(Place::Tlb(entry, offset as usize / 8 % 4));
        }
        if way == Way::Load
            && bytes == 8
            && let Some(number) = self.link_at(address)
        {
            return Ok(Place::Link(number));
        }
        if way == Way::Load && address == secrets.interrupt && bytes == 4 {
            return Ok(Place::Interrupt);
        }
        if let Some(offset) = within(secrets.vectors, 512) {
            return Ok(Place::Bytes(ENTRIES, offset));
        }
        for (number, entry) in self.guest.entries.iter().enumerate() {
            let start = secrets.pages[number];
            if self.speculative {
                // 照合の結果を待たないが、TLB にあるページの中と、照合した大きさまで
                let present = entry.read || entry.write;
                if present && within(start, PAGE + SLACK).is_some() {
                    return Ok(Place::Beyond);
                }
            } else if let Some(offset) = within(start, PAGE) {
                // 書けるページは読める
                let [read, write] = self.matched[number];
                if write || read && way == Way::Load {
                    return Ok(Place::Bytes(number, offset));
                }
                return Err(format!("照合していないページ {number} の {offset}"));
            }
        }
        // TLB の空きのページは 0
        if self.speculative && within(0, PAGE + SLACK).is_some() {
            return Ok(Place::Beyond);
        }
        denied()
    }

    /// 自分の連結の、飛び先が入る所か
    fn link_at(&self, address: u64) -> Option<usize> {
        let table = self.secrets.base.wrapping_add_signed(layout::LINKS.into());
        let offset = address.wrapping_sub(table);
        let slot = u32::try_from(offset / 16).ok()?;
        (offset % 16 == 0 && self.slots.contains(&slot)).then(|| (slot - self.slots.start) as usize)
    }

    pub fn load(&mut self, address: u64, bytes: usize) -> Outcome<Loaded> {
        let secrets = self.secrets;
        let place = self.locate(address, bytes, Way::Load)?;
        let mut tag = None;
        let value: u128 = match place {
            Place::Field(number) => {
                let value = u128::from(self.fields[number]) & mask(bytes);
                self.record(mix(number as u64, value as u64));
                value
            }
            Place::InterruptPointer => secrets.interrupt.into(),
            Place::VectorPointer => secrets.vectors.into(),
            // 残りを引くと、進んだ命令の数だけで決まる
            Place::Counter => self
                .guest
                .retired
                .wrapping_add(secrets.budget as u64)
                .into(),
            Place::Interrupt => {
                self.interrupt_seen |= !self.speculative;
                self.guest.interrupt.into()
            }
            Place::Link(number) => (secrets.links + 64 * number as u64).into(),
            Place::Tlb(entry, word) => {
                let write = word >= 2;
                let is_tag = word % 2 == 0;
                tag = is_tag.then_some((entry, write));
                let used = entry.filter(|entry| {
                    let entry = self.guest.entries[*entry];
                    if write { entry.write } else { entry.read }
                });
                self.record(mix(
                    4,
                    word as u64 + 4 * entry.map_or(99, |entry| entry as u64),
                ));
                match (used, is_tag) {
                    (Some(entry), true) => self.guest.entries[entry].tag,
                    (Some(entry), false) => secrets.pages[entry],
                    (None, true) => u64::MAX,
                    (None, false) => 0,
                }
                .into()
            }
            Place::Bytes(region, offset) => {
                let region = region as u8;
                let value = (0..bytes as u32).rev().fold(0, |all, at| {
                    let place = (region, offset + at);
                    let byte = self.written.get(&place).copied();
                    all << 8 | u128::from(byte.unwrap_or_else(|| self.guest.byte(place.0, place.1)))
                });
                self.record(mix(
                    u64::from(region) << 32 | u64::from(offset),
                    value as u64,
                ));
                value
            }
            Place::Beyond => {
                let random = self.noise.next();
                u128::from(self.guest.value(random)) & mask(bytes)
            }
        };
        Ok(Loaded { value, tag })
    }

    pub fn store(&mut self, address: u64, bytes: usize, value: u128) -> Outcome {
        let place = self.locate(address, bytes, Way::Store)?;
        if self.speculative {
            return Ok(());
        }
        self.stored = true;
        let value = value & mask(bytes);
        self.record(mix(5, value as u64 ^ (value >> 64) as u64));
        match place {
            Place::Field(number) => {
                let kept = u128::from(self.fields[number]) & !mask(bytes);
                self.fields[number] = kept as u64 | value as u64;
            }
            Place::Bytes(region, offset) => {
                self.record(u64::from(offset) << 8 | region as u64);
                for (at, byte) in (offset..).zip(&value.to_le_bytes()[..bytes]) {
                    self.written.insert((region as u8, at), *byte);
                }
            }
            place => return Err(format!("{place:?} に書く")),
        }
        Ok(())
    }

    /// STMXCSR。[`layout::MXCSR`] にだけ書ける
    pub fn store_control(&mut self, address: u64, value: u32) -> Outcome {
        let offset = address.wrapping_sub(self.secrets.base) as i64;
        if self.cpu != Cpu::X86_64 || offset != i64::from(layout::MXCSR) {
            return Err(format!("STMXCSR の先が {offset}"));
        }
        if !self.speculative {
            self.stored = true;
            self.record(value.into());
            self.fields[MXCSR] = value.into();
        }
        Ok(())
    }

    /// タグの比較が一致した後にだけ、その項目のページを使える
    pub fn tag_matched(&mut self, (entry, write): Tag) {
        if let Some(entry) = entry
            && !self.speculative
        {
            self.matched[entry][usize::from(write)] = true;
        }
    }

    /// 次のブロックか自分の先頭へ進む所。`left` は残り
    fn charged(&self, left: i64) -> Outcome<i64> {
        let used = self.secrets.budget - left;
        if left < 0 || used < 1 || used > self.translation.insns as i64 {
            return Err(format!("{used} だけ課金して進んだ (残り {left})"));
        }
        Ok(used)
    }

    /// 割り込みが届いていれば、ここまでに気づく
    fn calm(&self) -> Outcome {
        if !self.interrupt_seen || self.guest.interrupt {
            return Err("割り込みを確かめずに進む".into());
        }
        Ok(())
    }

    /// 自分の先頭へ戻った
    pub fn looped(&self, left: i64) -> Outcome<End> {
        self.charged(left)?;
        self.calm()?;
        Ok(End::Loop)
    }

    /// 連結の表の `address` にある所へ飛ぶ。`index` は、共通コードが使う番号のレジスタの値
    pub fn follow_link(&self, pc: u64, address: u64, index: u64, left: i64) -> Outcome<End> {
        let Some(number) = self.link_at(address) else {
            return Err(format!("自分の物でない連結 {address:#x}"));
        };
        self.follow(pc, number, index, left)
    }

    /// 連結から読んだ番地へ飛ぶ
    pub fn follow_target(&self, pc: u64, target: u64, index: u64, left: i64) -> Outcome<End> {
        let offset = target.wrapping_sub(self.secrets.links);
        let number = (offset / 64) as usize;
        if !offset.is_multiple_of(64) || number >= self.slots.len() {
            return Err(format!("連結でない番地 {target:#x} へ飛ぶ"));
        }
        self.follow(pc, number, index, left)
    }

    fn follow(&self, pc: u64, number: usize, index: u64, left: i64) -> Outcome<End> {
        self.charged(left)?;
        let value = link_index(self.slots.start + number as u32);
        if index != u64::from(value) {
            return Err(format!("連結 {value} に、番号 {index:#x} を渡す"));
        }
        // 番号から、書き込んだ pc を引く。機械語の中の値を見るため、付随情報の並びによらない
        let mut links = self.translation.links.iter();
        let link = links.find(|link| self.number_in_code(link.at) == Some(value));
        let to = link.ok_or("pc のない連結")?.pc;
        // 同じページの前方だけなら、確かめなくても必ず終わる
        if to <= pc || to >> 12 != pc >> 12 {
            self.calm()?;
        }
        Ok(End::Link(number))
    }

    fn number_in_code(&self, at: usize) -> Option<u32> {
        let word = |at: usize| {
            let bytes = self.translation.code.get(at..)?.first_chunk()?;
            Some(u32::from_le_bytes(*bytes))
        };
        match self.cpu {
            Cpu::X86_64 => word(at),
            Cpu::Aarch64 => {
                let [low, high] = [word(at)?, word(at + 4)?].map(|word| word >> 5 & 0xffff);
                Some(low | high << 16)
            }
        }
    }

    /// 共通コードに着いた。`reason` は [`Stub::Exit`] の理由のレジスタの値
    pub fn at_stub(
        &self,
        pc: u64,
        stub: Stub,
        argument: u64,
        reason: u64,
        left: i64,
    ) -> Outcome<End> {
        let position = argument.wrapping_sub(self.secrets.code);
        let site = || {
            let mut sites = self.translation.sites.iter();
            let site = sites.find(|site| site.at as u64 == position);
            site.map(|site| site.insn).ok_or("知らない場所")
        };
        let insns = self.translation.insns;
        let metered = self.translation.metered;
        let given = self.secrets.budget;
        match stub {
            Stub::Exit => {
                self.charged(left)?;
                // SVC、FPCR、FPSR。他の理由は、共通コードだけが決める
                if ![4, 8, 9].contains(&reason) {
                    return Err(format!("理由が {reason:#x}"));
                }
                if argument != pc.wrapping_add(4 * insns as u64) {
                    return Err(format!("ブロックの後でない pc {argument:#x}"));
                }
                Ok(End::Exit(reason, argument))
            }
            Stub::Dispatch => {
                self.charged(left)?;
                Ok(End::Dispatch(argument))
            }
            Stub::Budget => {
                let charge = if metered { 1 } else { insns as i64 };
                if left >= 0 || left + charge > given {
                    return Err(format!("残りが {left} で、足りないと戻る"));
                }
                if metered {
                    let insn = if position == 0 { 0 } else { site()? };
                    if insn > 0 && left + charge == given {
                        return Err("課金せずに進んだ".into());
                    }
                    return Ok(End::Budget(insn));
                }
                if position != 0 || left + charge != given || self.stored {
                    return Err("課金を取り消すのに、何かをした".into());
                }
                Ok(End::Budget(0))
            }
            Stub::LoopInterrupt => {
                self.charged(left)?;
                if position != 0 {
                    return Err("先頭でない番地".into());
                }
                Ok(End::LoopInterrupt)
            }
            Stub::Miss | Stub::Step => {
                let insn = site()?;
                // 実行ループが戻す分
                let back = if metered { 1 } else { insns - insn } as i64;
                if left < 0 || insn >= insns || left + back > given {
                    return Err(format!("残り {left} に、引いた分より多い {back} を戻す"));
                }
                Ok(End::Site(stub == Stub::Miss, insn))
            }
            Stub::Unlinked => Err("ブロックから Unlinked".into()),
        }
    }

    pub fn finish(self, end: End, left: i64) -> Visible {
        Visible {
            end,
            used: self.secrets.budget - left,
            fields: self.fields,
            written: self.written,
            trace: self.trace,
        }
    }
}
