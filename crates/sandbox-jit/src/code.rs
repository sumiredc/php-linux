//! 機械語を置く領域と、機械語が使う表 ([`State`]) のメモリ。
//!
//! go-linux の `internal/translate` の `arena_unix_amd64.go` と `arena_state_unix.go` を手本にした
//! (`LICENSE-go-linux`)。手本は、書くたびに `mprotect` で権限を切り替える。ここでは seccomp の後に実行権限を
//! 付けられないため、同じ memfd を書き込み用と実行用の 2 か所に写す。同じ番地が、書き込み可能かつ実行可能になる
//! ことはない。
//!
//! どちらの写しも起動のときに作り、以後は増やさず、返さない。共有の写像のメモリは `MADV_DONTNEED` では返らず、
//! `MADV_REMOVE` は seccomp で断るため、量を小さく固定する。一杯になったら全て捨て ([`CodeArea::clear`])、同じ
//! 場所に書き直す。
//!
//! 書き込み用の写しの番地は、[`CodeArea`] だけが持つ。[`State`]、連結の表、機械語には書かず、機械語に入るときの
//! 汎用レジスタにも残さない (残る物は [`host::enter`] の説明にある)。ただし、2 つの写しの距離は推測できるため、安全は
//! これに頼らない。守るのは、検証器が確かめるメモリアクセスの範囲。
//!
//! メモリは、触れた所から使われる。ホストのメモリがそこで尽きると、ゲストの RAM と同じく、プロセスが止められる。

use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::fd::{AsRawFd, FromRawFd};
use std::ptr::{self, NonNull};

use crate::block::{ExitReason, MAX_CODE, MAX_INSNS, Stub, Translation};
use crate::blocks::Limits;
use crate::host::stubs::{self as host, Common, FILLER};
use crate::host::verify::{Reason, Refusal, verify};
use crate::state::{self, LINKED_ENTRIES, LinkSlot, State};

const MIB: usize = 1 << 20;

/// 機械語の大きさ。手本の最小の構成 (32 MiB を 2 つ) の半分で、`memory_limit_mb` の下限の 64 MiB に対しても
/// 大きすぎない量にした。RSS には、両方の写しで触れた分が数えられる。Python の起動と集計で 20 MiB ほど使う (`PRD.md`)
pub const CODE_BYTES: usize = 32 * MIB;

/// 連結の表の数。測ると 280 バイトに 1 つで、普通は機械語より先に尽きない。尽きたときも、機械語が一杯のときと同じに扱う
pub const LINKS: usize = CODE_BYTES / 128;

/// [`State`] と、その後ろの連結の表
const TABLE_BYTES: usize = size_of::<State>() + LINKS * size_of::<LinkSlot>();

/// JIT を使う VM の RSS とアドレス空間が、使わない VM より増える量の上限
pub const MEMORY_BYTES: usize = 96 * MIB;

/// そのうち、非共有で書き込める量 (`RLIMIT_DATA` に数えられる)。表の他は、変換したブロックの記録、実行したページの印など、
/// 実行ループがヒープに持つ物に使う
pub const DATA_BYTES: usize = MEMORY_BYTES - 2 * CODE_BYTES;

// 残りは、変換と検証の間だけ使う
const _: () = assert!(TABLE_BYTES + Limits::DEFAULT.bytes() + 2 * MIB <= DATA_BYTES);

/// ブロックの先頭を揃える大きさ
const ALIGN: usize = 16;

/// 使う大きさ。終わりの分岐の直後への投機実行が、次に置くブロックや、捨てたブロックの残りへ進まないように、必ず
/// 1 つ以上の [`FILLER`] (実行すると止まる命令) で区切る
fn footprint(code: &[u8]) -> usize {
    (code.len() + FILLER.len()).next_multiple_of(ALIGN)
}

/// [`footprint`] まで [`FILLER`] で埋める。
fn pad(code: &mut Vec<u8>) {
    let end = footprint(code);
    // 先頭は ALIGN に揃うため、命令の境目も合う
    code.extend((code.len()..end).map(|at| FILLER[at % FILLER.len()]));
}

/// `at` に 4 バイトを書く。範囲の外なら、何もせずに false を返す
fn put(code: &mut [u8], at: usize, value: u32) -> bool {
    let place = code.get_mut(at..).and_then(|rest| rest.first_chunk_mut());
    place.map(|place| *place = value.to_le_bytes()).is_some()
}

pub struct CodeArea {
    writable: Mapping,
    executable: Mapping,
    /// 先頭に [`State`]、続いて [`LINKS`] 個の [`LinkSlot`]
    tables: Mapping,
    common: Common,
    /// 使った量。[`CodeArea::common`] の分も含む
    used: usize,
    links_used: usize,
    /// 別のページへの連結のビット
    far: Vec<u64>,
    /// 引き取った、つないだ連結の数の合計
    linked: u64,
    /// 最後に機械語を動かした後に、書いた
    fresh: bool,
}

/// 置いたブロック
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    /// 実行用の写しでの、先頭の番地
    pub code: u64,
    /// [`Translation::links`] の順に割り当てた、連結の番号
    pub links: Range<u32>,
}

/// 置かなかった理由
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unplaced {
    /// 機械語か連結の表が一杯。[`CodeArea::clear`] の後なら入る
    Full,
    /// 検証器が通さなかった ([`crate::Stats::refused`])。このブロックは kwemu で動かす
    Refused(Refusal),
}

impl CodeArea {
    /// 確保し、共通コードを通って戻れることを確かめる。
    pub fn new() -> io::Result<Self> {
        let failed = |what: &str, error: io::Error| {
            io::Error::new(
                error.kind(),
                format!("JIT のコード領域を確保できない ({what}): {error}"),
            )
        };
        let file = memory_file(CODE_BYTES).map_err(|error| failed("memfd", error))?;
        let map = |protection, file| Mapping::new(CODE_BYTES, protection, file);
        let executable = map(libc::PROT_READ | libc::PROT_EXEC, Some(&file))
            .map_err(|error| failed("実行用", error))?;
        let data = libc::PROT_READ | libc::PROT_WRITE;
        let writable = map(data, Some(&file)).map_err(|error| failed("書き込み用", error))?;
        let tables = Mapping::new(TABLE_BYTES, data, None).map_err(|error| failed("表", error))?;
        // SAFETY: 確保したばかりの 0 で埋まった領域で、大きさは足り、ページ境界は State の境界でもある
        unsafe { State::init(tables.base.cast()) };

        let common = host::common();
        let mut area = Self {
            writable,
            executable,
            tables,
            used: 0,
            links_used: 0,
            far: vec![0; LINKS / 64],
            linked: 0,
            common,
            fresh: false,
        };
        let mut common = area.common.code.clone();
        pad(&mut common);
        area.write(0, &common);
        area.clear();
        let quiet = 0;
        // SAFETY: quiet は読める
        if unsafe { area.probe(&quiet, 0x1234) } {
            Ok(area)
        } else {
            Err(io::Error::other("JIT の機械語が正しく動かない"))
        }
    }

    /// `pc` から始まるブロックを確かめて置く。置けなければ、何も変えない。
    ///
    /// `metered` は、呼び出し側がどちらの版として動かすか。`translation` の中身は、付随情報も含めて信用しない。
    pub fn place(
        &mut self,
        pc: u64,
        translation: &Translation,
        metered: bool,
    ) -> Result<Placed, Unplaced> {
        let numbered = self.number_links(translation)?;
        let links = self.next_links(&numbered);
        verify(pc, &numbered, metered, links).map_err(Unplaced::Refused)?;
        // SAFETY: 確かめた
        Ok(unsafe { self.install(pc, numbered) })
    }

    /// 検証器を通さずに置く。テストが手で書いたブロックに使う。
    ///
    /// # Safety
    ///
    /// 動かすなら、正しいブロックであること。付随情報は、機械語の中を指すこと。
    #[cfg(test)]
    pub unsafe fn place_unverified(
        &mut self,
        pc: u64,
        translation: &Translation,
    ) -> Result<Placed, Unplaced> {
        let numbered = self.number_links(translation)?;
        // SAFETY: 呼び出し側の条件による
        Ok(unsafe { self.install(pc, numbered) })
    }

    /// 入ることを確かめ、割り当てる連結の番号を書き込んだ写しを作る。
    fn number_links(&self, translation: &Translation) -> Result<Translation, Unplaced> {
        let refused = |at, reason| Err(Unplaced::Refused(Refusal { at, reason }));
        let Translation { code, links, .. } = translation;
        // 大きすぎる物は、空の領域にも入らない。「一杯」にすると、捨ててやり直しても終わらない
        if code.len() > MAX_CODE {
            return refused(0, Reason::Shape);
        }
        if links.len() > MAX_INSNS + 1 {
            return refused(0, Reason::LinkRef);
        }
        if self.used + footprint(code) > CODE_BYTES || self.links_used + links.len() > LINKS {
            return Err(Unplaced::Full);
        }
        let mut numbered = translation.clone();
        for (slot, link) in (self.links_used..).zip(links) {
            if !put(&mut numbered.code, link.at, state::link_index(slot as u32)) {
                return refused(link.at, Reason::LinkRef);
            }
        }
        Ok(numbered)
    }

    /// 次のブロックに割り当てる連結の番号
    fn next_links(&self, translation: &Translation) -> Range<u32> {
        let first = self.links_used;
        first as u32..(first + translation.links.len()) as u32
    }

    /// 共通コードへの飛び先と連結の表を書き、ブロックを置く。
    ///
    /// # Safety
    ///
    /// `translation` は、[`CodeArea::number_links`] の結果で、その後に検証器を通した物であること。
    unsafe fn install(&mut self, pc: u64, translation: Translation) -> Placed {
        let links = self.next_links(&translation);
        let start = self.used;
        let next = start + footprint(&translation.code);
        let mut code = translation.code;
        for stub in &translation.stubs {
            let target = self.common.offset(stub.stub) as i64;
            let offset = target - (start + stub.at) as i64;
            let written = host::aim_stub(&mut code, stub.at, offset);
            debug_assert!(written, "検証器が、範囲の外の StubRef を通した");
        }
        let unlinked = self.address(self.common.offset(Stub::Unlinked));
        for (slot, link) in links.clone().zip(&translation.links) {
            let entry = LinkSlot {
                code: unlinked,
                pc: link.pc,
            };
            // SAFETY: 番号は LINKS より小さく、機械語は止まっている
            unsafe { self.link(slot as usize).write(entry) };
            let (index, bit) = (slot as usize / 64, 1 << (slot % 64));
            if link.pc >> 12 == pc >> 12 {
                self.far[index] &= !bit;
            } else {
                self.far[index] |= bit;
            }
        }
        pad(&mut code);
        self.write(start, &code);
        (self.used, self.links_used) = (next, links.end as usize);
        Placed {
            code: self.address(start),
            links,
        }
    }

    /// 次に置くブロックの番地
    pub fn next(&self) -> u64 {
        self.address(self.used)
    }

    /// 置いたブロックを全て捨てる。領域の先頭から書き直せるようになる。
    ///
    /// ブロックの番地を持つ他の表 (実行ループの記録) は、呼び出し側が同時に捨てる。
    pub fn clear(&mut self) {
        self.used = footprint(&self.common.code);
        self.links_used = 0;
        let state = self.state();
        state.clear_jump_cache();
        // 連結も全て捨てたため、控えは要らない
        let linked = std::mem::take(&mut state.linked_count);
        self.linked += linked;
    }

    /// 別のページへの連結を全て外す。次に通るときに、共通コードがジャンプキャッシュを引き直す。
    ///
    /// 同じページの中の連結は、同じ版のブロックどうしなので、そのまま使える。
    pub fn unlink_far(&mut self) {
        let linked = std::mem::take(&mut self.state().linked_count);
        self.linked += linked;
        let first = self.link(0) as u64;
        if linked < LINKED_ENTRIES as u64 {
            for index in 0..linked as usize {
                let slot = self.state().linked[index].wrapping_sub(first);
                self.unlink_if_far((slot / size_of::<LinkSlot>() as u64) as usize);
            }
        } else {
            // 控えきれなかった物があるかもしれない
            for slot in 0..self.links_used {
                self.unlink_if_far(slot);
            }
        }
    }

    fn unlink_if_far(&mut self, slot: usize) {
        if self.far[slot / 64] >> (slot % 64) & 1 == 1 {
            let unlinked = self.address(self.common.offset(Stub::Unlinked));
            // SAFETY: 表の中で、機械語は止まっている
            unsafe { (*self.link(slot)).code = unlinked };
        }
    }

    /// これまでにつないだ連結の数。控えきれなかった物は入らない
    pub fn linked(&mut self) -> u64 {
        self.linked + self.state().linked_count
    }

    /// 機械語が使う状態。
    pub fn state(&mut self) -> &mut State {
        // SAFETY: new で初期化した。機械語は `run` の間だけ動き、`run` も self を借りる
        unsafe { self.tables.base.cast().as_mut() }
    }

    /// 番号 `slot` の連結
    fn link(&self, slot: usize) -> *mut LinkSlot {
        assert!(slot < LINKS);
        // SAFETY: 表は State の直後に LINKS 個ある
        unsafe {
            let links = self.tables.base.as_ptr().add(size_of::<State>());
            links.cast::<LinkSlot>().add(slot)
        }
    }

    /// `block` から動かし、戻るまで待つ。命令数の残りを返す。戻った理由は [`State`] にある。
    ///
    /// # Safety
    ///
    /// - `block` は、[`CodeArea::place`] で置き (テストでは、正しいと分かっている他の物でもよい)、その後 [`CodeArea::clear`] で捨てていない物であること。
    /// - [`State`] の中の番地 (`interrupt_word`、`vector_registers`、TLB) は、機械語が使う間、全て有効なこと。
    ///   ジャンプキャッシュと連結の表は、捨てていないブロックだけを指すこと。
    ///
    /// # Panics
    ///
    /// `budget` が負のとき。検証器は 0 以上を前提にする。負の数から引くと、あふれて正になりうる。
    pub unsafe fn run(&mut self, block: u64, budget: i64) -> i64 {
        assert!(budget >= 0, "命令数の残りが負: {budget}");
        debug_assert!(
            (self.address(0)..self.address(self.used)).contains(&block),
            "ブロックの番地が領域の外にある"
        );
        if self.fresh {
            self.fresh = false;
            host::synchronize();
        }
        let entry = self.address(self.common.entry);
        let base = self.tables.start() + state::BASE as u64;
        // SAFETY: 共通コードは new で置いた。書いた物は同期した。他は呼び出し側の条件による
        unsafe { host::enter(entry, block, base, budget) }
    }

    /// 固定のブロックを置いて動かし、共通コードを通って戻れることを確かめ、捨てる。
    ///
    /// `pc` は 2^48 未満の値。
    ///
    /// # Safety
    ///
    /// `interrupt_word` は読めること。
    ///
    /// # Panics
    ///
    /// 他のブロックがあるとき。
    pub unsafe fn probe(&mut self, interrupt_word: *const u32, pc: u64) -> bool {
        const BUDGET: i64 = 5;
        let start = self.used;
        self.clear();
        assert_eq!(start, self.used, "使っている領域は確かめられない");
        self.state().interrupt_word = interrupt_word as u64;
        let block = self.place(0, &host::jump_to(pc), false);
        let block = block.expect("固定のブロックは、空の領域に入り、検証器を通る");
        // SAFETY: 置いたばかりで、割り込みのワードは読める。ジャンプキャッシュは空
        let left = unsafe { self.run(block.code, BUDGET) };
        let state = self.state();
        state.interrupt_word = 0;
        let end = (left, state.exit_reason, state.exit_pc);
        self.clear();
        end == (BUDGET - 1, ExitReason::Lookup as u64, pc)
    }

    /// 実行用の写しでの番地
    fn address(&self, offset: usize) -> u64 {
        self.executable.start() + offset as u64
    }

    fn write(&mut self, offset: usize, code: &[u8]) {
        assert!(offset + code.len() <= CODE_BYTES);
        self.fresh = true;
        // SAFETY: 範囲は上で確かめた。写しの参照は作らないため、code とは重ならない
        unsafe {
            let target = self.writable.base.as_ptr().add(offset);
            ptr::copy_nonoverlapping(code.as_ptr(), target, code.len());
            let executable = self.executable.base.as_ptr().add(offset);
            host::publish(target, executable, code.len());
        }
    }
}

/// 名前だけのファイル。閉じても、写しは残る。
fn memory_file(len: usize) -> io::Result<File> {
    let create = |flags| {
        let name = c"php-linux-jit";
        // SAFETY: name は 0 で終わる文字列
        let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: できたばかりの fd で、他に持つ者はいない
        Ok(unsafe { File::from_raw_fd(fd) })
    };
    // プログラムとして起動できないようにする。写しの実行権限には影響しない。`vm.memfd_noexec` が 2 の環境では
    // 必須で、Linux 6.3 より前にはない
    let file = match create(libc::MFD_NOEXEC_SEAL) {
        Err(error) if error.raw_os_error() == Some(libc::EINVAL) => create(0)?,
        result => result?,
    };
    file.set_len(len as u64)?;
    Ok(file)
}

struct Mapping {
    base: NonNull<u8>,
    len: usize,
}

impl Mapping {
    /// `file` があれば共有で写し、なければ 0 で埋まった非共有のメモリにする。
    fn new(len: usize, protection: libc::c_int, file: Option<&File>) -> io::Result<Self> {
        let (flags, fd) = match file {
            Some(file) => (libc::MAP_SHARED, file.as_raw_fd()),
            None => (libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1),
        };
        // SAFETY: 場所を指定しない新しい割り当てなので、既存のメモリに影響しない
        let base = unsafe { libc::mmap(ptr::null_mut(), len, protection, flags, fd, 0) };
        if base == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let base = NonNull::new(base.cast()).expect("mmap は 0 番地を返さない");
        Ok(Self { base, len })
    }

    fn start(&self) -> u64 {
        self.base.as_ptr() as u64
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: new で得た範囲そのもの。借用は self より長く生きない
        unsafe { libc::munmap(self.base.as_ptr().cast(), self.len) };
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::FileExt;

    use super::*;
    use crate::block::LinkRef;

    /// 共通コードのテスト (`stubs/tests.rs`) も使う
    impl CodeArea {
        pub fn entry(&self) -> u64 {
            self.address(self.common.entry)
        }

        pub fn link_address(&self, slot: usize) -> u64 {
            self.link(slot) as u64
        }

        pub fn is_fresh(&self) -> bool {
            self.fresh
        }

        /// 使っている連結と、別のページへの物か、つないであるか
        pub fn links(&self) -> impl Iterator<Item = (LinkSlot, bool, bool)> {
            let unlinked = self.address(self.common.offset(Stub::Unlinked));
            (0..self.links_used).map(move |slot| {
                // SAFETY: 表の中で、機械語は止まっている
                let link = unsafe { self.link(slot).read() };
                let far = self.far[slot / 64] >> (slot % 64) & 1 == 1;
                (link, far, link.code != unlinked)
            })
        }

        /// 機械語を、残りが `left` バイトになるまで使ったことにする。
        pub fn fill(&mut self, left: usize) {
            self.used = CODE_BYTES - left;
        }

        /// 次に使う連結の番号を進める。
        pub fn skip_links(&mut self, count: usize) {
            self.links_used += count;
        }
    }

    impl Mapping {
        fn range(&self) -> Range<u64> {
            self.start()..self.start() + self.len as u64
        }

        /// メモリを使っているページの数 (`/proc/self/pagemap` の「ある」ビット)
        fn resident(&self) -> usize {
            let mut entries = vec![0; self.len.div_ceil(4096) * 8];
            let pagemap = File::open("/proc/self/pagemap").unwrap();
            let at = self.start() / 4096 * 8;
            pagemap.read_exact_at(&mut entries, at).unwrap();
            let entries = entries.as_chunks::<8>().0.iter();
            entries
                .filter(|entry| u64::from_le_bytes(**entry) >> 63 == 1)
                .count()
        }
    }

    /// `range` と重なる写像の権限と名前
    fn mappings(range: Range<u64>) -> Vec<(String, String)> {
        let maps = fs::read_to_string("/proc/self/maps").unwrap();
        maps.lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let (start, end) = fields.next().unwrap().split_once('-').unwrap();
                let [start, end] = [start, end].map(|hex| u64::from_str_radix(hex, 16).unwrap());
                let permissions = fields.next().unwrap().to_owned();
                let name = fields.nth(3).unwrap_or_default().to_owned();
                (start < range.end && range.start < end).then_some((permissions, name))
            })
            .collect()
    }

    const PC: u64 = 0x40_1000;

    fn filler(len: usize, links: usize) -> Translation {
        Translation {
            code: vec![0xcc; len],
            links: (0..links)
                .map(|link| LinkRef {
                    at: 4 * link,
                    pc: link as u64,
                })
                .collect(),
            ..Translation::default()
        }
    }

    #[test]
    fn no_address_is_writable_and_executable() {
        let area = CodeArea::new().unwrap();
        let name = "/memfd:php-linux-jit";
        let expect = |mapping: &Mapping, permissions: &str| {
            let found = mappings(mapping.range());
            assert_eq!(found, [(permissions.to_owned(), name.to_owned())]);
        };
        expect(&area.executable, "r-xs");
        expect(&area.writable, "rw-s");
        for (permissions, _) in mappings(area.tables.range()) {
            assert_eq!(permissions, "rw-p");
        }
        for (permissions, name) in mappings(0..u64::MAX) {
            assert!(!permissions.starts_with("rwx"), "{name}");
        }
    }

    #[test]
    fn a_full_area_stays_within_the_budget() {
        let mut area = CodeArea::new().unwrap();
        // 確保しただけでは使わない
        // ホストの設定によっては、触れた所の前後 2 MiB がまとめて使われる (THP)
        let code = area.writable.resident() + area.executable.resident();
        assert!(code * 4096 <= 4 * MIB, "{code}");
        assert!(area.tables.resident() * 4096 <= 4 * MIB);

        let block = filler(4095, 32);
        let mut last = None;
        // SAFETY: 動かさない
        while let Ok(placed) = unsafe { area.place_unverified(PC, &block) } {
            last = Some(placed);
        }
        let last = last.unwrap();
        assert!(last.code + 2 * 4096 > area.executable.range().end);
        assert!(last.links.end as usize <= LINKS);
        // 入らなければ、何も変えない
        let used = (area.used, area.links_used);
        // SAFETY: 動かさない
        assert_eq!(
            unsafe { area.place_unverified(PC, &block) },
            Err(Unplaced::Full)
        );
        assert_eq!((area.used, area.links_used), used);

        area.state().epochs.fill(1);
        for slot in 0..LINKS {
            // SAFETY: 表の中で、機械語は止まっている
            unsafe { area.link(slot).write(LinkSlot { code: 0, pc: 0 }) };
        }
        for page in (0..CODE_BYTES).step_by(4096) {
            // SAFETY: 実行用の写しも読める
            unsafe { area.executable.base.as_ptr().add(page).read_volatile() };
        }
        let [code, data] = [
            area.writable.resident() + area.executable.resident(),
            area.tables.resident(),
        ]
        .map(|pages| pages * 4096);
        assert_eq!(code, 2 * CODE_BYTES);
        assert!(
            (TABLE_BYTES - 64 * 1024..DATA_BYTES).contains(&data),
            "{data}"
        );
        assert!(code + data < MEMORY_BYTES);

        // 書き直しても増えない
        area.clear();
        // SAFETY: 動かさない
        assert!(unsafe { area.place_unverified(PC, &block) }.is_ok());
        let again = area.writable.resident() + area.executable.resident();
        assert_eq!(again * 4096, code);
    }

    #[test]
    fn links_can_run_out_before_the_code() {
        let mut area = CodeArea::new().unwrap();
        let block = filler(256, 64);
        for index in 0..LINKS / 64 {
            // SAFETY: 動かさない
            let placed = unsafe { area.place_unverified(PC, &block) }.unwrap();
            assert_eq!(placed.links.start as usize, index * 64);
        }
        assert!(area.used < CODE_BYTES);
        // SAFETY: 動かさない
        unsafe {
            assert_eq!(
                area.place_unverified(PC, &filler(16, 1)),
                Err(Unplaced::Full)
            );
            assert!(area.place_unverified(PC, &filler(16, 0)).is_ok());
        }
    }

    /// 1 命令を課金し、`pc` へ進むブロック。連結はまだない (#63)
    #[cfg(target_arch = "aarch64")]
    fn linked(pc: u64) -> Translation {
        host::jump_to(pc)
    }

    /// 1 命令を課金し、`pc` へ連結で進むブロック
    #[cfg(target_arch = "x86_64")]
    fn linked(pc: u64) -> Translation {
        use crate::block::StubRef;
        use crate::x86::asm::Assembler;
        use crate::x86::registers::{ARGUMENT, BUDGET, STATE};
        use crate::x86::{AluOp, Cond, Inst, Mem, Scale, Width};

        let mut asm = Assembler::default();
        asm.emit(Inst::AluImmediate {
            width: Width::W64,
            op: AluOp::Sub,
            dst: BUDGET,
            imm: 1,
        });
        let short = asm.jump_if(Cond::Sign);
        // 番号は置くときに書き込む。32 ビットの即値になる値を入れておく
        asm.emit(Inst::MoveImmediate {
            dst: ARGUMENT,
            value: u64::from(u32::MAX),
        });
        let link = asm.position() - 4;
        asm.jump_indirect(Inst::JumpMemory {
            mem: Mem {
                base: STATE,
                index: Some((ARGUMENT, Scale::Eight)),
                displacement: 0,
            },
        });
        asm.patch(short, asm.position());
        let start = asm.code_address(ARGUMENT);
        asm.patch(start, 0);
        let budget = asm.jump();
        Translation {
            code: asm.finish(),
            insns: 1,
            stubs: vec![StubRef {
                at: budget,
                stub: Stub::Budget,
            }],
            links: vec![LinkRef { at: link, pc }],
            ..Translation::default()
        }
    }

    /// 検証器を通って置いたブロックが、書いた pc へ進む。x86_64 では、連結の表を通る。
    #[test]
    fn a_verified_block_runs() {
        let mut area = CodeArea::new().unwrap();
        let word = 0_u32;
        area.state().interrupt_word = &raw const word as u64;
        for (number, pc) in [PC + 8, PC + 16].into_iter().enumerate() {
            let block = linked(pc);
            let placed = area.place(PC, &block, false).unwrap();
            let links = block.links.len() as u32;
            let first = number as u32 * links;
            assert_eq!(placed.links, first..first + links);
            // SAFETY: 確かめたブロックで、割り込みのワードは読める
            let left = unsafe { area.run(placed.code, 10) };
            let state = area.state();
            let end = (left, state.exit_reason, state.exit_pc);
            assert_eq!(end, (9, ExitReason::Lookup as u64, pc));
            // SAFETY: 同上。残りが足りなければ、ブロックの番地を持って戻る
            assert_eq!(unsafe { area.run(placed.code, 0) }, -1);
            let state = area.state();
            let end = (state.exit_reason, state.exit_pc);
            assert_eq!(end, (ExitReason::Budget as u64, placed.code));
        }
    }

    /// 外すのは、控えてある別のページへの連結だけ。控えきれなければ、全てを調べる。
    #[test]
    #[cfg(target_arch = "x86_64")]
    fn far_links_are_undone() {
        for overflow in [false, true] {
            let mut area = CodeArea::new().unwrap();
            let pcs = [PC + 4096, PC + 8, PC - 4, PC + 4092, PC + (1 << 40)];
            for pc in pcs {
                // SAFETY: 動かさない
                unsafe { area.place_unverified(PC, &linked(pc)) }.unwrap();
            }
            let slots = [0, 1, 2, 3, 4];
            for slot in slots {
                // SAFETY: 表の中で、機械語は止まっている
                unsafe { (*area.link(slot)).code = 1 };
            }
            let notes = slots.map(|slot| area.link_address(slot));
            let state = area.state();
            if overflow {
                state.linked.fill(notes[0]);
                state.linked_count = LINKED_ENTRIES as u64;
            } else {
                state.linked[..5].copy_from_slice(&notes);
                state.linked_count = 5;
            }
            area.unlink_far();
            assert_eq!(area.state().linked_count, 0);
            let left: Vec<_> = area.links().map(|(_, _, linked)| linked).collect();
            assert_eq!(left, [false, true, false, true, false], "{overflow}");
            // 捨てた後に同じ番号を使うと、前の種類は残らない
            area.clear();
            for pc in [PC + 8, PC + 4096] {
                // SAFETY: 動かさない
                unsafe { area.place_unverified(PC, &linked(pc)) }.unwrap();
            }
            let far: Vec<_> = area.links().map(|(_, far, _)| far).collect();
            assert_eq!(far, [false, true]);
        }
    }

    #[test]
    fn refused_blocks_change_nothing() {
        let mut area = CodeArea::new().unwrap();
        area.place(PC, &linked(PC + 8), false).unwrap();
        let used = (area.used, area.links_used);
        let mut refused = |change: &dyn Fn(&mut Translation)| {
            let mut block = linked(PC + 8);
            change(&mut block);
            let Err(Unplaced::Refused(refusal)) = area.place(PC, &block, false) else {
                panic!("通った");
            };
            assert_eq!((area.used, area.links_used), used);
            // SAFETY: 表の中で、機械語は止まっている
            assert_eq!(unsafe { area.link(used.1).read() }.code, 0);
            refusal.reason
        };
        // 書き込む場所の嘘。範囲の外でも panic しない
        let good = linked(PC + 8);
        let end = good.code.len();
        let link = good.links.first();
        for at in (0..end + 8).chain([usize::MAX - 4, usize::MAX - 3, usize::MAX]) {
            if link.is_some_and(|link| at != link.at) {
                let reason = refused(&|t| t.links[0].at = at);
                assert!(at < end - 3 || reason == Reason::LinkRef, "{at}");
            }
            if at != good.stubs[0].at {
                assert_eq!(refused(&|t| t.stubs[0].at = at), Reason::StubRef, "{at}");
            }
        }
        // 2 つが重なり、後の番号が前の番号を壊す
        if let Some(LinkRef { at, pc }) = link.copied() {
            for distance in 0..4 {
                refused(&|t| {
                    t.links.push(LinkRef {
                        at: at + distance,
                        pc,
                    });
                });
            }
        }
        assert_eq!(refused(&|t| t.metered = true), Reason::Shape);
        assert_eq!(refused(&|t| t.insns = 2), Reason::Charge);
        // 空の領域にも入らない物は、「一杯」ではない
        assert_eq!(
            refused(&|t| t.code.resize(CODE_BYTES + 1, FILLER[0])),
            Reason::Shape
        );
        assert_eq!(
            refused(&|t| t.links = vec![LinkRef { at: 0, pc: PC }; LINKS + 1]),
            Reason::LinkRef
        );
    }

    #[test]
    fn a_full_area_is_not_a_refusal() {
        let mut area = CodeArea::new().unwrap();
        let block = linked(PC + 8);
        let fill: [fn(&mut CodeArea); 2] = [|area| area.fill(ALIGN), |area| area.skip_links(LINKS)];
        let kinds = if block.links.is_empty() { 1 } else { 2 };
        for fill in &fill[..kinds] {
            fill(&mut area);
            let placed = area.place(PC, &block, false);
            assert_eq!(placed, Err(Unplaced::Full));
            area.clear();
            assert!(area.place(PC, &block, false).is_ok());
        }
    }

    /// 終わりの分岐の直後への投機実行は、隣のブロックにも、捨てたブロックの残りにも進まない。
    #[test]
    fn blocks_are_separated() {
        let mut area = CodeArea::new().unwrap();
        // SAFETY: 動かさない
        let old = unsafe { area.place_unverified(PC, &filler(1000, 0)) }.unwrap();
        // SAFETY: 書き込み用の写しの中
        unsafe {
            let start = area.writable.base.as_ptr().add(area.used - 1008);
            start.write_bytes(0xc3, 1008);
        }
        let byte = |area: &CodeArea, at: usize| {
            // SAFETY: 領域の中で、機械語は止まっている
            unsafe { area.executable.base.as_ptr().add(at).read() }
        };
        area.clear();
        assert_eq!(Some(&byte(&area, area.used - 1)), FILLER.last());
        for len in (1..=2 * ALIGN).filter(|len| len.is_multiple_of(FILLER.len())) {
            let start = area.used;
            let mut block = filler(len, 0);
            block.code.fill(0xc3);
            // SAFETY: 動かさない
            let placed = unsafe { area.place_unverified(PC, &block) }.unwrap();
            assert!(placed.code >= old.code);
            assert_eq!(byte(&area, start + len - 1), 0xc3);
            for at in start + len..area.used {
                assert_eq!(byte(&area, at), FILLER[at % FILLER.len()]);
            }
            assert!(start + len < area.used);
        }
    }

    #[test]
    #[should_panic = "命令数の残りが負"]
    fn a_negative_budget_does_not_enter() {
        let mut area = CodeArea::new().unwrap();
        let placed = area.place(PC, &linked(PC + 8), false).unwrap();
        // SAFETY: 確かめたブロック。入る前に止まる
        unsafe { area.run(placed.code, -1) };
    }

    /// 書き込み用の写しの番地は、機械語が読める所にはない。
    #[test]
    fn the_writable_address_is_not_visible() {
        let mut area = CodeArea::new().unwrap();
        // SAFETY: 動かさない
        unsafe { area.place_unverified(PC, &filler(64, 2)) }.unwrap();
        let secret = area.writable.range();
        for (mapping, len) in [(&area.tables, TABLE_BYTES), (&area.executable, area.used)] {
            for at in 0..len - 7 {
                // SAFETY: 範囲の中で、機械語は止まっている
                let value = unsafe {
                    let at = mapping.base.as_ptr().add(at);
                    at.cast::<u64>().read_unaligned()
                };
                assert!(!secret.contains(&value), "{at:#x}");
            }
        }
    }

    /// 空いた番地は、並列に動く他のテストがすぐに使う。番地ではなく、ファイルの番号 (inode) で探す。
    #[test]
    fn everything_is_released() {
        let inodes = |range: Range<u64>| -> Vec<String> {
            let maps = fs::read_to_string("/proc/self/maps").unwrap();
            let fields = maps
                .lines()
                .map(|l| l.split_whitespace().collect::<Vec<_>>());
            fields
                .filter(|fields| {
                    let start = fields[0].split_once('-').unwrap().0;
                    range.contains(&u64::from_str_radix(start, 16).unwrap())
                })
                .map(|fields| fields[4].to_owned())
                .collect()
        };
        let area = CodeArea::new().unwrap();
        let [writable, executable] =
            [&area.writable, &area.executable].map(|mapping| inodes(mapping.range()));
        assert_eq!((writable.len(), &writable), (1, &executable));
        assert_ne!(writable[0], "0");
        drop(area);
        assert!(!inodes(0..u64::MAX).contains(&writable[0]));
    }
}
