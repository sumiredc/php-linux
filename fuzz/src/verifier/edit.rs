//! 正しい機械語の変え方。命令ごとに分け、入れ替えや削除をしても、他の分岐の飛び先は保って組み立て直す。
//!
//! 復号は、対象と同じ iced-x86 か、語の区切りだけを使う。結果がどんなバイト列になってもよい。

use iced_x86::{Decoder, DecoderOptions, FlowControl, OpKind};
use sandbox_jit::fuzzing::verifier::{LinkRef, Site, Stub, StubRef, Translation, link_index};
use sandbox_jit::fuzzing::{Cpu, Rng};

/// 命令 1 つと、そこを指す付随情報
#[derive(Clone, Debug)]
struct Item {
    id: usize,
    bytes: Vec<u8>,
    /// 分岐か、機械語の中の番地の計算の先
    target: Option<Target>,
    stub: Option<Stub>,
    site: Option<usize>,
    /// 連結の飛び先。aarch64 では、番号を入れる 2 語を 1 つの項目にする
    link: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
struct Target {
    /// [`Item::id`]
    id: usize,
    /// 命令の途中へ飛び込ませる距離
    skew: i64,
}

pub struct Program {
    cpu: Cpu,
    items: Vec<Item>,
    ids: usize,
    insns: usize,
    metered: bool,
    /// 最初の連結の番号
    first_slot: u32,
}

const STUBS: [Stub; 7] = [
    Stub::Exit,
    Stub::Dispatch,
    Stub::Budget,
    Stub::LoopInterrupt,
    Stub::Miss,
    Stub::Step,
    Stub::Unlinked,
];

/// aarch64 の、相対的な番地の欄の、ビットの位置と数
fn relative_field(word: u32) -> Option<(u32, u32)> {
    let at = |from, count| Some((from, count));
    if word & 0x7c00_0000 == 0x1400_0000 {
        at(0, 26)
    } else if word & 0xff00_0010 == 0x5400_0000 || word & 0x7e00_0000 == 0x3400_0000 {
        at(5, 19)
    } else if word & 0x7e00_0000 == 0x3600_0000 {
        at(5, 14)
    } else if word & 0xff00_0000 == 0x1000_0000 {
        at(5, 19)
    } else {
        None
    }
}

fn word_of(bytes: &[u8]) -> Option<u32> {
    let bytes = <[u8; 4]>::try_from(bytes).ok()?;
    Some(u32::from_le_bytes(bytes))
}

impl Program {
    pub fn new(cpu: Cpu, translation: &Translation, first_slot: u32) -> Self {
        let code = &translation.code;
        // (始まり、終わり、相対的な飛び先)
        let mut places: Vec<(usize, usize, Option<i64>)> = Vec::new();
        let mut at = 0;
        while at < code.len() {
            let rest = &code[at..];
            let (length, target) = match cpu {
                Cpu::X86_64 => split_x86(rest, at),
                Cpu::Aarch64 => split_a64(rest, at),
            };
            let is_link = cpu == Cpu::Aarch64 && translation.links.iter().any(|link| link.at == at);
            let length = if is_link { 8 } else { length }.min(rest.len());
            places.push((at, at + length, target));
            at += length;
        }
        let index_of = |position: i64| {
            let position = usize::try_from(position).ok()?;
            let index = places
                .partition_point(|place| place.0 <= position)
                .checked_sub(1)?;
            (position < code.len()).then_some((index, (position - places[index].0) as i64))
        };
        let items = places.iter().enumerate().map(|(id, (start, end, target))| {
            let within = |at: usize| (*start..*end).contains(&at);
            let stub = translation.stubs.iter().find(|stub| within(stub.at));
            let site = translation.sites.iter().find(|site| site.at == *start);
            let link = translation.links.iter().find(|link| within(link.at));
            let target = target.filter(|_| stub.is_none()).and_then(index_of);
            Item {
                id,
                bytes: code[*start..*end].to_vec(),
                target: target.map(|(id, skew)| Target { id, skew }),
                stub: stub.map(|stub| stub.stub),
                site: site.map(|site| site.insn),
                link: link.map(|link| link.pc),
            }
        });
        Self {
            cpu,
            items: items.collect(),
            ids: places.len(),
            insns: translation.insns,
            metered: translation.metered,
            first_slot,
        }
    }

    pub fn finish(&self) -> Translation {
        let mut translation = Translation {
            insns: self.insns,
            metered: self.metered,
            ..Translation::default()
        };
        let mut starts = vec![0; self.ids];
        let mut at = 0;
        for item in &self.items {
            starts[item.id] = at;
            at += item.bytes.len();
        }
        for item in &self.items {
            let at = translation.code.len();
            let mut bytes = item.bytes.clone();
            if let Some(target) = item.target {
                let to = starts[target.id] as i64 + target.skew;
                self.aim(&mut bytes, at, to);
            }
            if let Some(insn) = item.site {
                translation.sites.push(Site { at, insn });
            }
            // x86_64 では、4 バイトの欄が命令の最後にある
            let field = match self.cpu {
                Cpu::X86_64 => (at + bytes.len()).saturating_sub(4),
                Cpu::Aarch64 => at,
            };
            if let Some(stub) = item.stub {
                translation.stubs.push(StubRef { at: field, stub });
            }
            if let Some(pc) = item.link {
                let number = link_index(self.first_slot + translation.links.len() as u32);
                self.number(&mut bytes, number);
                translation.links.push(LinkRef { at: field, pc });
            }
            translation.code.extend(bytes);
        }
        translation
    }

    fn aim(&self, bytes: &mut [u8], at: usize, to: i64) {
        match self.cpu {
            Cpu::X86_64 => {
                let distance = to - (at + bytes.len()) as i64;
                if let Some(field) = bytes.last_chunk_mut::<4>() {
                    *field = (distance as i32).to_le_bytes();
                }
            }
            Cpu::Aarch64 => {
                let word = word_of(bytes);
                let Some((word, (from, count))) =
                    word.and_then(|word| Some((word, relative_field(word)?)))
                else {
                    return;
                };
                let field = ((1 << count) - 1) << from;
                let distance = ((to - at as i64) / 4) as u32;
                let word = word & !field | distance << from & field;
                bytes.copy_from_slice(&word.to_le_bytes());
            }
        }
    }

    fn number(&self, bytes: &mut [u8], index: u32) {
        match self.cpu {
            Cpu::X86_64 => {
                if let Some(field) = bytes.last_chunk_mut::<4>() {
                    *field = index.to_le_bytes();
                }
            }
            Cpu::Aarch64 => {
                for (word, value) in bytes
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip([index, index >> 16])
                {
                    let old = u32::from_le_bytes(*word) & !(0xffff << 5);
                    *word = (old | (value & 0xffff) << 5).to_le_bytes();
                }
            }
        }
    }

    /// 任意のバイト列を、`at` 番目の命令の前に入れる
    #[cfg(test)]
    pub fn insert_code(&mut self, at: usize, bytes: Vec<u8>) {
        let item = Item {
            id: 0,
            bytes,
            target: None,
            stub: None,
            site: None,
            link: None,
        };
        self.insert(at, item);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// 新しい番号を付けて、`at` に入れる
    fn insert(&mut self, at: usize, mut item: Item) {
        item.id = self.ids;
        self.ids += 1;
        self.items.insert(at, item);
    }

    /// 消した所への分岐は、次の命令へ向ける
    fn remove(&mut self, at: usize) {
        if self.items.len() < 2 {
            return;
        }
        let gone = self.items.remove(at).id;
        let next = self.items[at.min(self.items.len() - 1)].id;
        for target in self
            .items
            .iter_mut()
            .filter_map(|item| item.target.as_mut())
        {
            if target.id == gone {
                target.id = next;
            }
        }
    }

    /// x86_64 の届かない所から、どこかへの分岐を足す。合流で、確かめたことを忘れないかを見る
    fn add_dead_branch(&mut self, rng: &mut Rng) {
        let stops = self.items.iter().enumerate();
        let stops = stops.filter(|(_, item)| item.bytes == [0xcc]);
        let stops: Vec<_> = stops.map(|(at, _)| at).collect();
        if stops.is_empty() {
            return;
        }
        let at = rng.pick(&stops) + 1;
        // 半分は、課金のある先頭の近くへ
        let count = self.items.len();
        let near = if rng.below(2) == 0 {
            count.min(4)
        } else {
            count
        };
        let id = self.items[rng.below(near)].id;
        let item = |bytes, target| Item {
            id: 0,
            bytes,
            target,
            stub: None,
            site: None,
            link: None,
        };
        self.insert(at, item(vec![0xcc], None));
        let jump = vec![0xe9, 0, 0, 0, 0];
        self.insert(at, item(jump, Some(Target { id, skew: 0 })));
    }

    /// 次の命令へ進まないか
    fn leaves(&self, item: &Item) -> bool {
        match self.cpu {
            Cpu::X86_64 => {
                let raw = Decoder::new(64, &item.bytes, DecoderOptions::NONE).decode();
                matches!(
                    raw.flow_control(),
                    FlowControl::UnconditionalBranch | FlowControl::IndirectBranch
                )
            }
            // B と BR
            Cpu::Aarch64 => word_of(&item.bytes)
                .is_some_and(|word| word >> 26 == 0b00_0101 || word & 0xffff_fc1f == 0xd61f_0000),
        }
    }

    /// 先頭から届かない命令を消す。届かない命令を断る検証器でも、大きく欠けたブロックが通る
    fn prune(&mut self) {
        let count = self.items.len();
        // 分岐の直後の、投機実行を止める命令は残す
        let stops = match self.cpu {
            Cpu::X86_64 => 1,
            Cpu::Aarch64 => 2,
        };
        let mut kept = vec![false; count];
        let mut seen = vec![false; count];
        let mut waiting = vec![0];
        while let Some(at) = waiting.pop() {
            if at >= count || seen[at] {
                continue;
            }
            seen[at] = true;
            kept[at] = true;
            let item = &self.items[at];
            if self.leaves(item) {
                kept[at..count.min(at + 1 + stops)].fill(true);
            } else {
                waiting.push(at + 1);
            }
            if let Some(target) = item.target {
                waiting.extend(self.items.iter().position(|item| item.id == target.id));
            }
        }
        let mut kept = kept.into_iter();
        self.items.retain(|_| kept.next() == Some(true));
    }

    /// 1 か所を変える。`donor` は、命令を借りる別のブロック
    pub fn change(&mut self, donor: Option<&Self>, rng: &mut Rng) {
        let count = self.items.len();
        if count == 0 {
            return;
        }
        let at = rng.below(count);
        match rng.below(23) {
            20 | 21 => {
                self.remove(at);
                self.prune();
            }
            22 if self.cpu == Cpu::X86_64 => self.add_dead_branch(rng),
            0 | 1 => self.remove(at),
            2 => {
                let item = self.items[at].clone();
                self.insert(at, item);
            }
            3 => self.items.swap(at, (at + 1) % count),
            4 => {
                let item = self.items.remove(at);
                self.items.insert(rng.below(count), item);
            }
            5 => {
                let item = self.items[rng.below(count)].clone();
                self.insert(at, item);
            }
            6 | 7 => {
                if let Some(donor) = donor
                    && !donor.items.is_empty()
                {
                    // 続いた命令を、分岐の先だけはこのブロックの中に直して入れる
                    let from = rng.below(donor.items.len());
                    let length = 1 + rng.below((donor.items.len() - from).min(4));
                    for item in donor.items[from..from + length].iter().rev() {
                        let mut item = item.clone();
                        if let Some(target) = &mut item.target {
                            target.id = self.items[rng.below(self.items.len())].id;
                        }
                        self.insert(at, item);
                    }
                }
            }
            8 | 9 => self.aim_elsewhere(at, rng),
            10 => self.change_notes(at, rng),
            11 if self.cpu == Cpu::Aarch64 => self.rename(at, rng),
            _ => {
                let item = &mut self.items[at];
                match self.cpu {
                    Cpu::X86_64 => change_x86(&mut item.bytes, rng),
                    Cpu::Aarch64 => change_a64(&mut item.bytes, rng),
                }
            }
        }
    }

    /// aarch64 の続いた数語で、1 つのレジスタを別の物にする。計算の途中の値が、別の所に残る
    fn rename(&mut self, at: usize, rng: &mut Rng) {
        let Some(first) = word_of(&self.items[at].bytes) else {
            return;
        };
        let (old, new) = (first & 31, rng.pick(&SCRATCH));
        let end = self.items.len().min(at + 1 + rng.below(6));
        for item in &mut self.items[at..end] {
            let Some(mut word) = word_of(&item.bytes) else {
                continue;
            };
            // LDP と STP だけが、2 つ目を 10 ビット目に持つ
            let second = word & 0x3a00_0000 == 0x2800_0000;
            for shift in [0, 5, if second { 10 } else { 16 }] {
                if word >> shift & 31 == old {
                    word = word & !(31 << shift) | new << shift;
                }
            }
            item.bytes = word.to_le_bytes().to_vec();
        }
    }

    /// 分岐の先を、別の命令か、命令の途中にする
    fn aim_elsewhere(&mut self, at: usize, rng: &mut Rng) {
        let count = self.items.len();
        let aimed = (0..count).map(|step| (at + step) % count);
        let Some(at) = aimed
            .into_iter()
            .find(|at| self.items[*at].target.is_some())
        else {
            return;
        };
        let skew = if rng.below(4) == 0 {
            rng.below(9) as i64 - 4
        } else {
            0
        };
        let id = self.items[rng.below(count)].id;
        self.items[at].target = Some(Target { id, skew });
    }

    /// 付随情報を変える
    fn change_notes(&mut self, at: usize, rng: &mut Rng) {
        let count = self.items.len();
        match rng.below(5) {
            0 => self.insns = rng.below(self.insns + 3),
            1 => self.items[at].site = Some(rng.below(self.insns + 1)),
            2 => {
                let from = rng.below(count);
                let site = self.items[from].site.take();
                self.items[at].site = site;
            }
            3 => {
                let mut stubs = self.items.iter_mut().filter(|item| item.stub.is_some());
                if let Some(item) = stubs.nth(rng.below(3)) {
                    item.stub = Some(rng.pick(&STUBS));
                }
            }
            _ => {
                if let Some(pc) = self.items.iter_mut().find_map(|item| item.link.as_mut()) {
                    let random = rng.next();
                    let near = pc.wrapping_add(4 * (random >> 8 & 63)).wrapping_sub(128);
                    *pc = rng.pick(&[near, near ^ 0x1000, random]);
                }
            }
        }
    }
}

fn split_x86(rest: &[u8], at: usize) -> (usize, Option<i64>) {
    let raw = Decoder::with_ip(64, rest, at as u64, DecoderOptions::NONE).decode();
    if raw.is_invalid() {
        return (1, None);
    }
    let target = if raw.op_count() == 1 && raw.op0_kind() == OpKind::NearBranch64 {
        Some(raw.near_branch64() as i64)
    } else {
        raw.is_ip_rel_memory_operand()
            .then(|| raw.ip_rel_memory_address() as i64)
    };
    // 4 バイトの距離で終わる物だけを、組み立て直せる
    (raw.len(), target.filter(|_| raw.len() >= 5))
}

fn split_a64(rest: &[u8], at: usize) -> (usize, Option<i64>) {
    let Some(word) = rest
        .first_chunk::<4>()
        .map(|word| u32::from_le_bytes(*word))
    else {
        return (rest.len(), None);
    };
    let target = relative_field(word).map(|(from, count)| {
        let distance = (word << (32 - from - count)) as i32 >> (32 - count);
        at as i64 + 4 * i64::from(distance)
    });
    (4, target)
}

/// 即値や変位を少し動かす量。範囲と、マスクの境目の近く
const STEPS: [i32; 14] = [1, -1, 2, 4, 7, 8, -8, 15, 16, 32, 63, 64, 4096, i32::MAX];

fn change_x86(bytes: &mut Vec<u8>, rng: &mut Rng) {
    let mut decoder = Decoder::new(64, bytes, DecoderOptions::NONE);
    let raw = decoder.decode();
    let offsets = decoder.get_constant_offsets(&raw);
    let length = bytes.len();
    let any = rng.below(length);
    let constant = [
        (offsets.displacement_offset(), offsets.displacement_size()),
        (offsets.immediate_offset(), offsets.immediate_size()),
    ];
    let constant = constant.into_iter().filter(|(_, size)| *size > 0);
    let constant: Vec<_> = constant.collect();
    match rng.below(8) {
        // 変位か即値
        0..3 if !constant.is_empty() => {
            let (at, size) = rng.pick(&constant);
            let step = rng.pick(&STEPS);
            if let Some(field) = bytes[at..].first_chunk_mut::<4>().filter(|_| size == 4) {
                *field = i32::from_le_bytes(*field).wrapping_add(step).to_le_bytes();
            } else {
                bytes[at] = bytes[at].wrapping_add(step as u8);
            }
        }
        // ModRM か SIB の、レジスタの欄
        3..6 => {
            let end = constant.first().map_or(length, |(at, _)| *at);
            let at = end.saturating_sub(1 + rng.below(2));
            let shift = rng.pick(&[0, 3]);
            bytes[at] = bytes[at] & !(7 << shift) | (rng.below(8) as u8) << shift;
        }
        6 => bytes[any] ^= 1 << rng.below(8),
        _ => match rng.below(4) {
            0 => bytes[any] = rng.next() as u8,
            1 => bytes.insert(any, rng.next() as u8),
            2 if length > 1 => drop(bytes.remove(any)),
            // 接頭辞
            _ => bytes.insert(
                0,
                rng.pick(&[0x40, 0x41, 0x44, 0x48, 0x49, 0x66, 0xf2, 0xf3, 0x64]),
            ),
        },
    }
}

/// aarch64 の機械語が、計算の途中に使うレジスタ
const SCRATCH: [u32; 4] = [16, 17, 24, 27];

fn change_a64(bytes: &mut [u8], rng: &mut Rng) {
    let (words, _) = bytes.as_chunks_mut::<4>();
    let count = words.len();
    if count == 0 {
        return;
    }
    let place = &mut words[rng.below(count)];
    let word = u32::from_le_bytes(*place);
    let changed = match rng.below(7) {
        0 | 1 => word ^ 1 << rng.below(32),
        2 | 3 => {
            let shift = rng.pick(&[0, 5, 10, 16]);
            // 検証器が追う、番地のレジスタに寄せる
            let random = rng.below(32) as u32;
            let register = rng.pick(&[16, 17, 24, 27, 25, 26, 0, 31, random, random]);
            word & !(31 << shift) | register << shift
        }
        // 距離か大きさを少し動かす
        4 => {
            let shift = rng.pick(&[5, 10, 12, 15, 16]);
            word.wrapping_add((rng.pick(&STEPS) as u32) << shift)
        }
        // 距離か大きさの欄を、2 の冪か、その 1 つ手前にする
        5 => {
            let (shift, width) = rng.pick(&[(10, 12), (12, 9), (15, 7), (10, 6), (16, 6)]);
            let value = (1 << rng.below(width + 1)) - rng.below(2) as u32;
            let field = (1 << width) - 1;
            word & !(field << shift) | (value & field) << shift
        }
        _ => {
            if rng.below(4) == 0 {
                rng.next() as u32
            } else {
                word ^ 1 << rng.pick(&[21, 22, 23, 24, 29, 30, 31])
            }
        }
    };
    *place = changed.to_le_bytes();
}
