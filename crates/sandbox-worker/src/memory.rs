use std::io;
use std::ops::Range;
use std::ptr::NonNull;

use crate::host_functions;
use crate::mapping::{self, Mapping};

pub const WASM_PAGE_SIZE: u64 = 65536;
const MAX_PAGES: u64 = 65536;
/// `WASM_RT_MEMORY_RESERVE_BYTES` と同じ値
const RESERVE_BYTES: usize = (1 << 33) + 65536;

/// `wasm_rt_memory_t`。変換後の C が直接読む。
#[repr(C)]
#[derive(Debug)]
pub struct RawMemory {
    pub data: *mut u8,
    pub size: u64,
    pub pages: u64,
    pub max_pages: u64,
}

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

    pub(crate) fn reservation(&self) -> Range<usize> {
        self.mapping.range()
    }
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
