//! 検証器の対象: 変えた機械語か任意のバイト列 → 検証器 → 通れば解釈器で動かす。機械語は実際には動かさないため、どちらの
//! CPU 用も、どちらのホストでも試せる。
//!
//! 解釈器は、検証器と復号を共有しない。x86_64 は iced-x86、aarch64 は [`a64`] の自前の表で読む。検証器が通した物に知らない
//! 命令があれば、失敗にする。
//!
//! 入力は次の順で、全てリトルエンディアン。足りない分は 0 になる。
//!
//! | バイト | 中身 |
//! | --- | --- |
//! | 0〜7 | ブロックの pc |
//! | 8〜15 | 初期状態を決める種 |
//! | 16〜17 | ゲストの命令の数 |
//! | 18〜19 | ホストにない拡張 |
//! | 20〜21 | 連結の番号の始まり |
//! | 22 | 1 命令ごとに引く版か (最下位のビット) |
//! | 23〜25 | `stubs`、`sites`、`links` の数 |
//! | 26〜31 | 使わない |
//! | 32〜 | `stubs` (位置、種類。2 バイトずつ)、`sites` (位置、命令。同じ)、`links` (位置の 4 バイトと pc)、機械語 |

mod a64;
mod edit;
#[cfg(test)]
mod native;
#[cfg(test)]
mod tests;
mod world;
mod x86;

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use sandbox_jit::fuzzing::verifier::{
    LinkRef, Site, Stub, StubRef, Translation, translate, verify,
};
use sandbox_jit::fuzzing::{Cpu, Rng, random_insn};

use edit::Program;
use world::{Guest, Outcome, Visible, World};

/// 機械語の長さの上限。長いブロックは、変換のファジングで試す
const MAX_CODE: usize = 4096;

pub const MAX_LEN: usize = 6000;

/// 1 つの入力で動かす、初期状態の数
const STATES: usize = 4;

const STUBS: [Stub; 7] = [
    Stub::Exit,
    Stub::Dispatch,
    Stub::Budget,
    Stub::LoopInterrupt,
    Stub::Miss,
    Stub::Step,
    Stub::Unlinked,
];

/// 検証器に渡した数と、通った数
static TRIED: AtomicU64 = AtomicU64::new(0);
static ACCEPTED: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Default, PartialEq)]
struct Input {
    pc: u64,
    seed: u64,
    missing: u16,
    first_slot: u16,
    translation: Translation,
}

impl Input {
    fn read(data: &[u8]) -> Self {
        let mut rest = data;
        let mut take = |size: usize| {
            let (head, tail) = rest.split_at(rest.len().min(size));
            rest = tail;
            let mut bytes = [0; 8];
            bytes[..head.len()].copy_from_slice(head);
            u64::from_le_bytes(bytes)
        };
        let (pc, seed) = (take(8), take(8));
        let [insns, missing, first_slot] = [(); 3].map(|()| take(2) as u16);
        let metered = take(1) & 1 == 1;
        let [stubs, sites, links] = [(); 3].map(|()| take(1) as usize);
        take(6);
        let mut pairs = |count: usize| -> Vec<(usize, usize)> {
            // 欄が足りなければ、付随情報ではなく、機械語がない物になる
            (0..count)
                .map(|_| (take(2) as usize, take(2) as usize))
                .collect()
        };
        let stubs = pairs(stubs).into_iter().map(|(at, kind)| StubRef {
            at,
            stub: STUBS[kind % STUBS.len()],
        });
        let stubs = stubs.collect();
        let sites = pairs(sites).into_iter().map(|(at, insn)| Site { at, insn });
        let sites = sites.collect();
        let links = (0..links).map(|_| LinkRef {
            at: take(4) as usize,
            pc: take(8),
        });
        let links = links.collect();
        Self {
            pc,
            seed,
            missing,
            first_slot,
            translation: Translation {
                code: rest[..rest.len().min(MAX_CODE)].to_vec(),
                insns: insns.into(),
                metered,
                stubs,
                sites,
                links,
            },
        }
    }

    /// 欄に入りきらなければ None
    fn write(&self) -> Option<Vec<u8>> {
        let translation = &self.translation;
        let Translation {
            stubs,
            sites,
            links,
            ..
        } = translation;
        let mut data = Vec::with_capacity(MAX_LEN);
        data.extend(self.pc.to_le_bytes());
        data.extend(self.seed.to_le_bytes());
        let insns = u16::try_from(translation.insns).ok()?;
        for half in [insns, self.missing, self.first_slot] {
            data.extend(half.to_le_bytes());
        }
        data.push(translation.metered.into());
        for count in [stubs.len(), sites.len(), links.len()] {
            data.push(u8::try_from(count).ok()?);
        }
        data.extend([0; 6]);
        let mut pair = |a: usize, b: usize| {
            for half in [a, b] {
                data.extend(u16::try_from(half).ok()?.to_le_bytes());
            }
            Some(())
        };
        for StubRef { at, stub } in stubs {
            pair(*at, STUBS.iter().position(|known| known == stub)?)?;
        }
        for Site { at, insn } in sites {
            pair(*at, *insn)?;
        }
        for LinkRef { at, pc } in links {
            data.extend(u32::try_from(*at).ok()?.to_le_bytes());
            data.extend(pc.to_le_bytes());
        }
        data.extend(&translation.code);
        (translation.code.len() <= MAX_CODE && data.len() <= MAX_LEN).then_some(data)
    }

    fn passes(&self, cpu: Cpu) -> bool {
        let translation = &self.translation;
        let first = u32::from(self.first_slot);
        let slots = first..first + translation.links.len() as u32;
        let (missing, metered) = (self.missing.into(), translation.metered);
        verify(cpu, missing, self.pc, translation, metered, slots).is_ok()
    }
}

/// 復号した 1 ブロック
enum Decoded {
    X86(x86::Program),
    A64(a64::Program),
}

impl Decoded {
    fn new(cpu: Cpu, translation: &Translation, missing: u64) -> Outcome<Self> {
        match cpu {
            Cpu::X86_64 => x86::Program::new(translation, missing).map(Self::X86),
            Cpu::Aarch64 => a64::Program::new(translation, missing).map(Self::A64),
        }
    }

    /// 使った命令
    #[cfg(test)]
    fn names(&self) -> Vec<String> {
        match self {
            Self::X86(program) => program.names().collect(),
            Self::A64(program) => program.names().collect(),
        }
    }

    fn run(&self, world: World, pc: u64) -> Outcome<Visible> {
        match self {
            Self::X86(program) => x86::Machine::new(program, world, pc).run(),
            Self::A64(program) => a64::Machine::new(program, world, pc).run(),
        }
    }
}

/// 検証器が通した物を解釈器で動かし、決まりを破れば理由を返す
fn judge(cpu: Cpu, input: &Input) -> Outcome {
    let translation = &input.translation;
    let decoded = Decoded::new(cpu, translation, input.missing.into())?;
    let mut rng = Rng(input.seed);
    for _ in 0..STATES {
        let (guest, secrets) = Guest::new(&mut rng, translation.insns);
        let noise = rng.next();
        let run = |secrets| {
            let first = input.first_slot.into();
            let world = World::new(cpu, &guest, secrets, translation, first, noise);
            decoded.run(world, input.pc)
        };
        let [first, second] = &secrets;
        let [first, second] = [run(first)?, run(second)?];
        if first != second {
            return Err(format!(
                "ホストの値が、ゲストの状態か進む道に現れた: {first:x?}\n{second:x?}"
            ));
        }
    }
    Ok(())
}

/// 対象の本体
pub fn check(cpu: Cpu, data: &[u8]) {
    let input = Input::read(data);
    TRIED.fetch_add(1, Relaxed);
    if !input.passes(cpu) {
        return;
    }
    ACCEPTED.fetch_add(1, Relaxed);
    if let Err(reason) = judge(cpu, &input) {
        panic!("検証器が、危ない機械語を通した: {reason}\n{input:x?}");
    }
}

/// 終わるときに、検証器を通った割合を出す。1 度だけ、始めに呼ぶ
pub fn set_up() {
    crate::jit::set_up();
    extern "C" fn report() {
        let [tried, accepted] = [&TRIED, &ACCEPTED].map(|count| count.load(Relaxed));
        eprintln!("検証器を通った入力: {accepted} / {tried}");
    }
    // SAFETY: 数を読んで書くだけの関数
    assert_eq!(unsafe { libc::atexit(report) }, 0);
}

/// 変換器の作った、短いブロック
fn translated(cpu: Cpu, rng: &mut Rng) -> Option<Input> {
    // 0 番地、続くページの境目、番地の終わり
    let page = rng.pick(&[0x40_0000, 0, 0x7f_ffff_f000, u64::MAX << 12]);
    let place = rng.pick(&[0x100, 0, 1015, rng.0 % 1015]);
    let pc = page + 4 * place;
    let missing = if rng.below(8) == 0 {
        rng.next() as u16 & 0x3ff
    } else {
        0
    };
    let words: Vec<_> = (0..1 + rng.below(5)).map(|_| word(rng)).collect();
    let first_slot = rng.pick(&[7, 0, 1000]);
    let metered = rng.below(3) == 0;
    let translation = translate(cpu, missing.into(), pc, &words, metered, first_slot.into())?;
    Some(Input {
        pc,
        seed: rng.next(),
        missing,
        first_slot,
        translation,
    })
}

/// 読み書きと、近くへの分岐を多くする
fn word(rng: &mut Rng) -> u32 {
    let registers = rng.next() as u32 & 0x1f_03ff;
    match rng.below(8) {
        // LDR、STR などの、距離のある形
        0 | 1 => 0x3900_0000 | rng.pick(&[0, 1, 2, 3]) << 30 | (rng.next() as u32 & 0xc0_0fff),
        // LDP、STP
        2 => 0xa900_0000 | rng.pick(&[0, 0x40_0000]) | rng.next() as u32 & 0x3f_ffff,
        // B.cond、CBZ
        3 => {
            let distance = (rng.below(9) as u32).wrapping_sub(3) & 0x7_ffff;
            rng.pick(&[0x5400_0000, 0xb400_0000]) | distance << 5 | registers & 15
        }
        _ => random_insn(rng),
    }
}

/// 変えた物を、検証器に通す回数の上限。通った物を選ぶため、割合が上がる
const ATTEMPTS: usize = 8;

/// libFuzzer の変異の代わり。`fallback` は、libFuzzer の元の変異
pub fn mutate(
    cpu: Cpu,
    data: &mut [u8],
    size: usize,
    max_size: usize,
    seed: u32,
    fallback: impl FnOnce(&mut [u8], usize, usize) -> usize,
) -> usize {
    let mut rng = Rng(seed.into());
    if rng.below(32) == 0 {
        return fallback(data, size, max_size);
    }
    let old = Input::read(&data[..size]);
    // 拒否された物をさらに変えても、ほとんど通らない
    let fresh = old.translation.code.is_empty()
        || rng.below(32) == 0
        || rng.below(4) != 0 && !old.passes(cpu);
    let base = if fresh {
        translated(cpu, &mut rng).unwrap_or(old)
    } else {
        old
    };
    let mut chosen = base.clone();
    // 拒否される物も、検証器のコードを広く通すために残す
    let attempts = if rng.below(4) == 0 { 1 } else { ATTEMPTS };
    let donor = (rng.below(2) == 0)
        .then(|| translated(cpu, &mut rng))
        .flatten();
    let donor = donor.map(|donor| Program::new(cpu, &donor.translation, 0));
    for _ in 0..attempts {
        let candidate = changed(cpu, &base, donor.as_ref(), &mut rng);
        if candidate.write().is_none() {
            continue;
        }
        let passes = candidate != base && candidate.passes(cpu);
        chosen = candidate;
        if passes {
            break;
        }
    }
    match chosen.write() {
        Some(written) if written.len() <= max_size => {
            data[..written.len()].copy_from_slice(&written);
            written.len()
        }
        _ => size,
    }
}

fn changed(cpu: Cpu, base: &Input, donor: Option<&Program>, rng: &mut Rng) -> Input {
    let mut input = base.clone();
    if rng.below(4) == 0 {
        input.seed = rng.next();
    }
    if rng.below(16) == 0 {
        match rng.below(3) {
            0 => input.missing ^= 1 << rng.below(10),
            1 => input.first_slot = rng.next() as u16,
            _ => input.pc = input.pc.wrapping_add(rng.pick(&[4, 4096, 1, u64::MAX - 3])),
        }
    }
    let mut program = Program::new(cpu, &input.translation, input.first_slot.into());
    for _ in 0..1 + rng.below(3) {
        program.change(donor, rng);
    }
    input.translation = program.finish();
    input
}
