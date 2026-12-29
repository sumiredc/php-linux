//! 排他アクセス、LSE のアトミック、CAS と CASP。
//!
//! go-linux の `internal/translate/translate.go` の `exclusive` と `atomic` を手本にした (`LICENSE-go-linux`)。
//!
//! ホストの LDXR と STXR も LSE も使わず、普通の読み書きを並べる。ゲストのメモリに触るのはこのスレッドだけで、ゲストの
//! CPU は 1 つしかなく、別のタスクに移るのも命令の間だけなので、途中は誰からも見えない (PRD §5.4)。そのため、LSE のない
//! ホストでも同じ機械語が動く。
//!
//! 作業用のレジスタは [`super::memory`] と同じ。ゲストの NZCV はホストの NZCV にあるため、比較は XOR と CBNZ で行う。

use super::memory::{ADDRESS, OFFSET, PAGE, VALUE};
use super::*;
use crate::insn::{AtomicOp, DataRegisters, ExclusiveOp, Extend, LogicOp};

const FLAGS: SystemRegister = SystemRegister::Flags;

/// 触るレジスタ。組なら 2 つ
fn registers(data: DataRegisters) -> (Reg, Option<Reg>) {
    match data {
        DataRegisters::General(reg) => (reg, None),
        DataRegisters::GeneralPair(first, second) => (first, Some(second)),
        DataRegisters::Vector(_) | DataRegisters::VectorPair(..) => {
            panic!("アトミックは、ベクトルレジスタを使わない")
        }
    }
}

impl Builder {
    pub(super) fn exclusive(&mut self, op: ExclusiveOp, size: u8, data: DataRegisters, base: Reg) {
        let (first, second) = registers(data);
        let bytes = (1 + i32::from(second.is_some())) << size;
        // 読み込み先が番地のレジスタと重なっても、モニタには前の値を入れる
        self.read(ADDRESS, base);
        let ExclusiveOp::Store { status } = op else {
            self.check_whole(ADDRESS, bytes, false);
            self.transfer_all(AccessOp::Load, size, first, second);
            self.asm.store(ADDRESS, STATE, state::MONITOR_ADDRESS);
            self.asm.set(ADDRESS, bytes as u64);
            return self.asm.store(ADDRESS, STATE, state::MONITOR_SIZE);
        };
        let misaligned = self.misaligned(ADDRESS, bytes);
        // モニタが合わなければ、メモリには触らず、フォールトにもしない
        self.asm.load(VALUE, STATE, state::MONITOR_ADDRESS);
        self.asm.logic(LogicOp::Xor, VALUE, VALUE, ADDRESS);
        let other_address = self.asm.jump_if_set(true, VALUE);
        self.asm.load(VALUE, STATE, state::MONITOR_SIZE);
        self.asm.data(Data::Logic {
            sf: true,
            op: LogicOp::Xor,
            invert: false,
            set_flags: false,
            rd: VALUE,
            rn: VALUE,
            operand: Operand::Immediate(bytes as u64),
        });
        let other_size = self.asm.jump_if_set(true, VALUE);
        self.check_aligned(misaligned, memory::Check::write(ADDRESS, bytes));
        self.transfer_all(AccessOp::Store, size, first, second);
        self.asm.set(ADDRESS, 0);
        let done = self.asm.jump();
        self.asm.patch_here(other_address);
        self.asm.patch_here(other_size);
        self.asm.set(ADDRESS, 1);
        self.asm.patch_here(done);
        self.put(status, ADDRESS);
        self.close_monitor();
    }

    fn read(&mut self, rd: Reg, guest: Reg) {
        let held = self.held(rd, guest);
        if held != rd {
            self.asm.copy(rd, held);
        }
    }

    fn transfer_all(&mut self, op: AccessOp, size: u8, first: Reg, second: Option<Reg>) {
        match second {
            None => self.transfer(op, size, first),
            Some(second) => {
                self.point();
                self.transfer_pair(op, size, (first, second));
            }
        }
    }

    /// 大きさは残す ([`state::State::monitor_size`])
    pub(super) fn close_monitor(&mut self) {
        self.asm.set(ADDRESS, state::CLOSED_MONITOR);
        self.asm.store(ADDRESS, STATE, state::MONITOR_ADDRESS);
    }

    /// `base` の番地を、読み書きの両方のために照合し、[`PAGE`] を最初のバイトの番地にする。他の作業用のレジスタは空く。
    ///
    /// 書けるページは必ず読める ([`crate::tlb`]) ため、書き込みだけを照合する。CAS が何も書かないときも、書けない
    /// ページならフォールトになる。
    fn check_update(&mut self, bytes: i32, base: Reg) {
        let address = self.held(ADDRESS, base);
        self.check_whole(address, bytes, true);
        self.point();
    }

    pub(super) fn atomic(&mut self, op: AtomicOp, size: u8, (rs, rt): (Reg, Reg), base: Reg) {
        self.check_update(1 << size, base);
        let old = VALUE;
        self.asm
            .access(AccessOp::Load, size, DataRegisters::General(old), PAGE, 0);
        // 条件は、`rs` の方を残す時
        let select = match op {
            AtomicOp::SignedMax => Some((true, 10)),   // GE
            AtomicOp::SignedMin => Some((true, 13)),   // LE
            AtomicOp::UnsignedMax => Some((false, 2)), // HS
            AtomicOp::UnsignedMin => Some((false, 9)), // LS
            _ => None,
        };
        if let Some((signed, condition)) = select {
            return self.select(size, (rs, rt), signed, condition);
        }
        let operand = self.held(ADDRESS, rs);
        let logic = |op, invert| Data::Logic {
            sf: true,
            op,
            invert,
            set_flags: false,
            rd: OFFSET,
            rn: old,
            operand: shifted(operand, Shift::Left, 0),
        };
        let new = OFFSET;
        match op {
            AtomicOp::Add => {
                self.asm
                    .add_sub(false, new, old, shifted(operand, Shift::Left, 0));
            }
            AtomicOp::Clear => self.asm.data(logic(LogicOp::And, true)),
            AtomicOp::Xor => self.asm.data(logic(LogicOp::Xor, false)),
            AtomicOp::Or => self.asm.data(logic(LogicOp::Or, false)),
            _ => {}
        }
        let new = if op == AtomicOp::Swap { operand } else { new };
        self.asm
            .access(AccessOp::Store, size, DataRegisters::General(new), PAGE, 0);
        self.put(rt, old);
    }

    /// 元の値 ([`VALUE`]) と `rs` の、どちらかを書く。`condition` は、`rs` と元の値を比べて、`rs` を選ぶ条件
    ///
    /// 比較にはフラグが要るため、ゲストの NZCV を作業用のレジスタに移しておく。その分が足りないので、`rs` を読んだ後、
    /// 元の値を先に `rt` へ書く。照合の後は何も失敗しない
    fn select(&mut self, size: u8, (rs, rt): (Reg, Reg), signed: bool, condition: Condition) {
        let extend = Extend { signed, size };
        let (old, value, flags) = (VALUE, ADDRESS, OFFSET);
        let operand = self.held(value, rs);
        self.extend(value, operand, extend);
        self.put(rt, old);
        self.extend(old, old, extend);
        self.asm.emit(Insn::ReadSystem {
            rt: flags,
            value: SystemValue::Register(FLAGS),
        });
        self.asm.data(Data::AddSub {
            sf: true,
            sub: true,
            set_flags: true,
            rd: Reg::Zr,
            rn: value,
            operand: shifted(old, Shift::Left, 0),
        });
        self.asm.data(Data::Select {
            sf: true,
            condition,
            invert: false,
            increment: false,
            rd: value,
            rn: value,
            rm: old,
        });
        self.asm.emit(Insn::WriteSystem {
            rt: flags,
            register: FLAGS,
        });
        let value = DataRegisters::General(value);
        self.asm.access(AccessOp::Store, size, value, PAGE, 0);
    }

    /// 違っていたら、何も書かない。書けないページのフォールトは、その前の照合で分かる
    pub(super) fn compare_swap(
        &mut self,
        size: u8,
        (expected, new): (DataRegisters, DataRegisters),
        base: Reg,
    ) {
        let (first, second) = registers(expected);
        let (new_first, new_second) = registers(new);
        let bytes = (1 + i32::from(second.is_some())) << size;
        self.check_update(bytes, base);
        let old = [VALUE, ADDRESS];
        let data = match second {
            None => DataRegisters::General(old[0]),
            Some(_) => DataRegisters::GeneralPair(old[0], old[1]),
        };
        self.asm.access(AccessOp::Load, size, data, PAGE, 0);
        let different: Vec<_> = [Some(first), second]
            .into_iter()
            .flatten()
            .zip(old)
            .map(|(reg, old)| {
                let reg = self.held(OFFSET, reg);
                self.asm.logic(LogicOp::Xor, OFFSET, reg, old);
                let extend = Extend {
                    signed: false,
                    size,
                };
                self.extend(OFFSET, OFFSET, extend);
                self.asm.jump_if_set(true, OFFSET)
            })
            .collect();
        for (reg, at) in [Some(new_first), new_second]
            .into_iter()
            .flatten()
            .zip([0, 1 << size])
        {
            let value = DataRegisters::General(self.held(OFFSET, reg));
            self.asm.access(AccessOp::Store, size, value, PAGE, at);
        }
        for jump in different {
            self.asm.patch_here(jump);
        }
        self.put(first, old[0]);
        if let Some(second) = second {
            self.put(second, old[1]);
        }
    }
}
