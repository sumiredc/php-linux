//! JIT の対象: ゲストの命令 → 解読 → 変換 → 検証器。機械語は動かさない。
//!
//! 入力は次の順で、全てリトルエンディアン。足りない分は 0 になる。0 だけの物が、普通の設定になる。
//!
//! | バイト | 中身 ([`Block`]) |
//! | --- | --- |
//! | 0〜7 | ブロックのあるページ。下位 12 ビットは使わない |
//! | 8〜9 | ページの中の、最初の命令の番号 |
//! | 10〜11 | ゲストにない拡張 |
//! | 12〜13 | ホストにない拡張 |
//! | 14〜15 | 連結の番号の始まり (4 個ごと) |
//! | 16〜 | 命令の語 |

use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::time::Duration;

use sandbox_jit::fuzzing::{self, Block, Cpu, Made, Rng, random_insn};

use crate::alloc::peak_during;
use crate::usage::{cpu_time_during, stack_during};

const HEADER: usize = 16;

/// 入力の語の数の上限。1 つのブロックの 64 命令より多くして、変換できない語が混ざっても、長いブロックになるようにする
const MAX_WORDS: usize = 96;

pub const MAX_LEN: usize = HEADER + 4 * MAX_WORDS;

/// 変換器は、変換後の C が呼ぶホスト関数の中で動き、`sandbox-worker` は、そのために 64 KiB を残す
const MAX_STACK: usize = 64 << 10;

/// libFuzzer が、カバレッジと同じように見る数。機械語が 512 バイト長くなるごとに 1 つを埋め、長いブロックになる入力を残す。
/// 通った所だけでは、同じ命令が何個並んでも、新しい入力にならない
#[unsafe(link_section = "__libfuzzer_extra_counters")]
static LONGEST: Counters = Counters([const { AtomicU8::new(0) }; 256]);

/// libFuzzer は、8 バイトずつ 0 に戻す
#[repr(align(8))]
struct Counters([AtomicU8; 256]);

/// 一番長いブロックで約 3.6 MB
const MAX_HEAP: usize = 8 << 20;

/// 一番長いブロックで、普段は約 5 ms。混んだ PC でも誤って失敗しないよう、余裕を持たせる
const MAX_TIME: Duration = Duration::from_millis(200);

#[derive(Clone, Debug, Default, PartialEq)]
struct Input {
    page: u64,
    place: u16,
    absent: u16,
    missing: u16,
    link: u16,
    words: Vec<u32>,
}

impl Input {
    fn read(data: &[u8]) -> Self {
        let mut header = [0; HEADER];
        let (head, words) = data.split_at(data.len().min(HEADER));
        header[..head.len()].copy_from_slice(head);
        let half = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
        let words = words.as_chunks::<4>().0.iter().take(MAX_WORDS);
        Self {
            page: u64::from_le_bytes(*header.first_chunk().unwrap()),
            place: half(8),
            absent: half(10),
            missing: half(12),
            link: half(14),
            words: words.map(|word| u32::from_le_bytes(*word)).collect(),
        }
    }

    fn write(&self) -> Vec<u8> {
        let mut data = self.page.to_le_bytes().to_vec();
        for half in [self.place, self.absent, self.missing, self.link] {
            data.extend(half.to_le_bytes());
        }
        data.extend(self.words.iter().flat_map(|word| word.to_le_bytes()));
        data
    }
}

/// 1 度だけ、始めに呼ぶ。大きな領域を、毎回カーネルに返して取り直さないようにする (1 回の時間が約 3 割減る)
pub fn set_up() {
    // SAFETY: 他のスレッドはまだない。値を変えるだけ
    unsafe {
        assert_eq!(libc::mallopt(libc::M_MMAP_THRESHOLD, 16 << 20), 1);
        assert_eq!(libc::mallopt(libc::M_TRIM_THRESHOLD, 64 << 20), 1);
    }
}

/// 使った量
#[derive(Clone, Copy, Debug, Default)]
struct Used {
    stack: usize,
    heap: usize,
    time: Duration,
}

/// 対象の本体
pub fn check(cpu: Cpu, data: &[u8]) {
    let (made, _) = measure(cpu, &Input::read(data));
    if let Some(counter) = LONGEST.0.get(made.code / 512) {
        counter.store(1, Relaxed);
    }
}

fn measure(cpu: Cpu, input: &Input) -> (Made, Used) {
    let block = Block {
        page: input.page,
        place: input.place.into(),
        words: &input.words,
        absent: input.absent.into(),
        missing: input.missing.into(),
        link: 4 * usize::from(input.link),
    };
    let run = || {
        let (((made, stack), heap), time) =
            cpu_time_during(|| peak_during(|| stack_during(|| fuzzing::check(cpu, &block))));
        (made, Used { stack, heap, time })
    };
    let (made, mut used) = run();
    // ページの確保などで、たまに延びる。何度やっても遅い物だけを失敗にする
    for _ in 0..4 {
        if used.time > MAX_TIME {
            used.time = run().1.time;
        }
    }
    assert!(
        used.stack <= MAX_STACK && used.heap <= MAX_HEAP && used.time <= MAX_TIME,
        "上限を超えた: {used:?} {made:?}"
    );
    (made, used)
}

/// libFuzzer の変異の代わり。ビットを変えるだけでは、ほとんどの語が変換できない物になるため、命令の単位で変える。
/// `fallback` は、libFuzzer の元の変異
pub fn mutate(
    data: &mut [u8],
    size: usize,
    max_size: usize,
    seed: u32,
    fallback: impl FnOnce(&mut [u8], usize, usize) -> usize,
) -> usize {
    let mut rng = Rng(seed.into());
    if rng.below(16) == 0 || max_size < HEADER + 4 {
        return fallback(data, size, max_size);
    }
    let mut input = Input::read(&data[..size]);
    for _ in 0..1 + rng.below(4) {
        change(&mut input, &mut rng);
    }
    input.words.truncate(MAX_WORDS.min((max_size - HEADER) / 4));
    let written = input.write();
    data[..written.len()].copy_from_slice(&written);
    written.len()
}

fn change(input: &mut Input, rng: &mut Rng) {
    let words = &mut input.words;
    let count = words.len();
    if count == 0 {
        words.push(random_insn(rng));
        return;
    }
    let at = rng.below(count);
    // 近くの、続いた語
    let range = at..at + 1 + rng.below((count - at).min(16));
    match rng.below(16) {
        0..3 => words[at] = random_insn(rng),
        3..5 => words.insert(at, random_insn(rng)),
        5 => words.push(random_insn(rng)),
        // 長いブロックにする
        6 => {
            let more = rng.below(MAX_WORDS);
            words.extend((0..more).map(|_| random_insn(rng)));
        }
        7 => drop(words.drain(range)),
        8 => {
            let again = words[range].to_vec();
            words.splice(at..at, again);
        }
        // 同じ命令を並べて、機械語を長くする
        9 => {
            let word = words[at];
            if rng.below(2) == 0 {
                *words = vec![word; MAX_WORDS];
            } else {
                words.splice(at..at, std::iter::repeat_n(word, rng.below(MAX_WORDS)));
            }
        }
        10 => words.swap(at, rng.below(count)),
        // 他の命令と同じレジスタにする
        11 | 12 => {
            let [from, to] = [0, 0].map(|_| rng.pick(&[0, 5, 10, 16]));
            let register = words[rng.below(count)] >> from & 31;
            words[at] = words[at] & !(31 << to) | register << to;
        }
        13 => words[at] ^= 1 << rng.below(32),
        14 => words.insert(at, near_branch(at, count, rng)),
        _ => change_settings(input, rng),
    }
}

/// `at` 番目から、同じブロックの前後の命令への条件分岐
fn near_branch(at: usize, count: usize, rng: &mut Rng) -> u32 {
    let distance = (rng.below(count + 2) as u32).wrapping_sub(at as u32);
    let register = rng.below(32) as u32;
    if rng.below(3) == 0 {
        // TBZ、TBNZ
        let bit = (rng.next() as u32) & 0x81f8_0000;
        return 0x3600_0000 | bit | (distance & 0x3fff) << 5 | register;
    }
    let form = rng.pick(&[0x5400_0000, 0x3400_0000, 0x3500_0000, 0xb400_0000]);
    // B.cond のビット 4 は 0
    let low = if form == 0x5400_0000 { 15 } else { 31 };
    form | (distance & 0x7_ffff) << 5 | register & low
}

fn change_settings(input: &mut Input, rng: &mut Rng) {
    /// ゲストの番地の終わりと、符号や上位 8 ビットの境目
    const PAGES: [u64; 8] = [
        0,
        0x40_0000,
        (1 << 48) - 4096,
        1 << 48,
        1 << 55,
        1 << 63 | ((1 << 48) - 4096),
        1 << 63,
        u64::MAX,
    ];
    let random = rng.next();
    match rng.below(8) {
        0 => input.page = rng.pick(&PAGES),
        1 => input.page = random >> rng.below(64),
        2 => input.place = rng.pick(&[0, 1, 1023, random as u16 % 1024]),
        3 => input.link = rng.pick(&[0, u16::MAX, random as u16]),
        // 拡張は、1 つだけない物と、いくつもない物。欠陥が、特定の拡張と命令の組でしか出ないため、多めに試す
        _ => {
            let bits = rng.pick(&[0, 1 << (random % 10), random as u16 & 0x3ff]);
            if rng.below(2) == 0 {
                input.absent = bits;
            } else {
                input.missing = bits;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    /// カバレッジを見ずに、変異だけで作る入力の列。時々、始めからやり直す
    fn generated(seed: u64) -> impl Iterator<Item = Input> {
        let mut rng = Rng(seed);
        let mut data = vec![0; MAX_LEN];
        let mut size = 0;
        std::iter::repeat_with(move || {
            if rng.below(64) == 0 {
                size = 0;
            }
            size = mutate(&mut data, size, MAX_LEN, rng.next() as u32, |_, size, _| {
                size
            });
            Input::read(&data[..size])
        })
    }

    #[test]
    fn inputs_are_read_back() {
        for input in generated(1).take(200) {
            assert_eq!(Input::read(&input.write()), input);
        }
    }

    /// 変異で作った物が、両方の CPU で通り、使う量が上限より十分小さい
    #[test]
    fn generated_blocks_pass() {
        for cpu in [Cpu::X86_64, Cpu::Aarch64] {
            let (mut longest, mut most) = (Made::default(), Used::default());
            for input in generated(2).take(300) {
                let (made, used) = measure(cpu, &input);
                longest.insns = longest.insns.max(made.insns);
                longest.code = longest.code.max(made.code);
                most.stack = most.stack.max(used.stack);
                most.heap = most.heap.max(used.heap);
                most.time = most.time.max(used.time);
            }
            println!("{cpu:?}: {longest:?} {most:?}");
            assert_eq!(longest.insns, 64);
            assert!(most.stack > 256 && most.heap > 0);
        }
    }

    /// 種は、一番長い機械語になる命令を並べた物だけを置く。どの命令かを、変異で見つけるには時間がかかる
    #[test]
    fn the_longest_blocks_are_seeds() {
        for (cpu, target, word, least) in [
            // SQRDMULH V28.8H, V11.8H, V14.H[2]
            (Cpu::X86_64, "jit_translate_x86_64", 0x4f6e_d17c, 70_000),
            // STLXP W30, X18, X26, [X25]
            (Cpu::Aarch64, "jit_translate_aarch64", 0xc83e_eb32, 13_000),
        ] {
            let input = Input {
                // 即値が一番長くなる番地
                page: 1 << 63 | ((1 << 48) - 4096),
                words: vec![word; 64],
                ..Input::default()
            };
            let (made, _) = measure(cpu, &input);
            assert!(made.code > least, "{cpu:?}: {made:?}");
            let path = format!("{}/seeds/{target}/longest", env!("CARGO_MANIFEST_DIR"));
            if std::env::var_os("UPDATE_SEEDS").is_some() {
                std::fs::write(&path, input.write()).unwrap();
            }
            assert_eq!(std::fs::read(&path).unwrap(), input.write(), "{path}");
        }
    }

    /// 解読が、決まったビットを読み飛ばさない。`ALL_WORDS` を付けると、全ての語で確かめる (`--release` で約 10 分)
    #[test]
    fn no_bit_is_ignored() {
        if std::env::var_os("ALL_WORDS").is_some() {
            (0..=u32::MAX).for_each(fuzzing::check_word);
        }
        // システム命令は、変異では少ない
        (0xd500_0000..0xd540_0000)
            .step_by(61)
            .for_each(fuzzing::check_word);
        // ベクトルの読み書き、リテラルの PRFM、汎用レジスタの読み書きと PRFM
        for (first, last) in [
            (0x3c00_0000, 0x3dff_ffff),
            (0xd800_0000, 0xd8ff_ffff),
            (0xf800_0000, 0xf9ff_ffff),
        ] {
            (first..=last).step_by(4099).for_each(fuzzing::check_word);
        }
        let mut rng = Rng(3);
        (0..30_000).for_each(|_| fuzzing::check_word(random_insn(&mut rng)));
    }

    /// 命令の種類。[`fuzzing::describe`] から、レジスタの番号や即値を除いた物
    fn kind(word: u32) -> Option<String> {
        let insn = fuzzing::describe(word)?;
        let mut kind = String::new();
        let mut field = "";
        let names = insn.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        for name in names.filter(|name| !name.is_empty()) {
            let is_value =
                name.starts_with(|c: char| c.is_ascii_digit()) || ["X", "Zr", "Sp"].contains(&name);
            if !is_value || ["size", "count", "container"].contains(&field) {
                kind.push_str(name);
                kind.push(' ');
            }
            field = name;
        }
        Some(kind)
    }

    /// 変異が選ぶ語に、解読できる全ての種類の命令がある。`--release -- --ignored --nocapture` で約 2 分
    #[test]
    #[ignore = "時間がかかる。変異か解読を変えたときに動かす"]
    fn every_kind_is_generated() {
        const COUNT: u32 = 10_000_000;
        // レジスタの番号は、意味が変わりうる物だけにする
        let mut all = BTreeSet::new();
        for rd in [0, 1, 8, 16, 24, 31] {
            for rn in [0, 2, 31] {
                all.extend((0..1 << 22).filter_map(|high| kind(high << 10 | rn << 5 | rd)));
            }
        }
        let mut made = BTreeMap::<_, u32>::new();
        let mut rng = Rng(4);
        for _ in 0..COUNT {
            let kind = kind(random_insn(&mut rng)).expect("解読できる");
            *made.entry(kind).or_default() += 1;
        }
        let missing: Vec<_> = all
            .iter()
            .filter(|kind| !made.contains_key(*kind))
            .collect();
        println!("{} 種類のうち、作らなかった物: {missing:#?}", all.len());
        let mut rare: Vec<_> = made
            .into_iter()
            .map(|(kind, count)| (count, kind))
            .collect();
        rare.sort();
        println!("{COUNT} 語のうち、少ない物: {:#?}", &rare[..5]);
        assert!(missing.is_empty());
    }
}
