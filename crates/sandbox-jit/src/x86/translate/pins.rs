//! ゲストのレジスタの読み書き。[`PINS`] にある物はホストのレジスタに、全ては状態の欄にある。
//!
//! 書くときは両方に書く。そのため、どこで戻っても、状態の欄は正しい。

use super::*;
use crate::insn::Reg;
use crate::x86::registers::PINS;

fn pin(reg: Reg) -> Option<Gpr> {
    PINS.iter()
        .find(|(guest, _)| *guest == reg)
        .map(|(_, host)| *host)
}

impl Builder {
    /// `reg` の値を `dst` に入れる。フラグは変えない
    pub(super) fn read(&mut self, dst: Gpr, reg: Reg) {
        match (pin(reg), state::register(reg)) {
            (Some(host), _) => self.asm.copy(dst, host),
            (None, Some(at)) => self.asm.load(dst, field(at)),
            (None, None) => self.asm.set(dst, 0),
        }
    }

    /// `reg` の値を持つホストのレジスタ。固定していなければ `scratch` に入れる。読むだけにする
    pub(super) fn held(&mut self, scratch: Gpr, reg: Reg) -> Gpr {
        pin(reg).unwrap_or_else(|| {
            self.read(scratch, reg);
            scratch
        })
    }

    /// `reg` の新しい値を計算する場所。固定していなければ `scratch`。最後に [`Builder::write`] に渡す
    pub(super) fn result(&self, scratch: Gpr, reg: Reg) -> Gpr {
        pin(reg).unwrap_or(scratch)
    }

    /// `src` の 64 ビットを `reg` に書く。フラグは変えない
    pub(super) fn write(&mut self, reg: Reg, src: Gpr) {
        let Some(at) = state::register(reg) else {
            return;
        };
        if let Some(host) = pin(reg).filter(|host| *host != src) {
            self.asm.copy(host, src);
        }
        self.asm.store(field(at), src);
    }

    /// `src` の下位 `width` を、ゼロ拡張して `reg` に書く。`src` の上位は壊れる
    pub(super) fn write_width(&mut self, width: Width, reg: Reg, src: Gpr) {
        if width == Width::W32 && reg != Reg::Zr {
            self.asm.emit(Inst::Move {
                width,
                dst: src,
                src,
            });
        }
        self.write(reg, src);
    }
}
