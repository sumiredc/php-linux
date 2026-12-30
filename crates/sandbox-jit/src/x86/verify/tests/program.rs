//! 手書きのブロック。命令、飛び先の名前、付随情報を並べ、[`Translation`] にする。

use super::super::*;
use crate::block::{LinkRef, Site, StubRef};
use crate::x86::asm::Assembler;

pub const PC: u64 = 0x40_1100;
/// 最初の連結に割り当てる番号
pub const FIRST_SLOT: u32 = 7;

pub type Label = usize;

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Inst(Inst),
    /// [`Assembler`] が作らない物も置ける
    Bytes(Vec<u8>),
    Label(Label),
    Jump(Label),
    JumpIf(Cond, Label),
    CodeAddress(Gpr, Label),
    Stub(Stub),
    Site(usize),
    /// 連結の番号を [`ARGUMENT`] に入れる。飛ぶ命令は別に置く
    Link(u64),
}

#[derive(Clone, Debug, Default)]
pub struct Program {
    pub items: Vec<Item>,
    pub insns: usize,
    pub metered: bool,
}

pub fn at(base: Gpr, displacement: i32) -> Mem {
    Mem {
        base,
        index: None,
        displacement,
    }
}

pub fn indexed(base: Gpr, index: Gpr, displacement: i32) -> Mem {
    Mem {
        base,
        index: Some((index, Scale::One)),
        displacement,
    }
}

/// ゲストのレジスタ (31 は SP) の欄
pub fn slot(number: u8) -> Mem {
    let reg = if number == 31 {
        Reg::Sp
    } else {
        Reg::X(number)
    };
    at(STATE, state::register(reg).unwrap())
}

pub const LINK_JUMP: Inst = Inst::JumpMemory {
    mem: Mem {
        base: STATE,
        index: Some((ARGUMENT, Scale::Eight)),
        displacement: 0,
    },
};

impl Program {
    /// 変換器の作った物を、1 つずつ変えられる形に戻す。そのまま [`Program::translation`] にすると、同じ物になる
    pub fn from_translation(translation: &Translation) -> Self {
        let mut insts = Vec::new();
        let mut at = 0;
        while at < translation.code.len() {
            let decoded = decode(&translation.code, at).unwrap();
            insts.push(decoded);
            at = decoded.end;
        }
        let target = |decoded: &Decoded| match decoded.flow() {
            Flow::Jump(target) | Flow::Branch(target) => Some(target),
            _ => decoded.code_address(),
        };
        let is_stub = |decoded: &Decoded| {
            let mut stubs = translation.stubs.iter();
            stubs.find(|stub| stub.at + 4 == decoded.end)
        };
        let mut targets: Vec<i64> = insts
            .iter()
            .filter(|decoded| is_stub(decoded).is_none())
            .filter_map(target)
            .collect();
        targets.sort_unstable();
        targets.dedup();
        let label = |target: i64| targets.binary_search(&target).unwrap();
        let mut items = Vec::new();
        for decoded in &insts {
            let start = decoded.start;
            if let Ok(label) = targets.binary_search(&(start as i64)) {
                items.push(Item::Label(label));
            }
            let mut sites = translation.sites.iter();
            if let Some(site) = sites.find(|site| site.at == start) {
                items.push(Item::Site(site.insn));
            }
            let mut links = translation.links.iter();
            let link = links.find(|link| link.at == start + 1);
            items.push(match (decoded.inst, is_stub(decoded), link) {
                (_, Some(stub), _) => Item::Stub(stub.stub),
                (_, _, Some(link)) => Item::Link(link.pc),
                (Inst::Jump { .. }, ..) => Item::Jump(label(target(decoded).unwrap())),
                (Inst::JumpIf { cond, .. }, ..) => {
                    Item::JumpIf(cond, label(target(decoded).unwrap()))
                }
                (Inst::CodeAddress { dst, .. }, ..) => {
                    Item::CodeAddress(dst, label(target(decoded).unwrap()))
                }
                (inst, ..) => Item::Inst(inst),
            });
        }
        Self {
            items,
            insns: translation.insns,
            metered: translation.metered,
        }
    }

    pub fn translation(&self) -> Translation {
        let mut asm = Assembler::default();
        let (mut stubs, mut sites, mut links) = (Vec::new(), Vec::new(), Vec::new());
        let mut labels = std::collections::HashMap::new();
        let mut patches = Vec::new();
        let mut raw: Vec<(usize, &[u8])> = Vec::new();
        for item in &self.items {
            match item {
                Item::Inst(inst) => asm.emit(*inst),
                Item::Bytes(bytes) => {
                    raw.push((asm.position(), bytes));
                    for _ in bytes {
                        asm.emit(Inst::ComplementCarry);
                    }
                }
                Item::Label(label) => {
                    labels.insert(*label, asm.position());
                }
                Item::Jump(label) => {
                    asm.emit(Inst::Jump { relative: 0 });
                    patches.push((asm.position() - 4, *label));
                }
                Item::JumpIf(cond, label) => patches.push((asm.jump_if(*cond), *label)),
                Item::CodeAddress(dst, label) => patches.push((asm.code_address(*dst), *label)),
                Item::Stub(stub) => {
                    asm.emit(Inst::Jump { relative: 0 });
                    stubs.push(StubRef {
                        at: asm.position() - 4,
                        stub: *stub,
                    });
                }
                Item::Site(insn) => sites.push(Site {
                    at: asm.position(),
                    insn: *insn,
                }),
                Item::Link(pc) => {
                    links.push(LinkRef {
                        at: asm.position() + 1,
                        pc: *pc,
                    });
                    let slot = FIRST_SLOT + links.len() as u32 - 1;
                    asm.emit(Inst::MoveImmediate {
                        dst: ARGUMENT,
                        value: state::link_index(slot).into(),
                    });
                }
            }
        }
        for (at, label) in patches {
            asm.patch(at, labels.get(&label).copied().unwrap_or(1 << 20));
        }
        let mut code = asm.finish();
        for (at, bytes) in raw {
            code[at..at + bytes.len()].copy_from_slice(bytes);
        }
        Translation {
            code,
            insns: self.insns,
            metered: self.metered,
            stubs,
            sites,
            links,
        }
    }

    pub fn verify(&self) -> Result<(), Refusal> {
        check(&self.translation())
    }
}

/// 自分の番号だけを割り当てて確かめる
pub fn check(translation: &Translation) -> Result<(), Refusal> {
    let slots = FIRST_SLOT..FIRST_SLOT + translation.links.len() as u32;
    let metered = translation.metered;
    super::verify_for(super::Processor::ALL, PC, translation, metered, slots)
}

/// 変換器が作った物に、[`check`] が割り当てる番号を書き込む
pub fn number_links(translation: &mut Translation) {
    for (number, link) in translation.links.iter().enumerate() {
        let slot = state::link_index(FIRST_SLOT + number as u32);
        translation.code[link.at..link.at + 4].copy_from_slice(&slot.to_le_bytes());
    }
}

type Cold = Box<dyn FnOnce(&mut Block)>;

/// 手本の変換器と同じ形のブロックを組み立てる
#[derive(Default)]
pub struct Block {
    pub program: Program,
    labels: Label,
    cold: Vec<(Label, usize, Cold)>,
    /// 今のゲストの命令
    pub insn: usize,
    /// 命令ごとの先頭
    heads: Vec<Label>,
}

impl Block {
    /// 先頭の課金まで
    pub fn new(insns: usize, metered: bool) -> Self {
        let mut block = Self {
            program: Program {
                items: Vec::new(),
                insns,
                metered,
            },
            ..Self::default()
        };
        block.heads = (0..insns).map(|_| block.label()).collect();
        block.begin();
        block
    }

    pub fn label(&mut self) -> Label {
        self.labels += 1;
        self.labels - 1
    }

    /// 無条件の分岐の後には、INT3 も置く
    pub fn put(&mut self, item: Item) {
        let leaves = match &item {
            Item::Jump(_) | Item::Stub(_) => true,
            Item::Inst(inst) => matches!(
                inst,
                Inst::JumpMemory { .. } | Inst::JumpRegister { .. } | Inst::Return
            ),
            _ => false,
        };
        self.program.items.push(item);
        if leaves {
            self.program.items.push(Item::Inst(Inst::Breakpoint));
        }
    }

    pub fn place(&mut self) -> Label {
        let label = self.label();
        self.put(Item::Label(label));
        label
    }

    pub fn emit(&mut self, inst: Inst) {
        self.put(Item::Inst(inst));
    }

    fn begin(&mut self) {
        let head = self.heads[self.insn];
        self.put(Item::Label(head));
        let metered = self.program.metered;
        if !metered && self.insn > 0 {
            return;
        }
        if metered {
            self.put(Item::Site(self.insn));
        }
        let count = if metered { 1 } else { self.program.insns };
        self.alu_imm(Width::W64, AluOp::Sub, BUDGET, count as i32);
        self.jump_out(Cond::Sign, move |block| {
            block.put(Item::CodeAddress(ARGUMENT, head));
            block.put(Item::Stub(Stub::Budget));
        });
    }

    /// 次のゲストの命令へ
    pub fn next(&mut self) {
        self.insn += 1;
        self.begin();
    }

    /// 条件が合えば、本体の後ろに置く `cold` へ
    pub fn jump_out(&mut self, cond: Cond, cold: impl FnOnce(&mut Block) + 'static) {
        let label = self.label();
        self.put(Item::JumpIf(cond, label));
        self.cold.push((label, self.insn, Box::new(cold)));
    }

    pub fn finish(mut self) -> Program {
        let mut at = 0;
        while at < self.cold.len() {
            let (label, insn, cold) =
                std::mem::replace(&mut self.cold[at], (0, 0, Box::new(|_| {})));
            self.insn = insn;
            self.put(Item::Label(label));
            cold(&mut self);
            at += 1;
        }
        self.program
    }

    pub fn mov(&mut self, dst: Gpr, src: Gpr) {
        self.emit(Inst::Move {
            width: Width::W64,
            dst,
            src,
        });
    }

    pub fn mov32(&mut self, dst: Gpr, src: Gpr) {
        self.emit(Inst::Move {
            width: Width::W32,
            dst,
            src,
        });
    }

    pub fn imm(&mut self, dst: Gpr, value: u64) {
        self.emit(Inst::MoveImmediate { dst, value });
    }

    pub fn load(&mut self, dst: Gpr, mem: Mem) {
        self.load_part(Size::B8, dst, mem);
    }

    pub fn load_part(&mut self, size: Size, dst: Gpr, mem: Mem) {
        self.emit(Inst::Load {
            size,
            extend: Extend::Zero,
            dst,
            mem,
        });
    }

    pub fn store(&mut self, mem: Mem, src: Gpr) {
        self.store_part(Size::B8, mem, src);
    }

    pub fn store_part(&mut self, size: Size, mem: Mem, src: Gpr) {
        self.emit(Inst::Store { size, mem, src });
    }

    pub fn alu(&mut self, width: Width, op: AluOp, dst: Gpr, src: Gpr) {
        self.emit(Inst::Alu {
            width,
            op,
            dst,
            src,
        });
    }

    pub fn alu_imm(&mut self, width: Width, op: AluOp, dst: Gpr, imm: i32) {
        self.emit(Inst::AluImmediate {
            width,
            op,
            dst,
            imm,
        });
    }

    pub fn shift(&mut self, width: Width, op: ShiftOp, dst: Gpr, count: u8) {
        self.emit(Inst::Shift {
            width,
            op,
            dst,
            count,
        });
    }

    pub fn test(&mut self, width: Width, reg: Gpr) {
        self.emit(Inst::Test {
            width,
            a: reg,
            b: reg,
        });
    }

    pub fn wide(&mut self, width: Width, op: WideOp, operand: Gpr) {
        self.emit(Inst::Wide { width, op, operand });
    }

    /// x86 のフラグを NZCV として保存する
    pub fn save_flags(&mut self) {
        self.emit(Inst::FlagsToAh);
        self.emit(Inst::SetIf {
            cond: Cond::Overflow,
            dst: Rax,
        });
        self.store_part(Size::B2, at(STATE, state::FLAGS), Rax);
    }

    pub fn load_flags(&mut self) {
        self.load_part(Size::B2, Rax, at(STATE, state::FLAGS));
        self.emit(Inst::AddAl { imm: 0x7f });
        self.emit(Inst::AhToFlags);
    }

    /// 手本の `tlbCheck`。番地は RAX。ページが RDI に、その中の位置が R8 に入る
    pub fn tlb(&mut self, write: bool, bytes: i32) {
        let tag = state::TLB + if write { 16 } else { 0 };
        self.emit(Inst::Address {
            dst: Rdx,
            mem: at(Rax, bytes - 1),
        });
        self.shift(Width::W64, ShiftOp::LogicalRight, Rdx, 12);
        self.mov(Rsi, Rax);
        self.shift(Width::W64, ShiftOp::LogicalRight, Rsi, 12);
        self.alu_imm(Width::W32, AluOp::And, Rsi, 1023);
        self.shift(Width::W32, ShiftOp::Left, Rsi, 6);
        self.emit(Inst::CompareMemory {
            reg: Rdx,
            mem: indexed(STATE, Rsi, tag),
        });
        let (site, loaded) = (self.label(), self.label());
        self.jump_out(Cond::NotEqual, move |block| {
            block.emit(Inst::CompareMemory {
                reg: Rdx,
                mem: indexed(STATE, Rsi, tag + 32),
            });
            block.load(Rdi, indexed(STATE, Rsi, tag + 40));
            block.put(Item::JumpIf(Cond::Equal, loaded));
            block.put(Item::CodeAddress(ARGUMENT, site));
            block.put(Item::Stub(Stub::Miss));
        });
        self.put(Item::Label(site));
        self.put(Item::Site(self.insn));
        self.load(Rdi, indexed(STATE, Rsi, tag + 8));
        self.put(Item::Label(loaded));
        self.mov32(R8, Rax);
        self.alu_imm(Width::W32, AluOp::And, R8, 0xfff);
    }

    pub fn interrupt_test(&mut self) {
        self.load(Rax, at(STATE, state::INTERRUPT_WORD));
        self.load_part(Size::B4, Rax, at(Rax, 0));
        self.test(Width::W32, Rax);
    }

    /// 次の pc へ
    pub fn jump_to(&mut self, pc: u64) {
        if pc == PC {
            self.interrupt_test();
            let head = self.heads[0];
            self.put(Item::JumpIf(Cond::Equal, head));
            self.put(Item::CodeAddress(ARGUMENT, head));
            self.put(Item::Stub(Stub::LoopInterrupt));
            return;
        }
        if pc < PC || pc / 4096 != PC / 4096 {
            self.interrupt_test();
            self.jump_out(Cond::NotEqual, move |block| {
                block.imm(ARGUMENT, pc);
                block.put(Item::Stub(Stub::Dispatch));
            });
        }
        self.put(Item::Link(pc));
        self.emit(LINK_JUMP);
    }

    pub fn refund(&mut self, insns: usize) {
        if insns > 0 && !self.program.metered {
            self.alu_imm(Width::W64, AluOp::Add, BUDGET, insns as i32);
        }
    }

    /// 条件が合えば、ブロックの外の `pc` へ
    pub fn leave_if(&mut self, cond: Cond, pc: u64) {
        self.jump_out(cond, move |block| {
            block.refund(block.program.insns - block.insn - 1);
            block.jump_to(pc);
        });
    }

    /// 条件が合えば、後ろの命令 `insn` へ
    pub fn skip_if(&mut self, cond: Cond, insn: usize) {
        self.jump_out(cond, move |block| {
            block.refund(insn - block.insn - 1);
            let head = block.heads[insn];
            block.put(Item::Jump(head));
        });
    }

    /// 実行ループに 1 命令を任せる
    pub fn gpr_to_xmm(&mut self, dst: Xmm, src: Gpr) {
        let width = Width::W64;
        self.emit(Inst::GprToXmm { width, dst, src });
    }

    /// RDX を使う
    pub fn load_xmm(&mut self, dst: Xmm, mem: Mem) {
        self.load(Gpr::Rdx, mem);
        self.gpr_to_xmm(dst, Gpr::Rdx);
    }

    pub fn read_xmm(&mut self, dst: Gpr, src: Xmm) {
        let width = Width::W64;
        self.emit(Inst::XmmToGpr { width, dst, src });
    }

    pub fn float(&mut self, op: FloatOp, dst: Xmm, src: Xmm) {
        self.emit(Inst::Float {
            precision: Precision::Double,
            op,
            dst,
            src,
        });
    }

    pub fn shuffle(&mut self, op: ShuffleOp, dst: Xmm, src: Xmm) {
        self.emit(Inst::Shuffle { op, dst, src });
    }

    pub fn packed(&mut self, op: PackedOp, lane: Lane, dst: Xmm, src: Xmm) {
        self.emit(Inst::Packed { op, lane, dst, src });
    }

    pub fn aes(&mut self, op: AesOp, dst: Xmm, src: Xmm) {
        self.emit(Inst::Aes { op, dst, src });
    }

    pub fn sha256(&mut self, op: Sha256Op, dst: Xmm, src: Xmm) {
        self.emit(Inst::Sha256 { op, dst, src });
    }

    pub fn multiply_add(&mut self, dst: Xmm, a: Xmm, b: Xmm) {
        self.emit(Inst::MultiplyAdd {
            precision: Precision::Double,
            negate_product: false,
            negate_addend: false,
            dst,
            a,
            b,
        });
    }

    pub fn compare_float(&mut self, a: Xmm, b: Xmm) {
        self.emit(Inst::CompareFloat {
            precision: Precision::Double,
            signal: false,
            a,
            b,
        });
    }

    pub fn step_if(&mut self, cond: Cond) {
        self.jump_out(cond, |block| {
            let here = block.place();
            block.put(Item::Site(block.insn));
            block.put(Item::CodeAddress(ARGUMENT, here));
            block.put(Item::Stub(Stub::Step));
        });
    }

    /// 手本の終わり方。X0 の番地へ
    pub fn dispatch(&mut self) {
        self.load(ARGUMENT, slot(0));
        self.put(Item::Stub(Stub::Dispatch));
    }
}

pub use Gpr::*;
