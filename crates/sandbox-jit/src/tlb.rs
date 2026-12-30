//! TLB の補充と無効化。
//!
//! go-linux の `internal/translate/cpu.go` を手本にした (`LICENSE-go-linux`)。
//!
//! 機械語が引く表 ([`crate::state::TLB`]) には、ページテーブルをたどり、kwemu がフォールトにしないと確かめたページだけを
//! 入れる。フォールト、ページをまたぐアクセス、上位バイトにタグのある番地では入れず、その命令を kwemu に任せる。
//!
//! 項目が変わったことは、kwemu と同じく、カーネルのフラッシュで知る。フラッシュの前は、前の項目のまま動きうる。
//!
//! # 実行したページには書かせない
//!
//! kwemu は、解読したコードを覚え、自分が書いた分だけをすぐに反映する (`kw_emu.h`)。機械語がそこへ書くと、kwemu は
//! 前の命令を動かし続ける。機械語も、動いているブロック自身を書き換えられると、前の命令を続けてしまう。
//!
//! そこで、kwemu か機械語が実行したページに印を付け、印のあるページは書き込み用の表に入れない。そこへの書き込みは、
//! 1 命令ずつ kwemu が行う。後から実行したページは、実行する前に表から外す。印は、仮想アドレスではなく線形アドレスの
//! ページに付けるため、別名のページから書いても同じになる。
//!
//! 印を消すのは、全体のフラッシュのときだけ。kwemu はその後、覚えたコードを使う前にメモリと比べ直す。範囲の
//! フラッシュで比べ直すのは、その仮想ページのコードだけで、別名のページの物は残る。

use crate::Flush;
use crate::guest::{Guest, Permission};
use crate::insn::{Access, AccessOp, AddressMode, DataRegisters, ExclusiveOp, Extend, Insn, Reg};
use crate::state::{self, State, TLB_SETS, TlbEntry};

const PAGE_BITS: u32 = 12;
const PAGE: u64 = 1 << PAGE_BITS;

/// 組の 2 つ目に何回当たるごとに、順を入れ替えるか。戻る手間に比べて多く、よく使うページが 2 つ目に残る間が短い数
const SECOND_HITS: u64 = 1024;

/// 命令が触る範囲
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub address: u64,
    pub bytes: u64,
    pub write: bool,
}

/// 線形アドレスのページの集まり。4 GiB でも 128 KiB で、空にするのは数マイクロ秒で済む
#[derive(Default)]
struct Pages(Vec<u64>);

impl Pages {
    fn contains(&self, page: u64) -> bool {
        let word = self.0.get((page / 64) as usize);
        word.is_some_and(|word| word >> (page % 64) & 1 != 0)
    }

    /// 初めて入れたなら true
    fn insert(&mut self, page: u64) -> bool {
        if self.contains(page) {
            return false;
        }
        let index = (page / 64) as usize;
        if index >= self.0.len() {
            self.0.resize(index + 1, 0);
        }
        self.0[index] |= 1 << (page % 64);
        true
    }

    fn clear(&mut self) {
        self.0.fill(0);
    }
}

/// [`State::tlb`] の中身を決める。書き換えるのはここだけ
#[derive(Default)]
pub struct Tlb {
    /// 空でないかもしれない組のビット
    filled: [u64; TLB_SETS / 64],
    /// 全体のフラッシュの後に、kwemu か機械語が実行したページ
    executed: Pages,
    /// 書き込み用の表に入れたことのあるページ
    writable: Pages,
    /// kwemu が、どのページを実行したか分からない。全体のフラッシュまで、書き込み用の表を使わない
    lost: bool,
    /// 表の番地の元にしたメモリと `kw_cpu`。まだ動かしていなければ None
    owner: Option<(u64, u64)>,
}

impl Tlb {
    /// 別のメモリか `kw_cpu` に移っていたら、全て捨てて true を返す。
    pub fn enter(&mut self, state: &mut State, guest: &Guest) -> bool {
        let owner = Some(guest.identity());
        if self.owner == owner {
            return false;
        }
        let moved = self.owner.is_some();
        if moved {
            self.flush(state, Flush::All);
            // 移った先で、kwemu が既に何かを実行しているかもしれない
            self.lost = true;
        }
        self.owner = owner;
        moved
    }

    /// `target` への書き込みが、実行したページに届くかもしれないか。今の項目で届かなければ true
    pub fn reaches_code(&self, guest: &Guest, target: Target) -> bool {
        let last = target.address.wrapping_add(target.bytes - 1);
        [target.address, last].into_iter().any(|address| {
            let page = guest.page(address);
            page.is_none_or(|page| self.executed.contains(page.address >> PAGE_BITS))
        })
    }

    pub fn flush(&mut self, state: &mut State, flush: Flush) {
        match flush {
            Flush::AddressSpace(_) | Flush::All => {
                self.clear(state);
                self.executed.clear();
                self.writable.clear();
                self.lost = false;
            }
            Flush::Range { start, end } => {
                let first = start >> PAGE_BITS;
                // 端のページは、一部だけでも全体を捨てる
                let count = (end.saturating_sub(1) >> PAGE_BITS).checked_sub(first);
                match count {
                    Some(count) if count < TLB_SETS as u64 && end > start => {
                        for page in first..=first + count {
                            for entry in &mut state.tlb[state::tlb_set(page)] {
                                if entry.read_tag == page || entry.write_tag == page {
                                    *entry = TlbEntry::EMPTY;
                                }
                            }
                        }
                    }
                    // 広い範囲と、終わりが始まりより前の範囲
                    _ => self.clear(state),
                }
            }
        }
    }

    fn clear(&mut self, state: &mut State) {
        for (word, sets) in self.filled.iter_mut().zip(state.tlb.chunks_mut(64)) {
            while *word != 0 {
                sets[word.trailing_zeros() as usize].fill(TlbEntry::EMPTY);
                *word &= *word - 1;
            }
        }
    }

    /// 線形アドレスが `page` のページを、これから実行する。
    pub fn execute(&mut self, state: &mut State, page: u64) {
        let page = page >> PAGE_BITS;
        if self.executed.insert(page) && self.writable.contains(page) {
            self.drop_writes(state);
        }
    }

    /// kwemu が、知らない所を実行するかもしれない。
    pub fn lose(&mut self, state: &mut State) {
        if !self.lost {
            self.lost = true;
            self.drop_writes(state);
        }
    }

    /// 書き込み用の表を空にする。どの仮想ページから届くかを調べるより、入れ直す方が簡単で、めったに起きない
    fn drop_writes(&mut self, state: &mut State) {
        for (word, sets) in self.filled.iter().zip(state.tlb.chunks_mut(64)) {
            let mut left = *word;
            while left != 0 {
                for entry in &mut sets[left.trailing_zeros() as usize] {
                    entry.write_tag = TlbEntry::EMPTY.write_tag;
                    entry.write_page = TlbEntry::EMPTY.write_page;
                }
                left &= left - 1;
            }
        }
        self.writable.clear();
    }

    /// `target` に触れるようにする。できなければ false で、その命令は kwemu に任せる。
    ///
    /// 読み書きの両方が許されるページは、両方の表に入れる。
    ///
    /// 機械語は 2 つ目に当たると遅い。aarch64 の機械語は、2 つ目に続けて当たると、当たっていてもここに来る
    /// ([`State::second_hits`])。そのときは 2 つの順だけを変える。
    pub fn fill(&mut self, state: &mut State, guest: &Guest, target: Target) -> bool {
        let Target {
            address,
            bytes,
            write,
        } = target;
        state.second_hits = SECOND_HITS;
        if address % PAGE + bytes > PAGE {
            return false;
        }
        let Some(page) = guest.page(address) else {
            return false;
        };
        // 物理アドレス 0 がページの境界にないと、1 つのページが線形アドレスの 2 つのページに重なり、印と合わない
        if !page.address.is_multiple_of(PAGE) {
            return false;
        }
        let number = page.address >> PAGE_BITS;
        let readable = page.allows(Permission::Read);
        let writable =
            page.allows(Permission::Write) && !self.lost && !self.executed.contains(number);
        if !(if write { writable } else { readable }) {
            return false;
        }
        let tag = address >> PAGE_BITS;
        let mut entry = TlbEntry::EMPTY;
        if readable {
            (entry.read_tag, entry.read_page) = (tag, page.host);
        }
        if writable {
            self.writable.insert(number);
            (entry.write_tag, entry.write_page) = (tag, page.host);
        }
        let index = state::tlb_set(tag);
        self.filled[index / 64] |= 1 << (index % 64);
        let [first, second] = &mut state.tlb[index];
        let same = |entry: &TlbEntry| entry.read_tag == tag || entry.write_tag == tag;
        if same(second) {
            let hit = tag
                == if write {
                    second.write_tag
                } else {
                    second.read_tag
                };
            *second = entry;
            if hit {
                std::mem::swap(first, second);
            }
        } else {
            // 前の物は、1 つだけ残す
            if !same(first) {
                *second = *first;
            }
            *first = entry;
        }
        true
    }
}

fn register(registers: &[u64; 32], reg: Reg) -> u64 {
    match reg {
        Reg::X(number) => registers[usize::from(number)],
        Reg::Sp => registers[31],
        Reg::Zr => 0,
    }
}

fn extended(value: u64, extend: Extend) -> u64 {
    let shift = 64 - (8 << extend.size);
    if extend.signed {
        ((value << shift) as i64 >> shift) as u64
    } else {
        value << shift >> shift
    }
}

/// `size` は、レジスタ 1 つ分のバイト数の log2
fn total_bytes(size: u8, data: DataRegisters) -> u64 {
    let count = match data {
        DataRegisters::General(_) | DataRegisters::Vector(_) => 1,
        DataRegisters::GeneralPair(..) | DataRegisters::VectorPair(..) => 2,
    };
    count << size
}

/// `pc` の `insn` が、X0〜X30 と SP の値 `registers` で触る範囲。変換できる読み書きでなければ None
pub fn target(registers: &[u64; 32], pc: u64, insn: &Insn) -> Option<Target> {
    match *insn {
        Insn::ZeroBlock { address } => Some(Target {
            address: register(registers, address) & !63,
            bytes: 64,
            write: true,
        }),
        Insn::Access(Access {
            op,
            size,
            data,
            address,
            ..
        }) => {
            let address = match address {
                AddressMode::Offset { base, offset } | AddressMode::PreIndex { base, offset } => {
                    register(registers, base).wrapping_add_signed(offset)
                }
                AddressMode::PostIndex { base, .. } => register(registers, base),
                AddressMode::Indexed {
                    base,
                    index,
                    extend,
                    amount,
                } => {
                    let index = extended(register(registers, index), extend) << amount;
                    register(registers, base).wrapping_add(index)
                }
                AddressMode::Literal { offset } => pc.wrapping_add_signed(offset),
            };
            Some(Target {
                address,
                bytes: total_bytes(size, data),
                write: op == AccessOp::Store,
            })
        }
        Insn::Exclusive {
            op,
            size,
            data,
            base,
        } => Some(Target {
            address: register(registers, base),
            bytes: total_bytes(size, data),
            write: op != ExclusiveOp::Load,
        }),
        Insn::Structure(structure) => Some(Target {
            address: register(registers, structure.base),
            bytes: structure.bytes().into(),
            write: !structure.load,
        }),
        Insn::Atomic { size, base, .. } => Some(Target {
            address: register(registers, base),
            bytes: 1 << size,
            write: true,
        }),
        Insn::CompareSwap {
            size,
            expected,
            base,
            ..
        } => Some(Target {
            address: register(registers, base),
            bytes: total_bytes(size, expected),
            write: true,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
