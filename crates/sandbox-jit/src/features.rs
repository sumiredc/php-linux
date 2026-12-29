//! ゲストの CPU の、なくてもよい拡張。

/// `kw_emu.h` の `KW_ISA_*` の集まり。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Features(u64);

impl Features {
    pub const NONE: Self = Self(0);
    pub const CRC32: Self = Self(1 << 4);
    /// CAS、SWP、LDADD など
    pub const LSE: Self = Self(1 << 5);

    /// `kw_set_isa` などの値から作る。
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}
