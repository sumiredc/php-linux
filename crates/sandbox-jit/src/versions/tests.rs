use std::alloc::{Layout, alloc_zeroed};
use std::ptr::NonNull;

use super::*;

/// 同じ場所に入る、次の仮想ページ
const SHARED: u64 = state::EPOCH_ENTRIES as u64;

struct Lab {
    memory: Vec<u8>,
    state: &'static mut State,
    versions: Versions,
}

/// 実行ループのテストも使う
impl Versions {
    pub fn page_of(&self, number: u16) -> u64 {
        self.versions[usize::from(number) - 1].page
    }
}

impl Lab {
    fn new(limit: usize) -> Self {
        // SAFETY: 大きさは 0 でない。0 で埋めた領域を、他から触らず、解放もしない
        let state = unsafe {
            State::init(NonNull::new(alloc_zeroed(Layout::new::<State>()).cast()).unwrap())
        };
        Self {
            memory: vec![0; 4 * 4096],
            state,
            versions: Versions::new(limit),
        }
    }

    fn put(&mut self, linear: u64, index: usize, word: u32) {
        let at = linear as usize + 4 * index;
        self.memory[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }

    fn guest(&mut self) -> Guest {
        let size = self.memory.len() as u64;
        // SAFETY: 大きさは変えない。使う間は、この Guest だけを通して触る
        unsafe { Guest::new(self.memory.as_mut_ptr(), size, 0, 0) }
    }

    fn recall(&mut self, page: u64, linear: u64) -> Option<u16> {
        let guest = self.guest();
        let found = self.versions.recall(self.state, &guest, page, linear);
        assert_eq!(self.known(page), found);
        found
    }

    /// 作り、`words` 番目からの 1 命令を変換したことにする。
    fn create(&mut self, page: u64, linear: u64, word: usize) -> Option<u16> {
        let guest = self.guest();
        let number = self.versions.create(self.state, &guest, page, linear)?;
        self.versions
            .cover(number, (page << 12) + 4 * word as u64, 1);
        Some(number)
    }

    fn known(&self, page: u64) -> Option<u16> {
        self.versions.known(self.state, page)
    }

    fn forget(&mut self) {
        self.versions.forget(self.state);
        assert!(!self.versions.knows_any());
        assert!(self.state.epochs.iter().all(|epoch| *epoch == 0));
    }
}

#[test]
fn contents_that_come_back_are_recalled() {
    let mut lab = Lab::new(8);
    lab.put(0, 5, 1);
    lab.put(4096, 5, 2);
    assert_eq!(lab.recall(7, 0), None);
    let first = lab.create(7, 0, 5).unwrap();
    assert_eq!(lab.known(7), Some(first));
    lab.forget();
    assert_eq!(lab.known(7), None);
    // 別の内容、同じ内容、別の仮想ページ
    assert_eq!(lab.recall(7, 4096), None);
    let second = lab.create(7, 4096, 5).unwrap();
    assert_ne!(first, second);
    for (linear, number) in [(0, first), (4096, second), (0, first)] {
        lab.forget();
        assert_eq!(lab.recall(7, linear), Some(number));
    }
    assert_eq!(lab.recall(8, 0), None);
    // 同じ場所を使う仮想ページは、互いの版を見ない
    assert_eq!(lab.recall(7 + SHARED, 0), None);
    let other = lab.create(7 + SHARED, 0, 5).unwrap();
    assert_eq!(lab.known(7), None);
    assert_eq!(lab.recall(7, 0), Some(first));
    assert_eq!(lab.known(7 + SHARED), None);
    assert_eq!(lab.recall(7 + SHARED, 0), Some(other));
    lab.forget();
}

/// 変換した命令の他が変わっても、同じ版を使う。全てが同じ版があれば、そちらを使う。
#[test]
fn only_translated_words_matter() {
    let mut lab = Lab::new(8);
    lab.put(0, 64, 1);
    let first = lab.create(7, 0, 64).unwrap();
    for (index, word, same) in [(0, 9, true), (65, 9, true), (64, 9, false), (64, 1, true)] {
        lab.put(0, index, word);
        lab.forget();
        assert_eq!(lab.recall(7, 0), same.then_some(first), "{index}");
    }
    // 写しも、今の内容になっている
    assert_eq!(lab.versions.words(first, 7 << 12).as_slice()[0], 9);
    assert_eq!(
        lab.versions.words(first, (7 << 12) + 65 * 4).as_slice()[0],
        9
    );
    lab.versions.cover(first, (7 << 12) + 65 * 4, 1);
    lab.put(0, 65, 3);
    lab.forget();
    assert_eq!(lab.recall(7, 0), None);
    let second = lab.create(7, 0, 0).unwrap();
    // 2 つ目が覆うのは 0 番目だけなので、前の内容にも合う
    lab.put(0, 65, 9);
    lab.forget();
    assert_eq!(lab.recall(7, 0), Some(first));
    lab.put(0, 64, 5);
    lab.forget();
    assert_eq!(lab.recall(7, 0), Some(second));
}

#[test]
fn words_end_with_the_page() {
    let mut lab = Lab::new(1);
    lab.put(0, 1023, 7);
    let number = lab.create(7, 0, 0).unwrap();
    let words = |pc: u64| lab.versions.words(number, 7 << 12 | pc);
    assert_eq!(words(4092).as_slice(), [7]);
    assert_eq!(words(0).as_slice().len(), MAX_INSNS);
    assert_eq!(words(4096 - 4 * 63).as_slice().len(), 63);
}

/// 番号は、全て捨てるまで使い回さない。最後の番号も、0 と空きのタグに一致しない。
#[test]
fn numbers_are_not_reused_until_everything_is_dropped() {
    let limit = usize::from(state::MAX_VERSION);
    let mut lab = Lab::new(limit);
    let mut last = 0;
    for page in 0..limit as u64 {
        let number = lab.create(page % 5000, 0, 0).unwrap();
        assert_eq!(number, last + 1);
        last = number;
    }
    assert_eq!(last, state::MAX_VERSION);
    assert_eq!(lab.create(1, 0, 0), None);
    lab.versions.clear(lab.state);
    lab.forget();
    assert_eq!(lab.recall(1, 0), None);
    assert_eq!(lab.create(1, 0, 0), Some(1));
}

/// 1 つの仮想ページの多くの内容を回っても、比べる数は限られる。
#[test]
fn old_contents_are_not_searched_forever() {
    let mut lab = Lab::new(100);
    for word in 0..50 {
        lab.put(0, 0, word);
        lab.forget();
        assert_eq!(lab.recall(7, 0), None);
        lab.create(7, 0, 0).unwrap();
    }
    for (word, found) in [(49, true), (42, true), (41, false), (0, false)] {
        lab.put(0, 0, word);
        lab.forget();
        assert_eq!(lab.recall(7, 0).is_some(), found, "{word}");
    }
}

/// 上限まで使っても、確保し直さない。
#[test]
fn the_heap_is_bounded() {
    let mut lab = Lab::new(300);
    for round in 0..3 {
        while lab.create(round, 0, 0).is_some() {}
        let versions = &lab.versions;
        let bytes = versions.versions.capacity() * size_of::<Version>()
            + versions.contents.capacity() * 4
            + versions.known.capacity() * 4
            + versions.heads.capacity() * 2;
        assert_eq!(bytes, Versions::bytes(300));
        lab.versions.clear(lab.state);
    }
}
