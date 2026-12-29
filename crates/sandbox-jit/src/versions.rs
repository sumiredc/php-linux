//! 仮想ページごとの、コードの内容の版。
//!
//! go-linux の `internal/translate/versions.go` を手本にした (`LICENSE-go-linux`)。手本と違い、内容はハッシュではなく
//! 写しと比べ、版は 1 つずつ捨てずに、尽きたら全て捨てる。
//!
//! 変換したブロックは、仮想ページの、ある内容の版に属する。版は 0 でない番号を持ち、その仮想ページが今どの版を持つかを
//! [`State::epochs`] に置く。これを「分かっている」と呼ぶ。機械語がジャンプキャッシュを引くタグには、この値が混ざる
//! ([`state::jump_tag`]) ため、分かっていないページと、別の版のブロックには進めない。
//!
//! - 分かるのは、ページテーブルをたどり、内容を版と比べたとき ([`Versions::recall`]、[`Versions::create`])
//! - 内容か項目が変わったかもしれなければ、全てのページを「分からない」に戻す ([`Versions::forget`])。版とブロックは
//!   残り、同じ内容に戻れば、比べ直すだけでまた使える
//!
//! 番号は、全て捨てる ([`Versions::clear`]) まで使い回さない。ジャンプキャッシュも同時に空にするため、前の版の項目を
//! 新しい版が引くことはない。

use crate::block::MAX_INSNS;
use crate::guest::{Guest, PAGE_WORDS, Words};
use crate::state::{self, State};

/// 同じ仮想ページの版のうち、比べる数。新しい順に見る。多くの内容を回るコードは、変換し直しになる
const CANDIDATES: usize = 8;

/// 仮想ページから版を引く表の大きさ
const HEADS: usize = 1 << 12;

struct Version {
    /// 仮想ページ番号
    page: u64,
    /// 最後に調べたときの、ページの線形アドレス
    linear: u64,
    /// 表の同じ場所の、次に古い版。0 はなし
    older: u16,
    /// 変換した命令のビット。他の語が変わっても、ブロックはそのまま使える
    covered: [u64; PAGE_WORDS / 64],
}

pub struct Versions {
    limit: usize,
    /// 番号 - 1 で引く
    versions: Vec<Version>,
    /// 版ごとのページの写し
    contents: Vec<[u8; 4]>,
    /// 一番新しい版の番号。0 はなし
    heads: Vec<u16>,
    /// [`State::epochs`] の、0 でない場所
    known: Vec<u32>,
}

impl Versions {
    /// `limit` は版の数の上限。全て始めに確保する。
    pub fn new(limit: usize) -> Self {
        assert!(limit <= state::MAX_VERSION.into());
        Self {
            limit,
            versions: Vec::with_capacity(limit),
            contents: Vec::with_capacity(limit * PAGE_WORDS),
            heads: vec![0; HEADS],
            known: Vec::with_capacity(limit),
        }
    }

    pub const fn bytes(limit: usize) -> usize {
        limit * (size_of::<Version>() + PAGE_WORDS * size_of::<[u8; 4]>() + size_of::<u32>())
            + HEADS * size_of::<u16>()
    }

    fn head(page: u64) -> usize {
        (page.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - HEADS.ilog2())) as usize
    }

    fn range(number: u16) -> std::ops::Range<usize> {
        let start = (usize::from(number) - 1) * PAGE_WORDS;
        start..start + PAGE_WORDS
    }

    /// 仮想ページ番号 `page` の版が分かっていれば、その番号
    pub fn known(&self, state: &State, page: u64) -> Option<u16> {
        let number = (state.epochs[state::epoch_entry(page)] >> 48) as u16;
        let version = self.versions.get(usize::from(number).checked_sub(1)?)?;
        // 別のページと場所を分け合う
        (version.page == page).then_some(number)
    }

    /// `page` は今 `number` の版を持つ。
    fn learn(&mut self, state: &mut State, page: u64, number: u16, linear: u64) {
        self.versions[usize::from(number) - 1].linear = linear;
        let index = state::epoch_entry(page);
        if state.epochs[index] == 0 {
            self.known.push(index as u32);
        }
        state.epochs[index] = state::epoch(number);
    }

    /// 仮想ページ番号 `page` が今持つ、線形アドレス `linear` のページと同じ内容の版を探し、分かっている物にする。
    ///
    /// 全体が同じ版がなければ、変換した命令だけが全て同じ版でもよい。
    pub fn recall(
        &mut self,
        state: &mut State,
        guest: &Guest,
        page: u64,
        linear: u64,
    ) -> Option<u16> {
        let now = guest.contents(linear)?;
        let mut next = self.heads[Self::head(page)];
        let mut left = CANDIDATES;
        let mut found = None;
        while next != 0 && left > 0 {
            let number = next;
            let version = &self.versions[usize::from(number) - 1];
            next = version.older;
            if version.page != page {
                continue;
            }
            left -= 1;
            let content = &self.contents[Self::range(number)];
            if content.as_flattened() == now.as_flattened() {
                self.learn(state, page, number, linear);
                return Some(number);
            }
            if found.is_none() && version.same_code(content, now) {
                found = Some(number);
            }
        }
        let number = found?;
        // 次は、まとめて比べるだけで済む
        self.contents[Self::range(number)].copy_from_slice(now);
        self.learn(state, page, number, linear);
        Some(number)
    }

    /// 今の内容の版を作り、分かっている物にする。None なら一杯で、[`Versions::clear`] が要る。
    pub fn create(
        &mut self,
        state: &mut State,
        guest: &Guest,
        page: u64,
        linear: u64,
    ) -> Option<u16> {
        if self.versions.len() == self.limit {
            return None;
        }
        self.contents.extend_from_slice(guest.contents(linear)?);
        let head = &mut self.heads[Self::head(page)];
        self.versions.push(Version {
            page,
            linear,
            older: *head,
            covered: [0; PAGE_WORDS / 64],
        });
        let number = self.versions.len() as u16;
        *head = number;
        self.learn(state, page, number, linear);
        Some(number)
    }

    /// `pc` からの命令を、版の写しから読む。今のメモリから読むと、カーネルがフラッシュせずに書いたときに、機械語と食い違う。
    pub fn words(&self, number: u16, pc: u64) -> Words {
        let start = (pc / 4) as usize % PAGE_WORDS;
        Words::new(&self.contents[Self::range(number)][start..])
    }

    /// 分かっているページの、`pc` からの命令 ([`Versions::words`] の範囲) が、今のメモリでも写しと同じか。
    ///
    /// ページテーブルはたどらない。貼り替えにはフラッシュが伴い、そのときに分からなくなる。
    pub fn is_current(&self, guest: &Guest, number: u16, pc: u64) -> bool {
        let start = (pc / 4) as usize % PAGE_WORDS;
        let range = start..PAGE_WORDS.min(start + MAX_INSNS);
        let linear = self.versions[usize::from(number) - 1].linear;
        let old = &self.contents[Self::range(number)][range.clone()];
        let now = guest.contents(linear);
        now.is_some_and(|now| now[range].as_flattened() == old.as_flattened())
    }

    /// `pc` から `insns` 個の命令を変換した。
    pub fn cover(&mut self, number: u16, pc: u64, insns: usize) {
        debug_assert!(insns <= MAX_INSNS);
        let start = (pc / 4) as usize % PAGE_WORDS;
        let covered = &mut self.versions[usize::from(number) - 1].covered;
        for index in start..start + insns {
            covered[index / 64] |= 1 << (index % 64);
        }
    }

    /// どのページも、今の内容は分からない。
    pub fn forget(&mut self, state: &mut State) {
        for index in self.known.drain(..) {
            state.epochs[index as usize] = 0;
        }
    }

    /// 分かっているページがあるか
    pub fn knows_any(&self) -> bool {
        !self.known.is_empty()
    }

    /// 全て捨てる。ブロックとジャンプキャッシュも、同時に捨てること。
    pub fn clear(&mut self, state: &mut State) {
        self.forget(state);
        self.versions.clear();
        self.contents.clear();
        self.heads.fill(0);
    }
}

impl Version {
    /// 変換した命令が、全て同じか
    fn same_code(&self, old: &[[u8; 4]], new: &[[u8; 4]; PAGE_WORDS]) -> bool {
        self.covered.iter().enumerate().all(|(index, bits)| {
            let mut left = *bits;
            while left != 0 {
                let at = 64 * index + left.trailing_zeros() as usize;
                if old[at] != new[at] {
                    return false;
                }
                left &= left - 1;
            }
            true
        })
    }
}

#[cfg(test)]
mod tests;
