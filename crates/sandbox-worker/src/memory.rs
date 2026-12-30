use std::io;
use std::ops::Range;
use std::ptr::{self, NonNull};

use crate::host_functions;
use crate::mapping::{self, Mapping};

pub const WASM_PAGE_SIZE: u64 = 65536;
const MAX_PAGES: u64 = 65536;
/// `WASM_RT_MEMORY_RESERVE_BYTES` と同じ値
pub(crate) const RESERVE_BYTES: usize = (1 << 33) + 65536;

/// `wasm_rt_memory_t`。変換後の C が直接読む。
#[repr(C)]
#[derive(Debug)]
pub struct RawMemory {
    pub data: *mut u8,
    pub size: u64,
    pub pages: u64,
    pub max_pages: u64,
}

/// ゲストが渡した範囲が、線形メモリに収まらない
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutOfRange;

/// ゲストの線形メモリ。
///
/// 32 ビットのアドレスとオフセットの和が届く範囲を全て予約し、使う分だけをアクセス可能にする。
/// 変換後の C は範囲を検査しないため、この予約がメモリの隔離を担う。
pub struct Memory {
    mapping: Mapping,
    /// C と共有し、`wasm_rt_grow_memory` が書き換えるため、参照は作らず生ポインタで触る
    raw: NonNull<RawMemory>,
}

impl Memory {
    /// 大きさは [`WASM_PAGE_SIZE`] 単位。中身は 0 で始まる。
    pub fn new(pages: u64, max_pages: u64) -> io::Result<Self> {
        if pages > max_pages || max_pages > MAX_PAGES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("線形メモリのページ数が不正: {pages} / {max_pages}"),
            ));
        }
        let mapping = Mapping::reserve(RESERVE_BYTES)?;
        let size = pages * WASM_PAGE_SIZE;
        mapping.allow(0, size as usize)?;
        let raw = Box::new(RawMemory {
            data: mapping.base().as_ptr(),
            size,
            pages,
            max_pages,
        });
        Ok(Self {
            mapping,
            raw: NonNull::from(Box::leak(raw)),
        })
    }

    /// 変換後の C に渡すポインタ。`self` が生きている間だけ有効。
    pub fn as_ptr(&self) -> *mut RawMemory {
        self.raw.as_ptr()
    }

    /// アクセス可能なバイト数
    pub fn size(&self) -> u64 {
        // SAFETY: raw は self が持つ。Memory は !Sync で、同時に書き換えられない
        unsafe { (*self.raw.as_ptr()).size }
    }

    /// ゲストのメモリから `buffer` へ読む。
    ///
    /// ホスト関数がゲストのメモリに触る方法は、ここにある関数だけにする。アドレスと長さは
    /// ゲストから来た値をそのまま渡してよく、範囲と桁あふれはここで検査する。
    pub fn read(&self, address: impl Into<u64>, buffer: &mut [u8]) -> Result<(), OutOfRange> {
        let source = self.locate(address.into(), buffer.len())?;
        // SAFETY: locate が範囲を確かめた。buffer は Rust の値なので、線形メモリとは重ならない
        unsafe { ptr::copy_nonoverlapping(source, buffer.as_mut_ptr(), buffer.len()) };
        Ok(())
    }

    /// `bytes` をゲストのメモリへ書く。範囲を外れるなら、何も書かない。
    pub fn write(&self, address: impl Into<u64>, bytes: &[u8]) -> Result<(), OutOfRange> {
        let target = self.locate(address.into(), bytes.len())?;
        // SAFETY: read と同じ
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len()) };
        Ok(())
    }

    /// `base` から始まる、`N` バイトの要素の配列の `index` 番目を読む。
    pub fn read_array<const N: usize>(
        &self,
        base: impl Into<u64>,
        index: u64,
    ) -> Result<[u8; N], OutOfRange> {
        let mut element = [0; N];
        self.read(element_address(base.into(), index, N)?, &mut element)?;
        Ok(element)
    }

    /// `base` から始まる、`N` バイトの要素の配列の `index` 番目に書く。
    pub fn write_array<const N: usize>(
        &self,
        base: impl Into<u64>,
        index: u64,
        element: &[u8; N],
    ) -> Result<(), OutOfRange> {
        self.write(element_address(base.into(), index, N)?, element)
    }

    pub fn read_u32(&self, address: impl Into<u64>) -> Result<u32, OutOfRange> {
        self.read_array(address, 0).map(u32::from_le_bytes)
    }

    pub fn write_u32(&self, address: impl Into<u64>, value: u32) -> Result<(), OutOfRange> {
        self.write(address, &value.to_le_bytes())
    }

    /// 後で読み書きする範囲を、先に確かめる。
    pub fn check(&self, address: u64, len: u64) -> Result<(), OutOfRange> {
        let len = usize::try_from(len).map_err(|_| OutOfRange)?;
        self.locate(address, len).map(drop)
    }

    /// `len` が 0 でも、アドレスがメモリの外ならエラーにする。
    fn locate(&self, address: u64, len: usize) -> Result<*mut u8, OutOfRange> {
        let end = address.checked_add(len as u64).ok_or(OutOfRange)?;
        if end > self.size() {
            return Err(OutOfRange);
        }
        // SAFETY: address は size 以下で、予約の中にある
        Ok(unsafe { self.mapping.base().as_ptr().add(address as usize) })
    }

    pub(crate) fn reservation(&self) -> Range<usize> {
        self.mapping.range()
    }
}

fn element_address(base: u64, index: u64, size: usize) -> Result<u64, OutOfRange> {
    index
        .checked_mul(size as u64)
        .and_then(|offset| base.checked_add(offset))
        .ok_or(OutOfRange)
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: new で Box から作ったポインタで、解放はここだけ
        drop(unsafe { Box::from_raw(self.raw.as_ptr()) });
    }
}

host_functions! {
    /// # Safety
    ///
    /// `memory` は、生きている [`Memory`] の [`as_ptr`](Memory::as_ptr) であること。
    fn wasm_rt_grow_memory(memory: *mut RawMemory, delta_pages: u64) -> u64 {
        // SAFETY: 呼び出し側の条件による。この関数の間、他に触る者はいない
        let memory = unsafe { &mut *memory };
        let old_pages = memory.pages;
        let Some(pages) = old_pages
            .checked_add(delta_pages)
            .filter(|pages| *pages <= memory.max_pages)
        else {
            return Ok(u32::MAX.into());
        };
        // ワーカーでは、始めに上限まで確保するため、ここより先は通らない。seccomp の後は、増やせない
        if delta_pages == 0 {
            return Ok(old_pages);
        }
        // SAFETY: max_pages は予約の中に収まる。size は常に予約の先頭からの長さ
        let result = unsafe {
            mapping::allow(
                memory.data.add(memory.size as usize),
                (delta_pages * WASM_PAGE_SIZE) as usize,
            )
        };
        if result.is_err() {
            return Ok(u32::MAX.into());
        }
        memory.pages = pages;
        memory.size = pages * WASM_PAGE_SIZE;
        Ok(old_pages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_access_is_checked() {
        let memory = Memory::new(1, 2).unwrap();
        let size = memory.size();
        assert_eq!(size, WASM_PAGE_SIZE);

        memory.write(size - 4, &[1, 2, 3, 4]).unwrap();
        assert_eq!(memory.read_u32(size - 4), Ok(0x0403_0201));
        assert_eq!(memory.read_array::<2>(size - 4, 1), Ok([3, 4]));
        assert_eq!(memory.write(size, &[]), Ok(()));

        let mut buffer = [0; 4];
        for address in [size - 3, size, size + 1, 1 << 32, u64::MAX - 3, u64::MAX] {
            assert_eq!(memory.read(address, &mut buffer), Err(OutOfRange));
            assert_eq!(memory.write(address, &buffer), Err(OutOfRange));
        }
        assert_eq!(memory.write(size + 1, &[]), Err(OutOfRange));
        // 範囲を外れた書き込みは、収まる部分にも書かない
        assert_eq!(memory.read_u32(size - 4), Ok(0x0403_0201));
    }

    #[test]
    fn array_index_does_not_overflow() {
        let memory = Memory::new(1, 1).unwrap();
        // 掛け算と足し算のどちらも、桁があふれると 0 番地に戻る値
        assert_eq!(memory.read_array::<8>(0_u64, 1 << 61), Err(OutOfRange));
        assert_eq!(memory.read_array::<8>(u64::MAX - 7, 1), Err(OutOfRange));
        assert_eq!(memory.write_array(0_u64, 1 << 61, &[0; 8]), Err(OutOfRange));
        let last = WASM_PAGE_SIZE / 8 - 1;
        assert_eq!(memory.write_array(0_u64, last, &[7; 8]), Ok(()));
        assert_eq!(
            memory.write_array(0_u64, last + 1, &[7; 8]),
            Err(OutOfRange)
        );
    }

    #[test]
    fn the_range_follows_the_size() {
        let memory = Memory::new(1, 2).unwrap();
        assert_eq!(memory.write_u32(WASM_PAGE_SIZE, 1), Err(OutOfRange));
        // SAFETY: memory は生きている
        assert_eq!(unsafe { wasm_rt_grow_memory(memory.as_ptr(), 1) }, 1);
        assert_eq!(memory.write_u32(WASM_PAGE_SIZE, 1), Ok(()));
    }
}
