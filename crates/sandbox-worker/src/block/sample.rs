//! テストとファジングで使うイメージ。

use std::io::Write;
use std::os::fd::FromRawFd;
use std::sync::OnceLock;

use super::*;

pub(super) const BLOCK: u64 = 4096;
const BLOCKS: u64 = 160;
pub(crate) const SIZE: u64 = BLOCK * BLOCKS;

pub(super) fn file(content: &[u8]) -> File {
    // SAFETY: 名前は NUL で終わる
    let fd = unsafe { libc::memfd_create(c"image".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    // SAFETY: 今作った fd で、他に持つ者はいない
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(content).unwrap();
    file
}

/// セクターごとに中身が違う、スーパーブロックだけが正しいイメージ
pub(super) fn content() -> Vec<u8> {
    let mut content: Vec<u8> = (0..SIZE).map(|i| (i / SECTOR * 7 + i) as u8).collect();
    let superblock = &mut content[SUPERBLOCK as usize..][..SUPERBLOCK_SIZE];
    superblock.fill(0);
    superblock[..4].copy_from_slice(&MAGIC.to_le_bytes());
    superblock[BLOCK_BITS_AT] = 12;
    superblock[BLOCKS_AT..BLOCKS_AT + 4].copy_from_slice(&(BLOCKS as u32).to_le_bytes());
    superblock[LABEL_AT..LABEL_AT + 16].copy_from_slice(LABEL);
    content
}

#[cfg(test)]
pub(super) fn image() -> Image {
    Image::new(file(&content())).unwrap()
}

/// 何度も使う、[`content`] と同じ中身のイメージ。後ろに、ゲストに見せてはならない部分が続く。`broken` なら、検査の後で
/// ファイルが半分に切り詰められている。
pub(crate) fn shared(broken: bool) -> Image {
    static FILES: OnceLock<[File; 2]> = OnceLock::new();
    let files = FILES.get_or_init(|| {
        let whole = file(&[content(), vec![0xee; SIZE as usize]].concat());
        let half = file(&content()[..SIZE as usize / 2]);
        [whole, half]
    });
    Image {
        file: files[usize::from(broken)].try_clone().unwrap(),
        size: SIZE,
    }
}

/// イメージの `position` からの内容と同じか
pub(crate) fn is_content(position: usize, data: &[u8]) -> bool {
    static CONTENT: OnceLock<Vec<u8>> = OnceLock::new();
    CONTENT.get_or_init(content)[position..].starts_with(data)
}
