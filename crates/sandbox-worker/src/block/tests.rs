//! カーネルの代わりに、ホスト関数を直接呼ぶ。

use std::io::Write;
use std::os::fd::FromRawFd;

use super::*;
use crate::handle::Handle;
use crate::memory::Memory;
use crate::wasi::Wasi;

const BLOCK: u64 = 4096;
const BLOCKS: u64 = 160;
const SIZE: u64 = BLOCK * BLOCKS;

const MEMORY: u64 = 32 * 65536;
const REQUEST_AT: u64 = 0;
const DATA_AT: u64 = 0x1_0000;

/// ホストに見せる値と同じエラー番号
const EIO: i32 = -5;
const EFAULT: i32 = -14;
const ENODEV: i32 = -19;
const EINVAL: i32 = -22;
const EROFS: i32 = -30;
const EOPNOTSUPP: i32 = -95;

fn file(content: &[u8]) -> File {
    // SAFETY: 名前は NUL で終わる
    let fd = unsafe { libc::memfd_create(c"image".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    // SAFETY: 今作った fd で、他に持つ者はいない
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(content).unwrap();
    file
}

/// セクターごとに中身が違う、スーパーブロックだけが正しいイメージ
fn content() -> Vec<u8> {
    let mut content: Vec<u8> = (0..SIZE).map(|i| (i / SECTOR * 7 + i) as u8).collect();
    let superblock = &mut content[SUPERBLOCK as usize..][..SUPERBLOCK_SIZE];
    superblock.fill(0);
    superblock[..4].copy_from_slice(&MAGIC.to_le_bytes());
    superblock[BLOCK_BITS_AT] = 12;
    superblock[BLOCKS_AT..BLOCKS_AT + 4].copy_from_slice(&(BLOCKS as u32).to_le_bytes());
    superblock[LABEL_AT..LABEL_AT + 16].copy_from_slice(LABEL);
    content
}

/// スーパーブロックの `at` から書き換えたイメージを検査する。
fn check(at: usize, bytes: &[u8]) -> Result<Image, ImageError> {
    let mut content = content();
    content[SUPERBLOCK as usize + at..][..bytes.len()].copy_from_slice(bytes);
    Image::new(file(&content))
}

fn host(image: Option<Image>) -> Host {
    let pages = MEMORY / 65536;
    let mut host = Host::new(
        Memory::new(pages, pages).unwrap(),
        Handle::new().unwrap(),
        Wasi::new(Vec::new(), Vec::new()),
    );
    host.image = image;
    host
}

pub(crate) fn image() -> Image {
    Image::new(file(&content())).unwrap()
}

fn host_with_image() -> Host {
    host(Some(image()))
}

struct Request {
    device: u32,
    op: u32,
    sector: u64,
    bytes: u64,
    count: u32,
    segments: Vec<(u64, u64)>,
}

impl Request {
    fn read(sector: u64, segments: &[(u64, u64)]) -> Self {
        Self {
            device: 0,
            op: OP_READ,
            sector,
            bytes: segments.iter().map(|(_, len)| len).sum(),
            count: segments.len() as u32,
            segments: segments.to_vec(),
        }
    }

    fn submit_at(&self, host: &Host, address: u64) -> i32 {
        let mut raw = Vec::new();
        raw.extend(self.device.to_le_bytes());
        raw.extend(self.op.to_le_bytes());
        raw.extend(self.sector.to_le_bytes());
        raw.extend(self.bytes.to_le_bytes());
        raw.extend(self.count.to_le_bytes());
        raw.extend(0_u32.to_le_bytes());
        for (address, len) in &self.segments {
            raw.extend(address.to_le_bytes());
            raw.extend(len.to_le_bytes());
        }
        host.memory.write(address, &raw).unwrap();
        submit(host, address)
    }

    fn submit(&self, host: &Host) -> i32 {
        self.submit_at(host, REQUEST_AT)
    }
}

fn submit(host: &Host, address: u64) -> i32 {
    // SAFETY: host は生きている
    unsafe { w2c_unkernel_wasm_driver_block_submit(host, address) as i32 }
}

fn info(host: &Host, index: u32, address: u64) -> i32 {
    // SAFETY: host は生きている
    unsafe { w2c_unkernel_wasm_driver_block_info(host, index, address) as i32 }
}

fn data(host: &Host, address: u64, len: u64) -> Vec<u8> {
    let mut data = vec![0; len as usize];
    host.memory.read(address, &mut data).unwrap();
    data
}

#[test]
fn image_is_checked_before_boot() {
    assert_eq!(check(0, &[]).unwrap().size, SIZE);
    assert!(matches!(check(0, &[0]), Err(ImageError::NotErofs)));
    for bits in [0, 8, 13, 255] {
        let result = check(BLOCK_BITS_AT, &[bits]);
        assert!(matches!(result, Err(ImageError::NotErofs)), "{result:?}");
    }
    let result = check(BLOCKS_AT, &0_u32.to_le_bytes());
    assert!(matches!(result, Err(ImageError::NotErofs)), "{result:?}");

    for label in [
        *b"kwdata\0\0\0\0\0\0\0\0\0\0",
        *b"kwroot2\0\0\0\0\0\0\0\0\0",
        *b"KWROOT\0\0\0\0\0\0\0\0\0\0",
        // ゲストは NUL を取り除いて比べるが、ここでは認めない
        *b"kw\0root\0\0\0\0\0\0\0\0\0",
        [0; 16],
        [0xff; 16],
    ] {
        let result = check(LABEL_AT, &label);
        assert!(matches!(result, Err(ImageError::Label(_))), "{result:?}");
    }

    let short = |len: u64| Image::new(file(&content()[..len as usize]));
    for len in [0, 1, SUPERBLOCK, SUPERBLOCK + 127] {
        assert!(matches!(short(len), Err(ImageError::NotErofs)), "{len}");
    }
    for len in [SUPERBLOCK + 128, SIZE - 1] {
        match short(len) {
            Err(ImageError::Truncated { expected, actual }) => {
                assert_eq!((expected, actual), (SIZE, len));
            }
            result => panic!("{result:?}"),
        }
    }
    let result = check(BLOCKS_AT, &u32::MAX.to_le_bytes());
    assert!(
        matches!(result, Err(ImageError::Truncated { .. })),
        "{result:?}"
    );

    assert!(matches!(Image::open("/"), Err(ImageError::NotAFile)));
    let fifo = std::env::temp_dir().join(format!("php-linux-fifo-{}", std::process::id()));
    let path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    // SAFETY: path は NUL で終わる文字列
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let result = Image::open(&fifo);
    std::fs::remove_file(&fifo).unwrap();
    assert!(matches!(result, Err(ImageError::NotAFile)));
    assert!(matches!(Image::open(&fifo), Err(ImageError::Io(_))));
    let write_only = File::options().write(true).open("/dev/null").unwrap();
    assert!(matches!(Image::new(write_only), Err(ImageError::NotAFile)));
}

#[test]
fn bytes_after_the_file_system_are_hidden() {
    let mut content = content();
    content.extend([0xaa; 1000]);
    let host = host(Some(Image::new(file(&content)).unwrap()));
    let last = SIZE / SECTOR - 1;
    assert_eq!(Request::read(last, &[(DATA_AT, 512)]).submit(&host), 0);
    let request = Request::read(last + 1, &[(DATA_AT, 512)]);
    assert_eq!(request.submit(&host), EINVAL);
}

#[test]
fn one_read_only_disk_is_reported() {
    let host = host_with_image();
    assert_eq!(info(&host, 0, 100), 0);
    let expected = [&SIZE.to_le_bytes()[..], &[1, 0, 0, 0], &[0, 2, 0, 0]].concat();
    assert_eq!(data(&host, 100, 16), expected);
    assert_eq!(info(&host, 1, 100), ENODEV);
    assert_eq!(info(&host, u32::MAX, 100), ENODEV);
    for address in [MEMORY - 15, MEMORY, 1 << 32, u64::MAX] {
        assert_eq!(info(&host, 0, address), EFAULT);
    }
    // SAFETY: host は生きている
    assert_eq!(
        unsafe { w2c_unkernel_wasm_driver_block_reap(&host) },
        0,
        "後から終わる要求はない"
    );
}

#[test]
fn without_an_image_there_is_no_disk() {
    let host = host(None);
    assert_eq!(info(&host, 0, 100), ENODEV);
    assert_eq!(Request::read(0, &[(DATA_AT, 512)]).submit(&host), ENODEV);
}

#[test]
fn segments_are_filled_in_order() {
    let host = host_with_image();
    let content = content();
    // 1 回に写す量より大きい物、小さい物、順番が逆の物
    let segments = [
        (DATA_AT + 0x2_0000, 40_000),
        (DATA_AT, 4096),
        (DATA_AT + 0x1_0000, 960),
    ];
    let request = Request::read(3, &segments);
    assert_eq!(request.submit(&host), 0);
    let mut position = 3 * SECTOR as usize;
    for (address, len) in segments {
        let expected = &content[position..position + len as usize];
        assert!(data(&host, address, len) == expected, "{address:#x}");
        // 隣には書かない
        assert_eq!(data(&host, address + len, 8), [0; 8]);
        position += len as usize;
    }
}

#[test]
fn the_largest_request_is_served() {
    let host = host_with_image();
    let segments: Vec<_> = (0..128).map(|i| (DATA_AT + i * 8192, 4096)).collect();
    // メモリの終わりちょうどに収まる要求
    let request = Request::read(0, &segments);
    let end = MEMORY - (REQUEST_HEADER + 128 * SEGMENT) as u64;
    assert_eq!(request.submit_at(&host, end), 0);
    let content = content();
    for (i, (address, len)) in segments.into_iter().enumerate() {
        assert!(data(&host, address, len) == content[i * 4096..][..4096]);
    }
}

#[test]
fn writes_are_refused() {
    let host = host_with_image();
    for (op, expected) in [
        (OP_WRITE, EROFS),
        (OP_DISCARD, EROFS),
        (OP_WRITE_ZEROES, EROFS),
        // 書き込みのキャッシュはないと伝えてあるため、flush は届かない
        (2, EOPNOTSUPP),
        (5, EOPNOTSUPP),
        (u32::MAX, EOPNOTSUPP),
    ] {
        let mut request = Request::read(0, &[(DATA_AT, 512)]);
        request.op = op;
        assert_eq!(request.submit(&host), expected, "{op}");
    }
    let mut stored = vec![0; SIZE as usize];
    let image = host.image.as_ref().unwrap();
    image.file.read_exact_at(&mut stored, 0).unwrap();
    assert!(stored == content());
}

#[test]
fn malformed_requests_write_nothing() {
    let host = host_with_image();
    let good = || Request::read(8, &[(DATA_AT, 4096), (DATA_AT + 8192, 4096)]);
    let refuse = |expected: i32, change: &dyn Fn(&mut Request)| {
        let mut request = good();
        change(&mut request);
        assert_eq!(request.submit(&host), expected);
        assert!(data(&host, DATA_AT, 3 * 4096) == [0; 3 * 4096]);
    };
    refuse(ENODEV, &|r| r.device = 1);
    refuse(ENODEV, &|r| r.device = u32::MAX);
    // セグメントの数
    refuse(EINVAL, &|r| r.count = 0);
    refuse(EINVAL, &|r| r.count = 129);
    refuse(EINVAL, &|r| r.count = u32::MAX);
    // 長さの合計と合わない
    refuse(EINVAL, &|r| r.count = 1);
    refuse(EINVAL, &|r| r.count = 3);
    refuse(EINVAL, &|r| r.bytes = 4096);
    refuse(EINVAL, &|r| r.bytes = 8192 + 512);
    refuse(EINVAL, &|r| r.segments[1].1 = u64::MAX - 4095);
    refuse(EINVAL, &|r| (r.segments[0].1, r.segments[1].1) = (0, 8192));
    // 要求の長さ
    refuse(EINVAL, &|r| r.bytes = 0);
    refuse(EINVAL, &|r| r.bytes = u64::MAX);
    refuse(EINVAL, &|r| {
        r.bytes = 8191;
        r.segments[1].1 = 4095;
    });
    refuse(EINVAL, &|r| {
        r.bytes = MAX_REQUEST + 512;
        r.segments[1].1 = MAX_REQUEST + 512 - 4096;
    });
    // 位置
    refuse(EINVAL, &|r| r.sector = SIZE / SECTOR - 15);
    refuse(EINVAL, &|r| r.sector = SIZE / SECTOR);
    refuse(EINVAL, &|r| r.sector = u64::MAX);
    // 掛け算と足し算のどちらも、桁があふれると小さな値に戻る位置
    refuse(EINVAL, &|r| r.sector = 1 << 55);
    refuse(EINVAL, &|r| r.sector = (1 << 55) - 8);
    // ゲストのポインタ。後ろのセグメントだけが不正でも、前の分を書かない
    for address in [MEMORY - 4095, MEMORY, 1 << 32, u64::MAX - 4095, u64::MAX] {
        refuse(EFAULT, &|r| r.segments[1].0 = address);
    }

    // 上位を捨てると、直前の正しい要求を指す位置も含める
    assert_eq!(good().submit(&host), 0);
    for address in [MEMORY - 31, MEMORY, 1 << 32, u64::MAX - 31, u64::MAX] {
        assert_eq!(submit(&host, address), EFAULT);
    }
    // ヘッダーは読めるが、セグメントの並びがメモリからはみ出す
    let mut header = [0; REQUEST_HEADER];
    header[16..24].copy_from_slice(&512_u64.to_le_bytes());
    header[24] = 1;
    host.memory.write(MEMORY - 40, &header).unwrap();
    assert_eq!(submit(&host, MEMORY - 40), EFAULT);

    assert_eq!(good().submit(&host), 0);
}

#[test]
fn a_file_cut_while_running_is_a_read_error() {
    let host = host_with_image();
    let image = host.image.as_ref().unwrap();
    image.file.set_len(BLOCK + 100).unwrap();
    let request = |sector| Request::read(sector, &[(DATA_AT, 512)]);
    assert_eq!(request(0).submit(&host), 0);
    // 途中までしか読めない所と、全く読めない所
    assert_eq!(request(BLOCK / SECTOR).submit(&host), EIO);
    assert_eq!(request(BLOCK / SECTOR + 1).submit(&host), EIO);
    let console = String::from_utf8(host.handle.console_tail()).unwrap();
    assert!(
        console.contains("[host] イメージの 4096 バイト目"),
        "{console}"
    );
}

#[test]
fn a_host_read_failure_is_a_read_error() {
    let mut image = Image::new(file(&content())).unwrap();
    // 読み取り用でない fd では、pread が失敗する
    image.file = File::options().write(true).open("/dev/null").unwrap();
    let host = host(Some(image));
    assert_eq!(Request::read(0, &[(DATA_AT, 512)]).submit(&host), EIO);
}
