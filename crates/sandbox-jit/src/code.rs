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
//! 汎用レジスタにも残さない (XMM は [`host::enter`] の説明にある)。ただし、2 つの写しの距離は推測できるため、安全は
//! これに頼らない。守るのは、検証器が確かめるメモリアクセスの範囲。
//!
//! メモリは、触れた所から使われる。ホストのメモリがそこで尽きると、ゲストの RAM と同じく、プロセスが止められる。

use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::fd::{AsRawFd, FromRawFd};
use std::ptr::{self, NonNull};

use crate::block::{ExitReason, Stub, Translation};
use crate::state::{self, LinkSlot, State};
use crate::x86::stubs::{self as host, Common};

const MIB: usize = 1 << 20;

/// 機械語の大きさ。手本の最小の構成 (32 MiB を 2 つ) の半分で、`memory_limit_mb` の下限の 64 MiB に対しても
/// 大きすぎない量にした。RSS には、両方の写しで触れた分が数えられる。#55 で実際の使用量を測って見直す
pub const CODE_BYTES: usize = 32 * MIB;

/// 連結の表の数。ブロックは、入口の課金と最後の連結を含めて 100 バイト前後になるため、64 バイトに 1 つあれば、
/// 普通は機械語より先には尽きない。尽きたときも、機械語が一杯のときと同じに扱う
pub const LINKS: usize = CODE_BYTES / 64;

/// [`State`] と、その後ろの連結の表
const TABLE_BYTES: usize = size_of::<State>() + LINKS * size_of::<LinkSlot>();

/// JIT を使う VM の RSS とアドレス空間が、使わない VM より増える量の上限
pub const MEMORY_BYTES: usize = 96 * MIB;

/// そのうち、非共有で書き込める量 (`RLIMIT_DATA` に数えられる)。表の他は、変換したブロックの記録など、
/// 実行ループがヒープに持つ物に使う
pub const DATA_BYTES: usize = MEMORY_BYTES - 2 * CODE_BYTES;

const _: () = assert!(TABLE_BYTES + 16 * MIB < DATA_BYTES);

/// ブロックの先頭を揃える大きさ
const ALIGN: usize = 16;

pub struct CodeArea {
    writable: Mapping,
    executable: Mapping,
    /// 先頭に [`State`]、続いて [`LINKS`] 個の [`LinkSlot`]
    tables: Mapping,
    common: Common,
    /// 使った量。[`CodeArea::common`] の分も含む
    used: usize,
    links_used: usize,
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
            common,
            fresh: false,
        };
        area.write(0, &area.common.code.clone());
        area.clear();
        let quiet = 0;
        // SAFETY: quiet は読める
        if unsafe { area.probe(&quiet, 0x1234) } {
            Ok(area)
        } else {
            Err(io::Error::other("JIT の機械語が正しく動かない"))
        }
    }

    /// ブロックを置く。機械語か連結の表に入りきらなければ None で、何も変えない。
    ///
    /// # Safety
    ///
    /// `translation` は、検証器を通した物か、ゲストの値を含まない固定の物であること。
    pub unsafe fn place(&mut self, translation: &Translation) -> Option<Placed> {
        let Translation {
            code, stubs, links, ..
        } = translation;
        let (start, first) = (self.used, self.links_used);
        let next = start + code.len().next_multiple_of(ALIGN);
        let last = first + links.len();
        if next > CODE_BYTES || last > LINKS {
            return None;
        }
        let mut code = code.clone();
        let mut put = |at: usize, value: u32| {
            code[at..at + 4].copy_from_slice(&value.to_le_bytes());
        };
        for stub in stubs {
            // 領域は 2 GiB より小さく、必ず届く
            let target = self.common.offset(stub.stub) as i32;
            put(stub.at, (target - (start + stub.at + 4) as i32) as u32);
        }
        let unlinked = self.address(self.common.offset(Stub::Unlinked));
        for (slot, link) in (first..).zip(links) {
            put(link.at, state::link_index(slot as u32));
            let entry = LinkSlot {
                code: unlinked,
                pc: link.pc,
            };
            // SAFETY: slot は LINKS より小さく、機械語は止まっている
            unsafe { self.link(slot).write(entry) };
        }
        self.write(start, &code);
        (self.used, self.links_used) = (next, last);
        Some(Placed {
            code: self.address(start),
            links: first as u32..last as u32,
        })
    }

    /// 置いたブロックを全て捨てる。領域の先頭から書き直せるようになる。
    ///
    /// ブロックの番地を持つ他の表 (実行ループの記録) は、呼び出し側が同時に捨てる。
    pub fn clear(&mut self) {
        self.used = self.common.code.len().next_multiple_of(ALIGN);
        self.links_used = 0;
        let state = self.state();
        state.clear_jump_cache();
        // 連結も全て捨てたため、控えは要らない
        state.linked_count = 0;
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
    /// - `block` は、[`CodeArea::place`] で置き、その後 [`CodeArea::clear`] で捨てていない物であること。
    /// - [`State`] の中の番地 (`interrupt_word`、`vector_registers`、TLB) は、機械語が使う間、全て有効なこと。
    ///   ジャンプキャッシュと連結の表は、捨てていないブロックだけを指すこと。
    pub unsafe fn run(&mut self, block: u64, budget: i64) -> i64 {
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
        // SAFETY: ブロックは固定の物で、割り込みのワードの他に、State の外を触らない
        let left = unsafe {
            let block = self.place(&host::jump_to(pc)).expect("空の領域に入る");
            self.run(block.code, BUDGET)
        };
        let state = self.state();
        state.interrupt_word = 0;
        let end = (left, state.exit_reason, state.exit_pc);
        self.clear();
        end == (BUDGET, ExitReason::Lookup as u64, pc)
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

    /// 共通コードのテスト (`x86/stubs/tests.rs`) も使う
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

        let block = filler(4096, 64);
        let mut last = None;
        // SAFETY: 動かさない
        while let Some(placed) = unsafe { area.place(&block) } {
            last = Some(placed);
        }
        let last = last.unwrap();
        assert!(last.code + 2 * 4096 > area.executable.range().end);
        assert!(last.links.end as usize <= LINKS);
        // 入らなければ、何も変えない
        let used = (area.used, area.links_used);
        // SAFETY: 動かさない
        assert_eq!(unsafe { area.place(&block) }, None);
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
        assert!(unsafe { area.place(&block) }.is_some());
        let again = area.writable.resident() + area.executable.resident();
        assert_eq!(again * 4096, code);
    }

    #[test]
    fn links_can_run_out_before_the_code() {
        let mut area = CodeArea::new().unwrap();
        let block = filler(1024, 256);
        for index in 0..LINKS / 256 {
            // SAFETY: 動かさない
            let placed = unsafe { area.place(&block) }.unwrap();
            assert_eq!(placed.links.start as usize, index * 256);
        }
        assert!(area.used < CODE_BYTES);
        // SAFETY: 動かさない
        unsafe {
            assert_eq!(area.place(&filler(16, 1)), None);
            assert!(area.place(&filler(16, 0)).is_some());
        }
    }

    /// 書き込み用の写しの番地は、機械語が読める所にはない。
    #[test]
    fn the_writable_address_is_not_visible() {
        let mut area = CodeArea::new().unwrap();
        // SAFETY: 動かさない
        unsafe { area.place(&filler(64, 2)) }.unwrap();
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
