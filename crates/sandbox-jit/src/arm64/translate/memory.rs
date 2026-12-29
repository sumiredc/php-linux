//! メモリの読み書き。
//!
//! go-linux の `internal/translate/translate.go` の `loadStore`、`tlbCheck`、`dcZVA` を手本にした (`LICENSE-go-linux`)。
//!
//! 1 命令の全ての範囲を、読み書きの前に 1 度で照合する。外れたら、何も変えずに [`Stub::Miss`] で戻る。そのため、
//! フォールトした命令は、レジスタもメモリも途中まで変えない。照合は決まった形で書く (検証器の `access`)。
//!
//! 作業用のレジスタは次のとおり。
//!
//! | レジスタ | 照合まで | 照合の後 |
//! | --- | --- | --- |
//! | [`ADDRESS`] (X16) | 最初のバイトの番地。ホストのレジスタにある番地は、写さずにそのまま使う | 同じ |
//! | [`PAGE`] (X17) | TLB の組 | ホストのページ |
//! | [`OFFSET`] (X24) | 最後のバイトの番地 | ページの中の位置 |
//! | [`VALUE`] (X27) | タグの比較 | 運ぶ値 |
//!
//! ベクトルレジスタの値も、汎用レジスタで運ぶ。ホストの V レジスタを使わないので、検証器はその中身を追わなくてよい。

use std::mem::offset_of;

use super::*;
use crate::insn::{Access, AddressMode, DataRegisters, Extend, LogicOp};
use crate::state::{TLB_SETS, TLB_WAYS, TlbEntry};

/// DC ZVA が 0 にする大きさ
const ZERO_BLOCK: i32 = 64;

pub(super) const ADDRESS: Reg = SCRATCH[0];
pub(super) const PAGE: Reg = SCRATCH[1];
pub(super) const OFFSET: Reg = SCRATCH[2];
pub(super) const VALUE: Reg = SCRATCH[3];

/// `address` から `bytes` バイトの照合
#[derive(Clone, Copy)]
pub(super) struct Check {
    address: Reg,
    bytes: i32,
    write: bool,
}

impl Check {
    pub(super) fn write(address: Reg, bytes: i32) -> Self {
        Self {
            address,
            bytes,
            write: true,
        }
    }
}

impl Builder {
    pub(super) fn access(&mut self, access: Access) {
        let Access {
            op,
            size,
            data,
            address: mode,
            aligned,
        } = access;
        let address = self.access_address(mode);
        let misaligned = aligned
            .then(|| self.misaligned(address, 1 << size))
            .flatten();
        let count = match data {
            DataRegisters::General(_) | DataRegisters::Vector(_) => 1,
            DataRegisters::GeneralPair(..) | DataRegisters::VectorPair(..) => 2,
        };
        let check = Check {
            address,
            bytes: count << size,
            write: op == AccessOp::Store,
        };
        self.check_aligned(misaligned, check);
        match data {
            DataRegisters::General(reg) => {
                self.transfer(op, size, reg);
                self.write_back(mode, address);
            }
            DataRegisters::GeneralPair(first, second) => {
                self.point();
                self.transfer_pair(op, size, (first, second));
                self.write_back(mode, address);
            }
            // 照合の後は何も失敗しない。ADDRESS を空けるため、番地を先に書き戻す。使う番地は PAGE にある
            DataRegisters::Vector(reg) => {
                self.point();
                self.write_back(mode, address);
                self.asm.load(OFFSET, STATE, state::VECTOR_REGISTERS);
                self.transfer_vector(op, size, reg, 0);
            }
            DataRegisters::VectorPair(first, second) => {
                self.point();
                self.write_back(mode, address);
                self.asm.load(OFFSET, STATE, state::VECTOR_REGISTERS);
                self.transfer_vector(op, size, first, 0);
                self.transfer_vector(op, size, second, 1 << size);
            }
        }
    }

    fn write_back(&mut self, mode: AddressMode, address: Reg) {
        match mode {
            AddressMode::PreIndex { base, .. } => self.put(base, address),
            AddressMode::PostIndex { base, offset } => {
                let result = self.result(base);
                self.add(result, address, offset);
                self.write(base, result);
            }
            AddressMode::Offset { .. }
            | AddressMode::Indexed { .. }
            | AddressMode::Literal { .. } => {}
        }
    }

    /// 最初のバイトの番地を持つレジスタ。ゲストのレジスタのこともあるため、読むだけにする
    fn access_address(&mut self, mode: AddressMode) -> Reg {
        match mode {
            AddressMode::PostIndex { base, .. } => self.held(ADDRESS, base),
            AddressMode::Offset { base, offset } | AddressMode::PreIndex { base, offset } => {
                let base = self.held(ADDRESS, base);
                if offset == 0 {
                    return base;
                }
                self.add(ADDRESS, base, offset);
                ADDRESS
            }
            AddressMode::Indexed {
                base,
                index,
                extend,
                amount,
            } => {
                let base = self.held(ADDRESS, base);
                let rm = self.held(PAGE, index);
                let index = Operand::Extended { rm, extend, amount };
                self.asm.add_sub(false, ADDRESS, base, index);
                ADDRESS
            }
            AddressMode::Literal { offset } => {
                let address = self.current_pc().wrapping_add_signed(offset);
                self.asm.set(ADDRESS, address);
                ADDRESS
            }
        }
    }

    /// `rd` = `rn` + `offset`。フラグは変えない
    fn add(&mut self, rd: Reg, rn: Reg, offset: i64) {
        let distance = offset.unsigned_abs();
        let mut from = rn;
        for part in [distance & !0xfff, distance & 0xfff] {
            if part != 0 {
                let part = Operand::Immediate(part);
                self.asm.add_sub(offset < 0, rd, from, part);
                from = rd;
            }
        }
        if from != rd {
            self.asm.copy(rd, from);
        }
    }

    /// `address` が `bytes` (2 の冪) に揃っていなければ飛ぶ分岐。[`Builder::check_aligned`] に渡す
    pub(super) fn misaligned(&mut self, address: Reg, bytes: i32) -> Option<usize> {
        (bytes > 1).then(|| {
            let low = bytes.ilog2();
            self.asm
                .extract(BitfieldOp::Unsigned, VALUE, address, 0, low);
            self.asm.jump_if_set(true, VALUE)
        })
    }

    /// 照合し、[`PAGE`] + [`OFFSET`] で触れるようにする。`misaligned` の飛び先は、その命令を kwemu に任せる所にする。
    ///
    /// 組は最初のバイト、タグは最後のバイトのページ番号なので、ページをまたげば必ず外れる。外れても次の組を見て、
    /// どちらにもなければ [`Stub::Miss`] へ出る。予測が外れて先へ進んでも、届くのは TLB にあるページ (空きなら 0) と、
    /// その後ろの `bytes` バイトまで。
    pub(super) fn check_aligned(&mut self, misaligned: Option<usize>, check: Check) {
        let Check { address, bytes, .. } = check;
        if bytes > 1 {
            let last = Operand::Immediate(bytes as u64 - 1);
            self.asm.add_sub(false, OFFSET, address, last);
        }
        self.compare_tag(check, 0);
        let jump = self.asm.jump_if_set(true, VALUE);
        let site = self.asm.position();
        self.sites.push(Site {
            at: site,
            insn: self.current,
        });
        self.asm
            .extract(BitfieldOp::Unsigned, OFFSET, address, 0, 12);
        self.cold.push_back(Cold::SecondWay { jump, check, site });
        if let Some(jump) = misaligned {
            self.cold.push_back(Cold::Misaligned { jump, site });
        }
    }

    /// 組の `way` 番目のページを [`PAGE`] に読み、タグが合えば [`VALUE`] を 0 にする。フラグは変えない
    fn compare_tag(&mut self, check: Check, way: usize) {
        let Check {
            address,
            bytes,
            write,
        } = check;
        let sets = TLB_SETS.ilog2();
        self.asm
            .extract(BitfieldOp::Unsigned, PAGE, address, 12, sets);
        let set_bytes = (TLB_WAYS * size_of::<TlbEntry>()).ilog2();
        self.asm
            .add_sub(false, PAGE, STATE, shifted(PAGE, Shift::Left, set_bytes));
        const {
            assert!(offset_of!(TlbEntry, read_page) == offset_of!(TlbEntry, read_tag) + 8);
            assert!(offset_of!(TlbEntry, write_page) == offset_of!(TlbEntry, write_tag) + 8);
        }
        let half = if write {
            offset_of!(TlbEntry, write_tag)
        } else {
            offset_of!(TlbEntry, read_tag)
        };
        let at = state::TLB + (way * size_of::<TlbEntry>() + half) as i32;
        let entry = DataRegisters::GeneralPair(VALUE, PAGE);
        self.asm.access(AccessOp::Load, 3, entry, PAGE, at);
        let last = if bytes > 1 { OFFSET } else { address };
        self.asm.data(Data::Logic {
            sf: true,
            op: LogicOp::Xor,
            invert: false,
            set_flags: false,
            rd: VALUE,
            rn: VALUE,
            operand: shifted(last, Shift::LogicalRight, 12),
        });
    }

    /// [`Cold::SecondWay`] の中身
    pub(super) fn second_way(&mut self, check: Check, site: usize) {
        self.compare_tag(check, 1);
        let hit = self.asm.open(Insn::CompareBranch {
            sf: true,
            nonzero: false,
            rt: VALUE,
            offset: 0,
        });
        self.asm.patch(hit, site);
        self.leave_at(site, Stub::Miss);
    }

    /// 照合したページと位置を足し、[`PAGE`] を最初のバイトの番地にする。[`OFFSET`] が空く
    pub(super) fn point(&mut self) {
        self.asm
            .add_sub(false, PAGE, PAGE, shifted(OFFSET, Shift::Left, 0));
    }

    /// 照合した番地と `reg` の間で移す。[`Builder::point`] の前に使う
    pub(super) fn transfer(&mut self, op: AccessOp, size: u8, reg: Reg) {
        if op == AccessOp::Store {
            let value = self.held(VALUE, reg);
            return self.asm.indexed(op, size, value, (PAGE, OFFSET), 0);
        }
        let result = if stays(reg) { reg } else { VALUE };
        self.asm.indexed(op, size, result, (PAGE, OFFSET), 0);
        self.write(reg, result);
    }

    /// 組を移す。[`Builder::point`] の後に使う
    pub(super) fn transfer_pair(&mut self, op: AccessOp, size: u8, (first, second): (Reg, Reg)) {
        if op == AccessOp::Store {
            let pair =
                DataRegisters::GeneralPair(self.held(VALUE, first), self.held(OFFSET, second));
            return self.asm.access(op, size, pair, PAGE, 0);
        }
        // 2 つとも同じレジスタへ読む LDP は、ホストでは結果が決まらない (排他の組だけがここに来る)
        if first == second {
            let result = if stays(second) { second } else { VALUE };
            let data = DataRegisters::General(result);
            self.asm.access(op, size, data, PAGE, 1 << size);
            return self.write(second, result);
        }
        let [first_result, second_result] = [(first, VALUE), (second, OFFSET)]
            .map(|(reg, scratch)| if stays(reg) { reg } else { scratch });
        let pair = DataRegisters::GeneralPair(first_result, second_result);
        self.asm.access(op, size, pair, PAGE, 0);
        self.write(first, first_result);
        self.write(second, second_result);
    }

    /// V0 の番地は [`OFFSET`]、メモリの番地は [`PAGE`] にある。読むときは、レジスタの残りの上位を 0 にする
    fn transfer_vector(&mut self, op: AccessOp, size: u8, reg: u8, at: i32) {
        let register = (OFFSET, 16 * i32::from(reg));
        let memory = (PAGE, at);
        let (from, to) = if op == AccessOp::Store {
            (register, memory)
        } else {
            (memory, register)
        };
        if size == 4 {
            let halves = DataRegisters::GeneralPair(VALUE, ADDRESS);
            self.asm.access(AccessOp::Load, 3, halves, from.0, from.1);
            self.asm.access(AccessOp::Store, 3, halves, to.0, to.1);
            return;
        }
        let value = DataRegisters::General(VALUE);
        self.asm.access(AccessOp::Load, size, value, from.0, from.1);
        if op == AccessOp::Store {
            self.asm.access(op, size, value, to.0, to.1);
        } else {
            let whole = DataRegisters::GeneralPair(VALUE, Reg::Zr);
            self.asm.access(AccessOp::Store, 3, whole, to.0, to.1);
        }
    }

    /// DC ZVA。ホストの DC ZVA は、大きさがホストによって違うため使わない
    pub(super) fn zero_block(&mut self, address: Reg) {
        let address = self.held(ADDRESS, address);
        self.asm.data(Data::Logic {
            sf: true,
            op: LogicOp::And,
            invert: false,
            set_flags: false,
            rd: ADDRESS,
            rn: address,
            operand: Operand::Immediate(-i64::from(ZERO_BLOCK) as u64),
        });
        self.check_aligned(None, Check::write(ADDRESS, ZERO_BLOCK));
        self.point();
        let zeros = DataRegisters::GeneralPair(Reg::Zr, Reg::Zr);
        for at in (0..ZERO_BLOCK).step_by(16) {
            self.asm.access(AccessOp::Store, 3, zeros, PAGE, at);
        }
    }

    /// 排他アクセスとアトミックの照合。`address` が `bytes` に揃っていなければ、kwemu に任せる
    pub(super) fn check_whole(&mut self, address: Reg, bytes: i32, write: bool) {
        let misaligned = self.misaligned(address, bytes);
        let check = Check {
            address,
            bytes,
            write,
        };
        self.check_aligned(misaligned, check);
    }

    /// `rn` の下位 `1 << size` バイトを 64 ビットに拡張する。
    pub(super) fn extend(&mut self, rd: Reg, rn: Reg, extend: Extend) {
        let op = if extend.signed {
            BitfieldOp::Signed
        } else {
            BitfieldOp::Unsigned
        };
        match extend.size {
            3 if rd == rn => {}
            3 => self.asm.copy(rd, rn),
            size => self.asm.extract(op, rd, rn, 0, 8 << size),
        }
    }
}
