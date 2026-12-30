//! ルートにする erofs イメージと、それを見せる読み取り専用の block デバイス (`/dev/wda`)。
//!
//! go-linux の `internal/kernel/block.go` を手本にした (`LICENSE-go-linux`)。カーネル側は unkernel の
//! `drivers/block/kwblk.c`。
//!
//! 要求は `submit` の中で最後まで処理し、割り込みは使わない。1 CPU 用のカーネルは、戻り値が 0 か
//! 負のエラー番号なら、その場で要求を終わらせる。
//!
//! ファイルは mmap せずに読む。動作中に切り詰められても、SIGBUS ではなくゲストの読み取りエラーに
//! なる。中身は写し用のバッファを通し、イメージの大きさに比例するメモリは使わない。

#[cfg(any(test, feature = "fuzzing"))]
#[cfg_attr(not(kernel_linked), allow(dead_code))]
pub(crate) mod sample;
#[cfg(test)]
mod tests;

use std::fmt;
use std::fs::File;
use std::io;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

use crate::host_functions;
use crate::memory::OutOfRange;
use crate::vm::Host;

const SECTOR: u64 = 512;

/// erofs のスーパーブロックの位置と、使う項目の位置 (`fs/erofs/erofs_fs.h`)
const SUPERBLOCK: u64 = 1024;
const SUPERBLOCK_SIZE: usize = 128;
const MAGIC: u32 = 0xe0f5_e1e2;
const BLOCK_BITS_AT: usize = 12;
const BLOCKS_AT: usize = 36;
const LABEL_AT: usize = 64;
/// ゲストの `/init` は、このラベルのデバイスをルートにする。残りは NUL で埋まる
const LABEL: &[u8; 16] = b"kwroot\0\0\0\0\0\0\0\0\0\0";

/// `struct kwblk_req` の、セグメントの並びより前の大きさ
const REQUEST_HEADER: usize = 32;
const SEGMENT: usize = 16;
/// カーネルの `KWBLK_MAX_SEGS`
const MAX_SEGMENTS: u32 = 128;
/// カーネルの `max_hw_sectors` (1024 セクター)
const MAX_REQUEST: u64 = 512 * 1024;
/// 一度に写す量。ホスト関数のスタックに収まる大きさにする
const CHUNK: usize = 16 * 1024;

const OP_READ: u32 = 0;
const OP_WRITE: u32 = 1;
const OP_DISCARD: u32 = 3;
const OP_WRITE_ZEROES: u32 = 4;

const FLAG_READ_ONLY: u32 = 1;

/// 検査を済ませた、起動に使えるイメージ。
///
/// 調べるのはスーパーブロックだけで、壊れていないことは保証しない。中が壊れていると、ゲストは
/// エラーにせず root の基本シェルで起動することがある。使う側は、起動後にゲストの `/run/kw-base` を
/// 読み、`upper=tmpfs`、`dev=/dev/wda`、`fstype=erofs` の行が全てあることを確かめる。読めないときも
/// 含めて、それ以外は失敗とみなす。
#[derive(Debug)]
pub struct Image {
    file: File,
    /// ファイルシステムの大きさ。ファイルのこれより後ろはゲストに見せない
    size: u64,
}

/// 起動に使えないイメージ
#[derive(Debug)]
pub enum ImageError {
    Io(io::Error),
    /// ディレクトリやパイプなど
    NotAFile,
    /// erofs ではないか、スーパーブロックが壊れている
    NotErofs,
    /// ボリュームラベルが `kwroot` ではない
    Label(String),
    /// ファイルが、ファイルシステムの大きさに足りない
    Truncated {
        expected: u64,
        actual: u64,
    },
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "イメージを読めない: {error}"),
            Self::NotAFile => write!(f, "イメージが通常のファイルではない"),
            Self::NotErofs => write!(f, "イメージが erofs ではないか、壊れている"),
            Self::Label(label) => {
                write!(f, "イメージのボリュームラベルが kwroot ではない: {label:?}")
            }
            Self::Truncated { expected, actual } => write!(
                f,
                "イメージが途中で切れている: {actual} バイト (必要なのは {expected})"
            ),
        }
    }
}

impl std::error::Error for ImageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ImageError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl Image {
    /// 読み取り専用で開いて検査する。パイプなどでも待たされない。
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ImageError> {
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        Self::new(file)
    }

    /// 開いてあるファイルを検査する。読み取り専用で開いた物を渡す ([`open`](Self::open))。以後は、この fd を `pread` で読むだけになる。
    pub fn new(file: File) -> Result<Self, ImageError> {
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(ImageError::NotAFile);
        }
        let mut superblock = [0; SUPERBLOCK_SIZE];
        file.read_exact_at(&mut superblock, SUPERBLOCK)
            .map_err(|error| match error.kind() {
                io::ErrorKind::UnexpectedEof => ImageError::NotErofs,
                _ => ImageError::Io(error),
            })?;
        let block_bits = superblock[BLOCK_BITS_AT];
        // カーネルが受け付けるブロックは、512 バイトからページの大きさまで
        if u32_at(&superblock, 0) != MAGIC || !(9..=12).contains(&block_bits) {
            return Err(ImageError::NotErofs);
        }
        let label = &superblock[LABEL_AT..LABEL_AT + LABEL.len()];
        if label != LABEL {
            let label = String::from_utf8_lossy(label);
            return Err(ImageError::Label(label.trim_end_matches('\0').to_owned()));
        }
        let size = u64::from(u32_at(&superblock, BLOCKS_AT)) << block_bits;
        if size < SUPERBLOCK + SUPERBLOCK_SIZE as u64 {
            return Err(ImageError::NotErofs);
        }
        if metadata.len() < size {
            return Err(ImageError::Truncated {
                expected: size,
                actual: metadata.len(),
            });
        }
        Ok(Self { file, size })
    }
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// カーネルに返すエラー
#[derive(Clone, Copy)]
#[repr(i32)]
enum Errno {
    Io = -5,
    Fault = -14,
    NoDevice = -19,
    Invalid = -22,
    ReadOnly = -30,
    NotSupported = -95,
}

impl From<OutOfRange> for Errno {
    fn from(_: OutOfRange) -> Self {
        Self::Fault
    }
}

fn reply(result: Result<(), Errno>) -> u32 {
    result.map_or_else(|errno| errno as i32 as u32, |()| 0)
}

impl Host {
    fn disk(&self, index: u32) -> Result<&Image, Errno> {
        self.image
            .as_ref()
            .filter(|_| index == 0)
            .ok_or(Errno::NoDevice)
    }

    fn block_info(&self, index: u32, info: u64) -> Result<(), Errno> {
        let size = self.disk(index)?.size;
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&size.to_le_bytes());
        bytes[8..12].copy_from_slice(&FLAG_READ_ONLY.to_le_bytes());
        bytes[12..].copy_from_slice(&(SECTOR as u32).to_le_bytes());
        Ok(self.memory.write(info, &bytes)?)
    }

    fn block_submit(&self, request: u64) -> Result<(), Errno> {
        let header: [u8; REQUEST_HEADER] = self.memory.read_array(request, 0)?;
        let image = self.disk(u32_at(&header, 0))?;
        match u32_at(&header, 4) {
            OP_READ => {}
            OP_WRITE | OP_DISCARD | OP_WRITE_ZEROES => return Err(Errno::ReadOnly),
            _ => return Err(Errno::NotSupported),
        }
        let (sector, bytes) = (u64_at(&header, 8), u64_at(&header, 16));
        let count = u32_at(&header, 24);
        if !(1..=MAX_SEGMENTS).contains(&count)
            || !(1..=MAX_REQUEST).contains(&bytes)
            || !bytes.is_multiple_of(SECTOR)
        {
            return Err(Errno::Invalid);
        }
        let start = sector.checked_mul(SECTOR).ok_or(Errno::Invalid)?;
        if start.checked_add(bytes).is_none_or(|end| end > image.size) {
            return Err(Errno::Invalid);
        }

        // 全てのセグメントを確かめてから、ゲストのメモリに書き始める
        let mut segments = [(0, 0); MAX_SEGMENTS as usize];
        let segments = &mut segments[..count as usize];
        let mut left = bytes;
        for (i, segment) in segments.iter_mut().enumerate() {
            // ヘッダーを読めたので、足してもあふれない
            let base = request + REQUEST_HEADER as u64;
            let raw: [u8; SEGMENT] = self.memory.read_array(base, i as u64)?;
            let (address, len) = (u64_at(&raw, 0), u64_at(&raw, 8));
            if len == 0 {
                return Err(Errno::Invalid);
            }
            left = left.checked_sub(len).ok_or(Errno::Invalid)?;
            self.memory.check(address, len)?;
            *segment = (address, len);
        }
        if left != 0 {
            return Err(Errno::Invalid);
        }

        let mut buffer = [0; CHUNK];
        let mut position = start;
        for &(address, len) in &*segments {
            let mut done = 0;
            while done < len {
                let chunk = &mut buffer[..(len - done).min(CHUNK as u64) as usize];
                if let Err(error) = image.file.read_exact_at(chunk, position) {
                    // ゲストには理由を伝えられないため、コンソールの末尾に残す
                    let text =
                        format!("[host] イメージの {position} バイト目を読めない: {error}\n");
                    self.handle.push_output(text.as_bytes());
                    return Err(Errno::Io);
                }
                self.memory.write(address + done, chunk)?;
                done += chunk.len() as u64;
                position += chunk.len() as u64;
            }
        }
        Ok(())
    }
}

host_functions! {
    /// カーネルは、エラーになるまで番号を順に試す。
    fn w2c_unkernel_wasm_driver_block_info(host: &Host, index: u32, info: u64) -> u32 {
        Ok(reply(host.block_info(index, info)))
    }

    fn w2c_unkernel_wasm_driver_block_submit(host: &Host, request: u64) -> u32 {
        Ok(reply(host.block_submit(request)))
    }

    /// 後から終わった要求を返す関数。`submit` で全て終わらせるため、いつもない。
    fn w2c_unkernel_wasm_driver_block_reap(_host: &Host) -> u64 {
        Ok(0)
    }
}
