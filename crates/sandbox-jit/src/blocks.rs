//! 変換したブロックの記録と、変換するまでの回数。
//!
//! どちらの表も、作るときに上限まで確保し、以後は増やさない。ゲストがどれだけ多くの番地を実行しても、使う量は
//! [`Limits::bytes`] を超えない。記録が一杯になったら、機械語と一緒に全て捨てる。
//!
//! ブロックは、番地と、そのページの内容の版 ([`crate::versions`]) で引く。

use crate::block::{MAX_CODE, MAX_INSNS, Site, Translation};
use crate::versions::Versions;

/// 表の大きさ。確保はするが、触れるまでメモリは使わない
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub blocks: usize,
    /// ページの内容の版の数
    pub versions: usize,
    pub sites: usize,
    /// 番地で引く表の組の数。2 の累乗
    pub sets: usize,
    /// 回数を数える番地の数。2 の累乗
    pub counters: usize,
}

impl Limits {
    /// 機械語の領域 (32 MiB) が先に一杯になる大きさ。Python とシェルで 24 MiB まで使った所で、4.2 万ブロック、1,000 版、
    /// 17 万か所だった
    pub const DEFAULT: Self = Self {
        blocks: 1 << 17,
        versions: 1 << 11,
        sites: 1 << 19,
        sets: 1 << 16,
        counters: 1 << 16,
    };

    pub const fn bytes(self) -> usize {
        self.blocks * size_of::<Block>()
            + Versions::bytes(self.versions)
            + self.sites * size_of::<u32>()
            + self.sets * size_of::<[u32; WAYS]>()
            + self.counters * size_of::<u16>()
    }
}

/// 溢れたブロックは忘れる。機械語は残り、つないである所からは進める
const WAYS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub pc: u64,
    /// 機械語のホストの番地。[`Code::Refused`] なら、次に置くブロックの番地
    pub address: u64,
    /// ページの内容の版。1 命令ごとに引く版では、元のブロックと同じ
    version: u16,
    sites: u32,
    pub code: Code,
    site_count: u16,
    pub insns: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// まとめて課金する版。1 命令ごとに引く版は、要るときに作る
    Whole { metered: Metered },
    /// 1 命令ごとに引く版
    Metered,
    /// 検証器が通さなかった。同じ内容なら、変換し直さずに kwemu に任せる
    Refused,
}

/// 1 命令ごとに引く版の、[`Blocks`] の中の番号
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metered {
    /// まだ作っていない。値は、作らずに kwemu で済ませた回数
    Unmade(u8),
    Made(u32),
    Refused,
}

/// 位置を上、命令の番号を下 6 ビットに詰める。位置の順に並ぶ
fn pack(site: &Site) -> u32 {
    const { assert!(MAX_CODE * MAX_INSNS <= 1 << 32) };
    debug_assert!(site.at < MAX_CODE && site.insn < MAX_INSNS);
    (site.at * MAX_INSNS + site.insn) as u32
}

pub struct Blocks {
    limits: Limits,
    /// 置いた順。機械語の番地の順でもある
    blocks: Vec<Block>,
    /// [`pack`] した [`Site`]
    sites: Vec<u32>,
    /// ブロックの番号 + 1。0 は空き
    sets: Vec<[u32; WAYS]>,
    /// 実行した回数。ぶつかる番地は、同じ欄を共有する。少ない実行で変換されることはあるが、ぶつかり続けて
    /// いつまでも変換されないことはない
    counters: Vec<u16>,
}

impl Blocks {
    pub fn new(limits: Limits) -> Self {
        assert!(limits.sets.is_power_of_two() && limits.counters.is_power_of_two());
        Self {
            limits,
            blocks: Vec::with_capacity(limits.blocks),
            sites: Vec::with_capacity(limits.sites),
            sets: vec![[0; WAYS]; limits.sets],
            counters: vec![0; limits.counters],
        }
    }

    /// 全て捨てる。回数は残し、また動いたコードをすぐに変換し直す。
    pub fn clear(&mut self) {
        self.blocks.clear();
        self.sites.clear();
        self.sets.fill([0; WAYS]);
    }

    /// 回数も 0 からにする。
    pub fn forget_counts(&mut self) {
        self.counters.fill(0);
    }

    fn hash(pc: u64, len: usize) -> usize {
        // 近い番地も離れた番地も散らばるように、黄金比の逆数を掛けた最上位のビットを使う
        let product = (pc >> 2).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        // len が 1 なら、64 ビットずらすことになる
        product.checked_shr(64 - len.ilog2()).unwrap_or(0) as usize
    }

    /// 番地と版から、組の番号を決める。同じ番地の別の版も、別の組に散らばる
    fn set(&self, pc: u64, version: u16) -> usize {
        Self::hash(pc ^ u64::from(version) << 48, self.sets.len())
    }

    /// `pc` から始まり、`version` の内容から変換したブロックの番号
    pub fn find(&self, pc: u64, version: u16) -> Option<u32> {
        let set = &self.sets[self.set(pc, version)];
        let mut found = set.iter().filter_map(|number| number.checked_sub(1));
        found.find(|index| {
            let block = self.get(*index);
            (block.pc, block.version) == (pc, version)
        })
    }

    pub fn get(&self, index: u32) -> &Block {
        &self.blocks[index as usize]
    }

    /// 次のブロックが入るか。入らなければ、[`Blocks::clear`] が要る
    pub fn has_room(&self, sites: usize) -> bool {
        self.blocks.len() < self.limits.blocks && self.sites.len() + sites <= self.limits.sites
    }

    fn push(
        &mut self,
        (pc, version): (u64, u16),
        address: u64,
        code: Code,
        translation: &Translation,
    ) -> u32 {
        let Translation { insns, sites, .. } = translation;
        debug_assert!(
            self.blocks
                .last()
                .is_none_or(|last| last.address <= address)
        );
        let index = self.blocks.len() as u32;
        self.blocks.push(Block {
            pc,
            address,
            version,
            sites: self.sites.len() as u32,
            code,
            site_count: u16::try_from(sites.len()).expect("検証器が通す数は、命令の数で決まる"),
            insns: u8::try_from(*insns).expect("MAX_INSNS 以下"),
        });
        self.sites.extend(sites.iter().map(pack));
        index
    }

    /// `pc` から始まり、`version` の内容から変換したブロックを足す。
    ///
    /// # Panics
    ///
    /// [`Blocks::has_room`] を確かめていないとき。
    pub fn insert(
        &mut self,
        pc: u64,
        version: u16,
        address: u64,
        code: Code,
        translation: &Translation,
    ) -> u32 {
        assert!(self.has_room(translation.sites.len()));
        let index = self.push((pc, version), address, code, translation);
        let slot = self.set(pc, version);
        let set = &mut self.sets[slot];
        let free = set.iter().position(|number| *number == 0);
        // 追い出したブロックは、全て捨てるまで場所だけが残る
        set[free.unwrap_or(index as usize % WAYS)] = index + 1;
        index
    }

    /// ブロック `whole` の、1 命令ごとに引く版を足す。
    ///
    /// # Panics
    ///
    /// [`Blocks::has_room`] を確かめていないとき。
    pub fn insert_metered(&mut self, whole: u32, address: u64, translation: &Translation) -> u32 {
        assert!(self.has_room(translation.sites.len()));
        let Block { pc, version, .. } = *self.get(whole);
        let index = self.push((pc, version), address, Code::Metered, translation);
        self.set_metered(whole, Metered::Made(index));
        index
    }

    pub fn set_metered(&mut self, whole: u32, metered: Metered) {
        self.blocks[whole as usize].code = Code::Whole { metered };
    }

    /// 機械語の中の `address` を含むブロック
    pub fn containing(&self, address: u64) -> Option<&Block> {
        // 通さなかったブロックは、次に置いたブロックと同じ番地を持ち、その前に並ぶ
        let after = self
            .blocks
            .partition_point(|block| block.address <= address);
        self.blocks[..after].last()
    }

    /// ちょうど `address` にある [`Site`] の、命令の番号
    pub fn site(&self, block: &Block, address: u64) -> Option<usize> {
        let at = (address - block.address) as usize;
        let start = block.sites as usize;
        let sites = &self.sites[start..start + usize::from(block.site_count)];
        let index = sites.partition_point(|site| (*site as usize) < at * MAX_INSNS);
        let site = *sites.get(index)? as usize;
        (site / MAX_INSNS == at).then_some(site % MAX_INSNS)
    }

    /// `pc` の実行を 1 回数え、今回を含む回数を返す。ぶつかる番地の分も入る。u16 で止まる。
    pub fn count(&mut self, pc: u64) -> u32 {
        let slot = Self::hash(pc, self.counters.len());
        let counter = &mut self.counters[slot];
        *counter = counter.saturating_add(1);
        (*counter).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 実行ループのテストも使う
    impl Blocks {
        /// まとめて課金する版の、番地、版、機械語の番地
        pub fn whole(&self) -> impl Iterator<Item = (u64, u16, u64)> {
            let whole = |block: &&Block| matches!(block.code, Code::Whole { .. });
            let blocks = self.blocks.iter().filter(whole);
            blocks.map(|block| (block.pc, block.version, block.address))
        }
    }

    const SMALL: Limits = Limits {
        blocks: 8,
        versions: 1,
        sites: 16,
        sets: 1,
        counters: 1,
    };

    fn translation(insns: usize, sites: usize) -> Translation {
        Translation {
            insns,
            sites: (0..sites)
                .map(|insn| Site {
                    at: 10 * insn,
                    insn,
                })
                .collect(),
            ..Translation::default()
        }
    }

    const WHOLE: Code = Code::Whole {
        metered: Metered::Unmade(0),
    };

    #[test]
    fn blocks_are_found_by_place_and_version() {
        let mut blocks = Blocks::new(SMALL);
        let index = blocks.insert(0x1000, 1, 100, WHOLE, &translation(2, 0));
        assert_eq!(blocks.find(0x1000, 1), Some(index));
        assert_eq!(blocks.find(0x1000, 2), None);
        assert_eq!(blocks.find(0x2000, 1), None);
        // 同じ番地の、別の内容
        let other = blocks.insert(0x1000, 7, 200, WHOLE, &translation(1, 0));
        assert_eq!(blocks.find(0x1000, 7), Some(other));
        assert_eq!(blocks.find(0x1000, 1), Some(index));
        // 組が一杯なら、どれか 1 つを忘れる
        for number in 10..13 {
            blocks.insert(0x1000, number, 300, WHOLE, &translation(1, 0));
        }
        let known = [1, 7, 10, 11, 12].map(|version| blocks.find(0x1000, version).is_some());
        assert_eq!(known.into_iter().filter(|known| *known).count(), WAYS);
        assert!(blocks.find(0x1000, 12).is_some());
        blocks.clear();
        assert_eq!(blocks.find(0x1000, 12), None);
    }

    #[test]
    fn addresses_lead_to_blocks_and_sites() {
        let mut blocks = Blocks::new(SMALL);
        blocks.insert(0x1000, 1, 100, WHOLE, &translation(1, 0));
        blocks.insert(0x2000, 2, 200, Code::Refused, &translation(1, 0));
        let whole = blocks.insert(0x3000, 3, 200, WHOLE, &translation(4, 0));
        let metered = blocks.insert_metered(whole, 300, &translation(4, 4));
        assert_eq!(blocks.containing(99), None);
        assert_eq!(blocks.containing(199).unwrap().pc, 0x1000);
        assert_eq!(blocks.containing(200).unwrap().pc, 0x3000);
        let found = *blocks.containing(320).unwrap();
        assert_eq!(found, *blocks.get(metered));
        assert_eq!((found.pc, found.code), (0x3000, Code::Metered));
        assert_eq!(blocks.site(&found, 300), Some(0));
        assert_eq!(blocks.site(&found, 320), Some(2));
        assert_eq!(blocks.site(&found, 321), None);
        assert_eq!(blocks.site(&found, 340), None);
        let code = blocks.get(whole).code;
        assert_eq!(
            code,
            Code::Whole {
                metered: Metered::Made(metered)
            }
        );
    }

    #[test]
    fn runs_are_counted_per_place() {
        let mut blocks = Blocks::new(Limits::DEFAULT);
        assert_eq!([(); 3].map(|()| blocks.count(0x1000)), [1, 2, 3]);
        assert_eq!(blocks.count(0x1004), 1);
        assert_eq!(blocks.count((1 << 48) - 4), 1);
        for _ in 0..70_000 {
            blocks.count(0x1000);
        }
        assert_eq!(blocks.count(0x1000), u32::from(u16::MAX));
        // ぶつかる番地は、同じ回数を進める。どちらも、いずれ変換する回数に届く
        let mut blocks = Blocks::new(SMALL);
        let places = [0x1000, 0x2000, 0x1000, 0x2000];
        assert_eq!(places.map(|pc| blocks.count(pc)), [1, 2, 3, 4]);
    }

    /// 続いた番地も、ページごとに同じ位置の番地も、表の全体に散らばる。
    #[test]
    fn hashes_are_spread() {
        const LEN: usize = 1 << 16;
        for (step, count) in [(4, 4 * LEN), (4, LEN), (64, LEN), (4096, LEN)] {
            let mut used = vec![0; LEN];
            for number in 0..count {
                used[Blocks::hash(0x40_0000 + (step * number) as u64, LEN)] += 1;
            }
            let places = used.iter().filter(|count| **count > 0).count();
            let most = used.iter().max().unwrap();
            assert!(places > LEN / 2, "{step} {count}: {places}");
            assert!(*most <= 4 * count.div_ceil(LEN), "{step} {count}: {most}");
        }
        assert_eq!(Blocks::hash(u64::MAX, 1), 0);
    }

    /// どの表も、一杯になっても確保し直さない。
    #[test]
    fn the_heap_is_bounded() {
        let mut blocks = Blocks::new(Limits::DEFAULT);
        let bytes = |blocks: &Blocks| {
            blocks.blocks.capacity() * size_of::<Block>()
                + blocks.sites.capacity() * 4
                + blocks.sets.capacity() * 16
                + blocks.counters.capacity() * 2
                + Versions::bytes(Limits::DEFAULT.versions)
        };
        assert_eq!(bytes(&blocks), Limits::DEFAULT.bytes());
        assert!(Limits::DEFAULT.bytes() <= 20 << 20);
        // 1 命令と、1 命令ごとに引く版の Site で、別々の表が先に尽きる
        for (insns, sites) in [(1, 0), (1, 64)] {
            let translation = translation(insns, sites);
            let mut count = 0;
            while blocks.has_room(sites) {
                let pc = 4 * count;
                blocks.insert(pc, 1, count, WHOLE, &translation);
                blocks.count(pc);
                count += 1;
            }
            assert!(count > 8_000);
            assert_eq!(bytes(&blocks), Limits::DEFAULT.bytes());
            blocks.clear();
        }
    }
}
