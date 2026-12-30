//! 検証器を通った物を解釈し、隔離が保たれることを確かめる。機械語を 1〜3 か所変えた変種に使う。
//!
//! 検証器とは別に、本物の値と、ホストの値かの印を追う。番地になる計算の他は、値を適当に決める。条件分岐では、予測が外れた
//! 側も少しだけ進み、触る番地だけを確かめる。

use super::super::super::translate::tests::random_insn;
use super::super::super::translate::uses;
use super::*;
use crate::insn::{LogicOp, Shape, Structure};
use crate::state::link_index;

const BASE: u64 = 0x5500_0000_0000;
const INTERRUPT: u64 = 0x5600_0000_0000;
const VECTORS: u64 = 0x5700_0000_0000;
const CODE: u64 = 0x5800_0000_0000;
const TARGETS: u64 = 0x5900_0000_0000;
const PAGES: u64 = 0x5a00_0000_0000;
const GIVEN: i64 = 1000;

/// 印。CBZ と CBNZ だけは、比較の結果に使える
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Mark {
    Guest,
    Compared,
    Host,
}

type Cell = (u64, Mark);

/// ゲストの番地の空間。4 ページのうち、`page` 番目の種類は `kinds` による
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Missing,
    ReadOnly,
    Writable,
}

struct Input {
    registers: [u64; 32],
    /// (ゲストのページ番号、種類、組の何番目か)
    pages: [(u64, Kind, usize); 4],
    interrupt: bool,
}

impl Input {
    fn random(rng: &mut Rng) -> Self {
        let kinds = [
            Kind::Missing,
            Kind::ReadOnly,
            Kind::Writable,
            Kind::Writable,
        ];
        // 続いた 2 ページと、同じ組の 2 ページ
        let numbers = [0x400, 0x401, 0x800, 0xffff_ffff];
        let pages = std::array::from_fn(|at| (numbers[at], rng.pick(&kinds), rng.below(2)));
        let registers = std::array::from_fn(|_| {
            let page = rng.pick(&numbers) << 12;
            match rng.below(4) {
                0 => rng.next() >> rng.below(64),
                1 => page + 4096 - rng.below(72) as u64,
                2 => page + 64 * rng.below(64) as u64,
                _ => page + rng.below(4096) as u64,
            }
        });
        Self {
            registers,
            pages,
            interrupt: rng.below(4) == 0,
        }
    }

    /// `way` 番目の項目。`write` なら書き込みの半分
    fn entry(&self, set: u64, way: u64, write: bool) -> (u64, u64) {
        let found = self
            .pages
            .iter()
            .enumerate()
            .find(|(_, (number, kind, at))| {
                let usable = *kind == Kind::Writable || !write && *kind == Kind::ReadOnly;
                usable && number % 1024 == set && *at as u64 == way
            });
        // ホストのページは、4096 に揃っていないこともある
        found.map_or((u64::MAX, 0), |(at, (number, ..))| {
            (*number, PAGES + 0x1_0000 * at as u64 + 0x230)
        })
    }
}

#[derive(Clone)]
struct Machine {
    registers: [Cell; 31],
    /// V レジスタの印。V8 から後は、呼び出し側の物
    vectors: [Mark; 32],
    /// 残り
    left: i64,
    at: usize,
}

struct Run<'a> {
    translation: &'a Translation,
    input: &'a Input,
    words: Vec<u32>,
    random: Rng,
    /// 予測の外れた側
    speculative: bool,
}

type Outcome<T = ()> = Result<T, String>;

impl Run<'_> {
    fn read(&self, machine: &Machine, reg: Reg) -> Cell {
        match reg {
            Reg::X(25) => (BASE, Mark::Host),
            Reg::X(26) => (machine.left as u64, Mark::Host),
            Reg::X(number) => machine.registers[usize::from(number)],
            Reg::Zr => (0, Mark::Guest),
            Reg::Sp => (0x5f00_0000_0000, Mark::Host),
        }
    }

    fn write(&self, machine: &mut Machine, reg: Reg, value: Cell) -> Outcome {
        match reg {
            Reg::X(26) => machine.left = value.0 as i64,
            Reg::Zr => {}
            Reg::X(number) if holds_guest(reg) || SCRATCH.contains(&reg) => {
                if holds_guest(reg) && value.1 != Mark::Guest && !self.speculative {
                    return Err(format!("{reg:?} にホストの値"));
                }
                machine.registers[usize::from(number)] = value;
            }
            _ => return Err(format!("{reg:?} に書く")),
        }
        Ok(())
    }

    /// `address` から読む。`bytes` は、レジスタ 1 つ分
    fn load(&mut self, address: u64, bytes: u64) -> Outcome<Cell> {
        let offset = address.wrapping_sub(BASE) as i64;
        if (-256..1 << 24).contains(&offset) {
            return self.load_state(offset, bytes);
        }
        if address == INTERRUPT && bytes == 4 {
            return Ok((self.input.interrupt.into(), Mark::Compared));
        }
        self.reach(address, bytes, false)?;
        Ok((self.random.next() >> (64 - 8 * bytes), Mark::Guest))
    }

    fn load_state(&mut self, offset: i64, bytes: u64) -> Outcome<Cell> {
        if bytes != 8 {
            return Err(format!("状態の {offset} の一部"));
        }
        let is = |field: i32| offset == i64::from(field);
        let tlb = offset - i64::from(state::TLB);
        if (0..1 << 16).contains(&tlb) && tlb % 8 == 0 {
            let (set, way) = (tlb as u64 / 64, tlb as u64 / 32 % 2);
            let (tag, page) = self.input.entry(set, way, tlb % 32 >= 16);
            return Ok((if tlb % 16 == 0 { tag } else { page }, Mark::Host));
        }
        let index = offset / 8 - i64::from(link_index(0));
        if index >= 0 && index % 2 == 0 && offset % 8 == 0 {
            let links = self.translation.links.len() as i64;
            return if index / 2 < links {
                Ok((TARGETS + index as u64 / 2, Mark::Host))
            } else {
                Err(format!("他のブロックの連結 {}", index / 2))
            };
        }
        if is(state::INTERRUPT_WORD) {
            return Ok((INTERRUPT, Mark::Host));
        }
        if is(state::VECTOR_REGISTERS) {
            return Ok((VECTORS, Mark::Host));
        }
        if is(state::COUNTER) {
            // 残りを引くと、ゲストの値になる
            return Ok((0x7000_0000_0000, Mark::Host));
        }
        if let Some(slot) = guest_slot(offset) {
            return Ok((self.input.registers[slot], Mark::Guest));
        }
        Err(format!("状態の {offset} を読む"))
    }

    fn store(&mut self, address: u64, bytes: u64, value: Cell) -> Outcome {
        if value.1 != Mark::Guest && !self.speculative {
            return Err(format!("{address:#x} にホストの値を書く"));
        }
        let offset = address.wrapping_sub(BASE) as i64;
        if bytes == 8 && guest_slot(offset).is_some() {
            return Ok(());
        }
        self.reach(address, bytes, true)
    }

    /// 触ってよいゲストの所か。予測の外れた側では、使えるページの直後の 64 バイトと、番地 0 からの 4096 + 64 バイトも許す
    fn reach(&self, address: u64, bytes: u64, write: bool) -> Outcome {
        let end = address.wrapping_add(bytes);
        if address >= VECTORS && end <= VECTORS + 512 {
            return Ok(());
        }
        let beyond = if self.speculative { 64 } else { 0 };
        let mut entries = self.input.pages.iter().flat_map(|(number, _, way)| {
            [false, true].map(|half| (half, self.input.entry(number % 1024, *way as u64, half).1))
        });
        let inside = entries.any(|(half, page)| {
            page != 0
                && (half || !write || self.speculative)
                && address >= page
                && end <= page + 4096 + beyond
        });
        if inside || self.speculative && address < end && end <= 4096 + beyond {
            return Ok(());
        }
        let kind = if write { "書く" } else { "読む" };
        Err(format!("{address:#x} の {bytes} バイトを{kind}"))
    }

    fn operand(&self, machine: &Machine, operand: Operand) -> Cell {
        let extended = |value: u64, extend: Extend| {
            let unused = 64 - (8 << extend.size);
            if extend.signed {
                ((value << unused) as i64 >> unused) as u64
            } else {
                value << unused >> unused
            }
        };
        match operand {
            Operand::Immediate(value) => (value, Mark::Guest),
            Operand::Shifted { rm, shift, amount } => {
                let (value, mark) = self.read(machine, rm);
                let value = match shift {
                    Shift::Left => value << amount,
                    Shift::LogicalRight => value >> amount,
                    Shift::ArithmeticRight => (value as i64 >> amount) as u64,
                    Shift::RotateRight => value.rotate_right(amount.into()),
                };
                (value, mark)
            }
            Operand::Extended { rm, extend, amount } => {
                let (value, mark) = self.read(machine, rm);
                (extended(value, extend) << amount, mark)
            }
        }
    }

    fn data(&mut self, machine: &mut Machine, data: Data) -> Outcome {
        let narrow = |sf: bool, value: u64| if sf { value } else { value & 0xffff_ffff };
        let (rd, value) = match data {
            Data::AddSub {
                sf,
                sub,
                rd,
                rn,
                operand,
                ..
            } => {
                let (left, first) = self.read(machine, rn);
                let (right, second) = self.operand(machine, operand);
                let value = if sub {
                    left.wrapping_sub(right)
                } else {
                    left.wrapping_add(right)
                };
                // 残りを引いた CNTVCT_EL0 は、ゲストの値になる
                let budget = matches!(operand, Operand::Shifted { rm: BUDGET, .. });
                let counter = sub && budget && left == 0x7000_0000_0000 && first == Mark::Host;
                let mark = if counter {
                    Mark::Guest
                } else {
                    first.max(second)
                };
                (rd, (narrow(sf, value), mark))
            }
            Data::Logic {
                sf,
                op,
                invert,
                rd,
                rn,
                operand,
                ..
            } => {
                let (left, first) = self.read(machine, rn);
                let (right, second) = self.operand(machine, operand);
                let right = if invert { !right } else { right };
                let value = match op {
                    LogicOp::And => left & right,
                    LogicOp::Or => left | right,
                    LogicOp::Xor => left ^ right,
                };
                // タグ (ゲストのページ番号) との比較の結果
                let tag = left < BASE >> 12 || left == u64::MAX;
                let hidden = (first, second) == (Mark::Host, Mark::Guest);
                let mark = if op == LogicOp::Xor && tag && hidden {
                    Mark::Compared
                } else {
                    first.max(second)
                };
                (rd, (narrow(sf, value), mark))
            }
            Data::Move { rd, value } => (rd, (value, Mark::Guest)),
            Data::MoveKeep {
                sf,
                rd,
                value,
                shift,
            } => {
                let (old, mark) = self.read(machine, rd);
                let value = old & !(0xffff << shift) | u64::from(value) << shift;
                (rd, (narrow(sf, value), mark))
            }
            Data::Bitfield {
                sf: true,
                op: BitfieldOp::Unsigned,
                rd,
                rn,
                rotate,
                last,
            } if last >= rotate => {
                let (value, mark) = self.read(machine, rn);
                let width = u32::from(last - rotate) + 1;
                (rd, (value >> rotate & u64::MAX >> (64 - width), mark))
            }
            _ => {
                let used = registers_of(&data);
                let mark = used.read.into_iter().flatten();
                let mark = mark.map(|reg| self.read(machine, reg).1).max();
                let value = (self.random.next(), mark.unwrap_or(Mark::Guest));
                match used.written {
                    Some(rd) => (rd, value),
                    None => (Reg::Zr, value),
                }
            }
        };
        // フラグにもホストの値を入れない
        let flags = matches!(
            data,
            Data::AddSub {
                set_flags: true,
                ..
            } | Data::Logic {
                set_flags: true,
                ..
            } | Data::CompareIf { .. }
                | Data::AddSubCarry {
                    set_flags: true,
                    ..
                }
        );
        if flags && value.1 != Mark::Guest && !self.speculative {
            return Err("フラグにホストの値".to_owned());
        }
        self.write(machine, rd, value)
    }

    fn access(&mut self, machine: &mut Machine, access: Access) -> Outcome {
        let (base, offset) = match access.address {
            AddressMode::Offset { base, offset } => (base, offset as u64),
            AddressMode::Indexed {
                base,
                index,
                extend,
                amount,
            } => {
                let rm = index;
                let operand = Operand::Extended { rm, extend, amount };
                (base, self.operand(machine, operand).0)
            }
            other => return Err(format!("{other:?}")),
        };
        let address = self.read(machine, base).0.wrapping_add(offset);
        let bytes = 1 << access.size;
        if let DataRegisters::Vector(_) | DataRegisters::VectorPair(..) = access.data {
            return self.access_vectors(machine, access, address, bytes);
        }
        let registers = match access.data {
            DataRegisters::General(first) => [Some(first), None],
            DataRegisters::GeneralPair(first, second) => [Some(first), Some(second)],
            other => return Err(format!("{other:?}")),
        };
        let mut loaded = [None; 2];
        for (at, reg) in registers.into_iter().enumerate() {
            let Some(reg) = reg else { continue };
            let address = address.wrapping_add(at as u64 * bytes);
            if access.op == AccessOp::Store {
                self.store(address, bytes, self.read(machine, reg))?;
            } else {
                loaded[at] = Some((reg, self.load(address, bytes)?));
            }
        }
        for (reg, value) in loaded.into_iter().flatten() {
            self.write(machine, reg, value)?;
        }
        Ok(())
    }

    fn access_vectors(
        &mut self,
        machine: &mut Machine,
        access: Access,
        address: u64,
        bytes: u64,
    ) -> Outcome {
        let registers = match access.data {
            DataRegisters::Vector(first) => vec![first],
            DataRegisters::VectorPair(first, second) => vec![first, second],
            other => return Err(format!("{other:?}")),
        };
        for (at, register) in (0..).zip(registers) {
            let address = address.wrapping_add(at * bytes);
            let register = usize::from(register);
            if access.op == AccessOp::Store {
                self.store(address, bytes, (0, machine.vectors[register]))?;
            } else {
                self.reach(address, bytes, false)?;
                self.write_vector(machine, register, Mark::Guest)?;
            }
        }
        Ok(())
    }

    fn write_vector(&self, machine: &mut Machine, register: usize, mark: Mark) -> Outcome {
        if register >= 8 {
            return Err(format!("V{register} に書く"));
        }
        machine.vectors[register] = mark;
        Ok(())
    }

    /// V レジスタの計算。結果の印は、使った物の印の一番悪い物
    fn compute(&mut self, machine: &mut Machine, insn: &Insn) -> Outcome {
        let (vectors, general, result, general_result) = uses(insn);
        let vectors = vectors.iter().map(|at| machine.vectors[usize::from(*at)]);
        let general = general.map(|reg| self.read(machine, reg).1);
        let mark = vectors.chain(general).max().unwrap_or(Mark::Guest);
        if let Some(rd) = result {
            self.write_vector(machine, rd.into(), mark)?;
        }
        if let Some(rd) = general_result {
            let value = self.random.next();
            self.write(machine, rd, (value, mark))?;
        }
        if result.is_none() && general_result.is_none() && mark != Mark::Guest && !self.speculative
        {
            return Err("フラグにホストの値".to_owned());
        }
        Ok(())
    }

    fn structure(&mut self, machine: &mut Machine, structure: Structure) -> Outcome {
        if structure.advance.is_some() {
            return Err("書き戻す".to_owned());
        }
        let address = self.read(machine, structure.base).0;
        self.reach(address, structure.bytes().into(), !structure.load)?;
        for number in 0..structure.count {
            let register = usize::from(structure.register(number));
            let old = machine.vectors[register];
            if structure.load {
                let one = matches!(structure.shape, Shape::One { .. });
                let mark = if one { old } else { Mark::Guest };
                self.write_vector(machine, register, mark)?;
            } else if old != Mark::Guest && !self.speculative {
                return Err(format!("V{register} のホストの値を書く"));
            }
        }
        Ok(())
    }

    fn site(&self, argument: Cell) -> Option<usize> {
        let at = usize::try_from(argument.0.checked_sub(CODE)?).ok()?;
        let mut sites = self.translation.sites.iter();
        sites.find(|site| site.at == at).map(|site| site.insn)
    }

    fn leave(&self, machine: &Machine, stub: Stub) -> Outcome {
        let argument = self.read(machine, ARGUMENT);
        let insns = self.translation.insns;
        let paid = GIVEN - machine.left;
        let wrong = |text: &str| Err(format!("{stub:?}: {text} ({argument:x?}、{paid})"));
        match stub {
            Stub::Budget => {
                if argument.0.wrapping_sub(CODE) > 4 * self.words.len() as u64 {
                    return wrong("番地");
                }
            }
            Stub::LoopInterrupt if argument.0 != CODE || !self.input.interrupt => {
                return wrong("番地");
            }
            Stub::Miss | Stub::Step => {
                let Some(insn) = self.site(argument) else {
                    return wrong("番地");
                };
                // 実行ループが戻す分。1 命令ごとに引く版では、その命令だけ
                let back = if self.translation.metered {
                    1
                } else {
                    insns - insn
                };
                if paid < back as i64 {
                    return wrong("課金より多く戻す");
                }
            }
            Stub::Exit if argument.1 != Mark::Guest => return wrong("ホストの値"),
            Stub::Dispatch if argument.1 != Mark::Guest => return wrong("ホストの値"),
            Stub::Unlinked => return wrong("飛べない"),
            _ => {}
        }
        if paid < 1 && !matches!(stub, Stub::Miss | Stub::Step) || paid > insns as i64 {
            return wrong("課金");
        }
        Ok(())
    }

    /// 戻るか、次のブロックか先頭へ進むまで動かす。
    fn run(&mut self, mut machine: Machine, limit: usize) -> Outcome {
        for _ in 0..limit {
            let at = machine.at;
            let stubs = &self.translation.stubs;
            if let Some(stub) = stubs.iter().find(|stub| stub.at == 4 * at) {
                return if self.speculative {
                    Ok(())
                } else {
                    self.leave(&machine, stub.stub)
                };
            }
            let word = self.words[at];
            if SPECULATION_BARRIER.contains(&word) {
                return if self.speculative {
                    Ok(())
                } else {
                    Err("止める語に届く".to_owned())
                };
            }
            let insn = decode(word, extensions()).ok_or("解読できない")?;
            let zero = |machine: &Machine, sf: bool, rt| {
                let (value, mark) = self.read(machine, rt);
                let value = if sf { value } else { value & 0xffff_ffff };
                (value == 0, mark)
            };
            let branch = match insn {
                Insn::Branch { offset, .. } => Some((offset, true, Mark::Guest)),
                Insn::BranchIf { offset, .. } => {
                    Some((offset, self.random.below(2) == 0, Mark::Guest))
                }
                Insn::CompareBranch {
                    sf,
                    nonzero,
                    rt,
                    offset,
                } => {
                    let (is_zero, mark) = zero(&machine, sf, rt);
                    // 比較の結果で分岐するのはよい
                    let mark = if mark == Mark::Host {
                        mark
                    } else {
                        Mark::Guest
                    };
                    Some((offset, is_zero != nonzero, mark))
                }
                Insn::TestBranch {
                    nonzero,
                    rt,
                    bit,
                    offset,
                } => {
                    let (value, mark) = self.read(&machine, rt);
                    let mark = if rt == BUDGET { Mark::Guest } else { mark };
                    Some((offset, (value >> bit & 1 == 1) == nonzero, mark))
                }
                _ => None,
            };
            if let Some((offset, taken, mark)) = branch {
                if mark != Mark::Guest && !self.speculative {
                    return Err(format!("{at}: ホストの値で分岐"));
                }
                let target = (at as i64 + offset / 4) as usize;
                let (go, other) = if taken {
                    (target, at + 1)
                } else {
                    (at + 1, target)
                };
                if !self.speculative && !matches!(insn, Insn::Branch { .. }) {
                    let mut wrong = machine.clone();
                    wrong.at = other;
                    self.speculative = true;
                    self.run(wrong, 40)
                        .map_err(|text| format!("{at} の予測の外れ: {text}"))?;
                    self.speculative = false;
                }
                if go == 0 {
                    let calm = !self.input.interrupt && machine.left < GIVEN;
                    return if calm || self.speculative {
                        Ok(())
                    } else {
                        Err("課金か割り込みを確かめずに戻る".to_owned())
                    };
                }
                machine.at = go;
                continue;
            }
            match insn {
                Insn::BranchRegister { rn, .. } => {
                    let (target, _) = self.read(&machine, rn);
                    let link = target.wrapping_sub(TARGETS);
                    let number = self.read(&machine, ARGUMENT).0;
                    if self.speculative {
                        return Ok(());
                    }
                    let Some(at) = self.translation.links.get(link as usize) else {
                        return Err(format!("{target:#x} へ飛ぶ"));
                    };
                    let ahead = at.pc > PC && at.pc >> 12 == PC >> 12;
                    let calm = ahead || !self.input.interrupt;
                    // この変種では、番号は連結の順のまま
                    if number != link_index(link as u32).into() || !calm {
                        return Err(format!("連結 {link}: 番号 {number:#x}"));
                    }
                    return Ok(());
                }
                Insn::Data(data) => self.data(&mut machine, data)?,
                Insn::Access(access) => self
                    .access(&mut machine, access)
                    .map_err(|text| format!("{at}: {text}"))?,
                Insn::Structure(structure) => self
                    .structure(&mut machine, structure)
                    .map_err(|text| format!("{at}: {text}"))?,
                Insn::Float(_) | Insn::Vector(_) | Insn::FloatVector(_) | Insn::Crypto(_) => self
                    .compute(&mut machine, &insn)
                    .map_err(|text| format!("{at}: {text}"))?,
                Insn::Address { rd, offset, .. } => {
                    let address = CODE.wrapping_add_signed(4 * at as i64 + offset);
                    self.write(&mut machine, rd, (address, Mark::Host))?;
                }
                Insn::ReadSystem { rt, .. } => {
                    let flags = (self.random.next() & 15) << 28;
                    self.write(&mut machine, rt, (flags, Mark::Guest))?;
                }
                Insn::WriteSystem { rt, .. } => {
                    if self.read(&machine, rt).1 != Mark::Guest && !self.speculative {
                        return Err("フラグにホストの値".to_owned());
                    }
                }
                other => return Err(format!("{other:?}")),
            }
            machine.at += 1;
            if machine.at >= self.words.len() {
                return Err("終わりを越える".to_owned());
            }
        }
        if self.speculative {
            Ok(())
        } else {
            Err("終わらない".to_owned())
        }
    }
}

/// ゲストの値が入る欄の番号。31 は SP、他の欄もそこに置く
fn guest_slot(offset: i64) -> Option<usize> {
    let is = |field: i32| offset == i64::from(field);
    let others = [
        state::THREAD_POINTER,
        state::MONITOR_ADDRESS,
        state::MONITOR_SIZE,
        state::FP_CONTROL,
        state::FP_STATUS,
        state::SECOND_HITS,
    ];
    if others.into_iter().any(is) {
        return Some(31);
    }
    (0..32).find(|index| {
        let reg = if *index == 31 {
            Reg::Sp
        } else {
            Reg::X(*index as u8)
        };
        home(reg).is_none() && state::register(reg).is_some_and(is)
    })
}

/// 検証器が通した物を、いくつかの入力で動かす。通さなければ false
fn judge(translation: &Translation, inputs: usize, rng: &mut Rng) -> bool {
    let links = 0..translation.links.len() as u32;
    if verify(PC, translation, translation.metered, links).is_err() {
        return false;
    }
    let words = Edit::new(translation.clone()).words;
    for _ in 0..inputs {
        let input = Input::random(rng);
        let mut run = Run {
            translation,
            input: &input,
            words: words.clone(),
            random: Rng(rng.next()),
            speculative: false,
        };
        let registers = std::array::from_fn(|at| {
            // 作業用のレジスタには、前のブロックのホストの番地が残っている
            if holds_guest(Reg::X(at as u8)) {
                (input.registers[at], Mark::Guest)
            } else {
                (0x5e00_0000_0000 + at as u64, Mark::Host)
            }
        });
        let machine = Machine {
            registers,
            // Rust か、前のブロックの残した値
            vectors: [Mark::Host; 32],
            left: GIVEN,
            at: 0,
        };
        if let Err(text) = run.run(machine, 4 * words.len()) {
            panic!("{text}\n{words:08x?}\n{translation:x?}");
        }
    }
    true
}

/// 変換器の作った物は、解釈器でも安全。解釈器の誤りにも、ここで気づく。
#[test]
fn translated_blocks_run_safely() {
    let mut rng = Rng(0x6301);
    for round in 0..600 {
        let block = translate(PC, &random_block(&mut rng), round % 2 == 0);
        assert!(judge(&block, 2, &mut rng), "{block:x?}");
    }
}

/// 読み書き、アトミック、連結の短いブロック
fn short_block(rng: &mut Rng) -> Translation {
    let count = 1 + rng.below(3);
    let insns: Vec<_> = (0..count)
        .map(|_| {
            loop {
                let insn = random_insn(rng, false);
                let memory = !matches!(insn, Insn::Data(_));
                if memory || rng.below(8) == 0 {
                    return insn;
                }
            }
        })
        .collect();
    translate(PC, &insns, rng.below(2) == 0)
}

/// 1 語の、レジスタの欄かビットを変えるか、他の語にする
fn change(edit: &mut Edit, rng: &mut Rng) {
    let count = edit.words.len();
    let at = rng.below(count);
    let word = edit.words[at];
    edit.words[at] = match rng.below(7) {
        0 => word ^ 1 << rng.below(32),
        1 | 2 => {
            let shift = rng.pick(&[0, 5, 10, 16]);
            // 検証器が追う、番地のレジスタに寄せる
            let reg = rng.pick(&[16, 17, 24, 27, 25, 26, 0, 1, rng.0 as u32 % 32]);
            word & !(31 << shift) | reg << shift
        }
        3 => edit.words[rng.below(count)],
        4 => encode(&copy(X0, X0)),
        5 => {
            // 近くの語と入れ替える
            let other = (at + 1) % count;
            std::mem::replace(&mut edit.words[other], word)
        }
        _ => {
            // 読み書きの距離か、比較の飛び先を少し動かす
            let shift = rng.pick(&[5, 10, 12, 15]);
            word.wrapping_add(rng.pick(&[1, 2, 4, u32::MAX, u32::MAX - 1]) << shift)
        }
    };
}

/// 壊した物のうち、検証器が通した物は、どれも安全。
#[test]
fn changed_blocks_that_pass_are_safe() {
    let rounds = std::env::var("VERIFY_ROUNDS").map_or(1, |value| value.parse().unwrap());
    let mut rng = Rng(0x6302);
    let (mut accepted, mut tried) = (0, 0);
    for _ in 0..1500 * rounds {
        let base = Edit::new(short_block(&mut rng));
        for _ in 0..40 {
            let mut edit = base.clone();
            for _ in 0..1 + rng.below(3) {
                change(&mut edit, &mut rng);
            }
            tried += 1;
            accepted += usize::from(judge(&edit.finish(), 3, &mut rng));
        }
    }
    println!("{tried} 個のうち {accepted} 個が通った");
    assert!(accepted > tried / 50 && accepted < tried / 2, "{accepted}");
}

/// 付随情報だけを変えた物も同じ。
#[test]
fn changed_metadata_that_passes_is_safe() {
    let mut rng = Rng(0x6303);
    let mut accepted = 0;
    for _ in 0..1500 {
        let good = short_block(&mut rng);
        for _ in 0..10 {
            let mut changed = good.clone();
            let place = 4 * rng.below(good.code.len() / 4);
            match rng.below(5) {
                0 if !good.sites.is_empty() => {
                    let number = rng.below(good.sites.len());
                    changed.sites[number].insn = rng.below(good.insns + 1);
                }
                1 if !good.sites.is_empty() => {
                    let number = rng.below(good.sites.len());
                    changed.sites[number].at = place;
                }
                2 => {
                    let number = rng.below(good.stubs.len());
                    let other = good.stubs[rng.below(good.stubs.len())];
                    changed.stubs[number].stub = other.stub;
                }
                3 if !good.links.is_empty() => {
                    let number = rng.below(good.links.len());
                    let pcs = [PC, PC + 8, PC - 8, PC + 4096, u64::MAX];
                    changed.links[number].pc = rng.pick(&pcs);
                }
                _ => changed.insns = rng.below(good.insns + 2),
            }
            accepted += usize::from(changed != good && judge(&changed, 3, &mut rng));
        }
    }
    assert!(accepted > 100, "{accepted}");
}
