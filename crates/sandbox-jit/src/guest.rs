//! カーネルの線形メモリにある、ゲストの CPU の状態とコード。
//!
//! ページテーブルも `struct kw_cpu` も、壊れているか、ゲストが細工したと見なす。番地は全て、触る前に線形メモリの
//! 範囲と照らす。

use crate::block::MAX_INSNS;
use crate::contract::*;

const PAGE: u64 = 4096;
/// 1 ページの命令の数
pub(crate) const PAGE_WORDS: usize = PAGE as usize / 4;

/// `kw_run` の 1 回の呼び出しで使うメモリと、その引数。
///
/// 値は信用しない。範囲を外れた引数の呼び出しは、元の `kw_run` にそのまま任せる。
#[derive(Clone, Copy, Debug)]
pub struct Guest {
    base: *mut u8,
    size: u64,
    cpu: u64,
    regs: u64,
}

/// 続いた命令の語。1 つのページに収まる
pub(crate) struct Words {
    words: [u32; MAX_INSNS],
    len: usize,
}

/// [`Guest::save`] で控えた物
pub(crate) struct Saved {
    regs: [u8; REGS_SIZE as usize],
    /// `budget`、`icount`、`ev`
    cpu: [u8; (EVENT_INSN + 8 - BUDGET) as usize],
    monitor: (u64, u32),
    code: [u8; 16],
}

/// ページテーブルの最後の段が指すページ
#[derive(Clone, Copy, Debug)]
pub(crate) struct Page {
    /// 線形アドレス。4096 バイトの全てが線形メモリに収まる
    pub address: u64,
    /// ホストの番地
    pub host: u64,
    entry: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Permission {
    Read,
    Write,
    Execute,
}

impl Page {
    /// kwemu がフォールトにしないか。アクセス済みと書き込み済みのビットは、カーネルが立てるまで許さない
    pub(crate) fn allows(&self, permission: Permission) -> bool {
        let need = PTE_USER
            | PTE_ACCESSED
            | match permission {
                Permission::Read => PTE_READ,
                Permission::Write => PTE_WRITE | PTE_DIRTY,
                Permission::Execute => PTE_EXECUTE,
            };
        // 書けて読めない組み合わせは、予約されている
        self.entry & need == need && self.entry & (PTE_READ | PTE_WRITE) != PTE_WRITE
    }
}

impl Words {
    /// `bytes` の始めの、多くて [`MAX_INSNS`] 個
    pub(crate) fn new(bytes: &[[u8; 4]]) -> Self {
        let mut words = [0; MAX_INSNS];
        let len = bytes.len().min(MAX_INSNS);
        for (word, bytes) in words.iter_mut().zip(bytes) {
            *word = u32::from_le_bytes(*bytes);
        }
        Self { words, len }
    }

    pub(crate) fn as_slice(&self) -> &[u32] {
        &self.words[..self.len]
    }
}

/// 飛び先を、`BR` や `kw_run` の入口と同じように読む。ビット 55 が 0 なら、上位 8 ビットは 0 になる
pub(crate) const fn untag(pc: u64) -> u64 {
    pc & ((pc << 8) as i64 >> 8) as u64
}

impl Guest {
    /// `base` は線形メモリの先頭、`size` はその大きさ。`cpu` と `regs` は `kw_run` の引数。
    ///
    /// # Safety
    ///
    /// この値を使う間、`base` から `size` バイトを読み書きできること。その間に書き換えるのは、このスレッドだけで、
    /// そこを指す Rust の参照もないこと。
    pub unsafe fn new(base: *mut u8, size: u64, cpu: u64, regs: u64) -> Self {
        Self {
            base,
            size,
            cpu,
            regs,
        }
    }

    /// `address` から `len` バイトが線形メモリに収まれば、その番地
    fn locate(&self, address: u64, len: usize) -> Option<*mut u8> {
        let end = address.checked_add(len as u64)?;
        // SAFETY: 線形メモリの中
        (end <= self.size).then(|| unsafe { self.base.add(address as usize) })
    }

    fn read<const N: usize>(&self, address: u64) -> Option<[u8; N]> {
        let source = self.locate(address, N)?;
        // SAFETY: 範囲は確かめた。境界には揃っていないことがある
        Some(unsafe { source.cast::<[u8; N]>().read_unaligned() })
    }

    pub(crate) fn word(&self, address: u64) -> Option<u64> {
        self.read(address).map(u64::from_le_bytes)
    }

    fn write<const N: usize>(&self, address: u64, value: [u8; N]) {
        let target = self.locate(address, N).expect("範囲を確かめてある");
        // SAFETY: 範囲は確かめた。境界には揃っていないことがある
        unsafe { target.cast::<[u8; N]>().write_unaligned(value) };
    }

    /// `struct kw_cpu` と `struct kw_regs` が、どちらもメモリに収まり、境界に揃っている。
    ///
    /// 次の、`cpu` と `regs` の欄を読み書きする関数は、これを確かめてから使う。
    pub(crate) fn is_valid(&self) -> bool {
        let fits = |address: u64, size: u64, align| {
            address.is_multiple_of(align) && self.locate(address, size as usize).is_some()
        };
        fits(self.cpu, CPU_SIZE, CPU_ALIGN) && fits(self.regs, REGS_SIZE, REGS_ALIGN)
    }

    pub(crate) fn cpu(&self, offset: u64) -> u64 {
        self.word(self.cpu + offset).expect("範囲を確かめてある")
    }

    pub(crate) fn set_cpu(&self, offset: u64, value: u64) {
        self.write(self.cpu + offset, value.to_le_bytes());
    }

    /// `kw_run` の戻り値になる出来事を書き、その値を返す。他の欄は、kwemu と同じく 0 にする。
    pub(crate) fn set_event(&self, kind: u32) -> u32 {
        // access は 0 なので、kind と一緒に書ける
        const { assert!(EVENT_ACCESS == EVENT_KIND + 4) };
        self.set_cpu(EVENT_KIND, kind.into());
        self.set_cpu(EVENT_ADDRESS, 0);
        self.set_cpu(EVENT_INSN, 0);
        kind
    }

    /// `kw_run` が進めた命令の数の合計。`cpu` が範囲の外なら 0
    pub(crate) fn icount(&self) -> u64 {
        let address = self.cpu.checked_add(ICOUNT);
        address.and_then(|at| self.word(at)).unwrap_or(0)
    }

    /// X0〜X30 と SP
    pub(crate) fn registers(&self) -> [u64; 32] {
        let bytes: [u8; 256] = self.read(self.regs).expect("範囲を確かめてある");
        let mut words = bytes
            .as_chunks()
            .0
            .iter()
            .map(|word| u64::from_le_bytes(*word));
        std::array::from_fn(|_| words.next().expect("256 バイトは 32 個"))
    }

    pub(crate) fn set_registers(&self, registers: &[u64; 32]) {
        for (at, value) in (self.regs..).step_by(8).zip(registers) {
            self.write(at, value.to_le_bytes());
        }
    }

    pub(crate) fn regs(&self, offset: u64) -> u64 {
        self.word(self.regs + offset).expect("範囲を確かめてある")
    }

    pub(crate) fn set_regs(&self, offset: u64, value: u64) {
        self.write(self.regs + offset, value.to_le_bytes());
    }

    /// `kw_regs` の 4 バイトの欄 (NZCV、FPCR、FPSR)
    pub(crate) fn regs_half(&self, offset: u64) -> u32 {
        self.read(self.regs + offset)
            .map(u32::from_le_bytes)
            .expect("範囲を確かめてある")
    }

    pub(crate) fn set_regs_half(&self, offset: u64, value: u32) {
        self.write(self.regs + offset, value.to_le_bytes());
    }

    pub(crate) fn monitor_size(&self) -> u32 {
        self.read(self.cpu + MONITOR_SIZE)
            .map(u32::from_le_bytes)
            .expect("範囲を確かめてある")
    }

    pub(crate) fn set_monitor_size(&self, value: u32) {
        self.write(self.cpu + MONITOR_SIZE, value.to_le_bytes());
    }

    /// V0 のホストの番地
    pub(crate) fn vectors(&self) -> u64 {
        let len = (REGS_SIZE - VECTORS) as usize;
        let start = self.locate(self.regs + VECTORS, len);
        start.expect("範囲を確かめてある") as u64
    }

    /// 割り込みのワードのホストの番地。なければ None
    pub(crate) fn interrupt_word(&self) -> Option<*const u32> {
        let address = self.cpu(IRQ_PENDING);
        let word = self.locate(address, 4)?;
        (address != 0 && address.is_multiple_of(4)).then(|| word.cast_const().cast())
    }

    /// `pc` から、ページの終わりか [`MAX_INSNS`] 個までの命令。
    ///
    /// 実行できないページや、揃っていない pc なら None。そのときの出来事は、kwemu に作らせる。
    pub(crate) fn code(&self, pc: u64) -> Option<Words> {
        if !pc.is_multiple_of(4) {
            return None;
        }
        let page = self.contents(self.code_page(pc)?)?;
        Some(Words::new(&page[(pc % PAGE / 4) as usize..]))
    }

    /// 線形アドレス `page` から 1 ページの中身。
    ///
    /// [`Guest::new`] の条件により、ゲストを動かすか、この型で書くまで変わらない。それまでに手放す。
    pub(crate) fn contents(&self, page: u64) -> Option<&[[u8; 4]; PAGE_WORDS]> {
        let source = self.locate(page, PAGE as usize)?;
        // SAFETY: 範囲は確かめた。バイトの配列なので、境界に揃っていなくてよい
        Some(unsafe { &*source.cast() })
    }

    /// kwemu が `pc` の命令を読めるページの線形アドレス
    pub(crate) fn code_page(&self, pc: u64) -> Option<u64> {
        let page = self.page(pc)?;
        page.allows(Permission::Execute).then_some(page.address)
    }

    /// kwemu と同じ手順でページテーブルをたどる。触れるかは [`Page::allows`] で確かめる。
    ///
    /// 項目がない所と、表かページが線形メモリの外にあって kwemu が trap する所では、None になる。データの番地の上位
    /// バイトは外さないため、タグのある番地も None になる。
    pub(crate) fn page(&self, address: u64) -> Option<Page> {
        if address >> 48 != 0 {
            return None;
        }
        let base = self.cpu(PHYS_BASE);
        let mut table = self.cpu(PGD);
        let mut entry = 0;
        for level in (0..4).rev() {
            let index = address >> (12 + 9 * level) & 511;
            entry = self.word(base.checked_add(table)?.checked_add(8 * index)?)?;
            table = (entry >> 10 & ((1 << 44) - 1)) << 12;
            let is_leaf = entry & (PTE_READ | PTE_WRITE | PTE_EXECUTE) != 0;
            if entry & PTE_VALID == 0 || is_leaf != (level == 0) {
                return None;
            }
        }
        let page = base.checked_add(table)?;
        let host = self.locate(page, PAGE as usize)? as u64;
        Some(Page {
            address: page,
            host,
            entry,
        })
    }

    /// [`crate::probe`] が変える物を控える。`code` は線形アドレス
    pub(crate) fn save(&self, code: u64) -> Saved {
        Saved {
            regs: self.read(self.regs).expect("範囲を確かめてある"),
            cpu: self.read(self.cpu + BUDGET).expect("範囲を確かめてある"),
            monitor: (self.cpu(MONITOR_ADDRESS), self.monitor_size()),
            code: self.read(code).expect("範囲を確かめてある"),
        }
    }

    pub(crate) fn restore(&self, code: u64, saved: &Saved) {
        self.write(self.regs, saved.regs);
        self.write(self.cpu + BUDGET, saved.cpu);
        self.set_cpu(MONITOR_ADDRESS, saved.monitor.0);
        self.set_monitor_size(saved.monitor.1);
        self.write(code, saved.code);
    }

    pub(crate) fn write_code(&self, address: u64, words: &[u32; 4]) {
        for (at, word) in (address..).step_by(4).zip(words) {
            self.write(at, word.to_le_bytes());
        }
    }

    /// どのメモリの、どの `kw_cpu` か
    pub(crate) fn identity(&self) -> (u64, u64) {
        (self.base as u64, self.cpu)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn tags_are_removed_from_user_addresses() {
        for (pc, expected) in [
            (0x40_0000, 0x40_0000),
            (0xff00_0000_0040_0000, 0x40_0000),
            (0x1280_0000_0000_0000, 0x1280_0000_0000_0000),
            (0x007f_0000_0000_0000, 0x007f_0000_0000_0000),
            (0x127f_0000_0000_0000, 0x007f_0000_0000_0000),
            (u64::MAX, u64::MAX),
        ] {
            assert_eq!(untag(pc), expected, "{pc:#x}");
        }
    }

    #[test]
    fn arguments_outside_the_memory_are_refused() {
        let mut memory = vec![0; 16 << 20];
        let size = memory.len() as u64;
        // SAFETY: memory の中だけを指し、他から触らない
        let mut guest = |cpu, regs| unsafe { Guest::new(memory.as_mut_ptr(), size, cpu, regs) };
        assert!(guest(0, CPU_SIZE).is_valid());
        for (cpu, regs) in [
            (4, CPU_SIZE),
            (size - CPU_SIZE + 8, 0),
            (0, CPU_SIZE + 8),
            (0, size - REGS_SIZE + 16),
            (u64::MAX - 7, 0),
            (0, u64::MAX - 15),
        ] {
            assert!(!guest(cpu, regs).is_valid(), "{cpu:#x} {regs:#x}");
        }
        assert_eq!(guest(u64::MAX, 0).icount(), 0);
        assert_eq!(guest(size, 0).icount(), 0);
    }
}
