//! ゲストの CPU の、なくてもよい拡張。

/// `kw_emu.h` の `KW_ISA_*` の集まり。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Features(u64);

impl Features {
    pub const NONE: Self = Self(0);
    /// AESE など
    pub const AES: Self = Self(1 << 0);
    /// 64 ビットの要素の PMULL
    pub const PMULL: Self = Self(1 << 1);
    pub const SHA1: Self = Self(1 << 2);
    /// SHA256H など
    pub const SHA2: Self = Self(1 << 3);
    pub const CRC32: Self = Self(1 << 4);
    /// CAS、SWP、LDADD など
    pub const LSE: Self = Self(1 << 5);
    pub const SHA512: Self = Self(1 << 6);
    /// EOR3、RAX1 など
    pub const SHA3: Self = Self(1 << 7);
    /// FJCVTZS
    pub const JSCVT: Self = Self(1 << 8);
    /// SDOT、UDOT
    pub const DOTPROD: Self = Self(1 << 9);

    /// `kw_set_isa` などの値から作る。
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    /// ID_AA64ISAR0_EL1 と ID_AA64ISAR1_EL1 の値から作る。
    pub const fn from_registers(isar0: u64, isar1: u64) -> Self {
        // レジスタの値、4 ビットの欄の位置、これ以上なら有効になる値。KW_ISA_* のビットの順
        let fields = [
            (isar0, 4, 1),  // AES
            (isar0, 4, 2),  // PMULL
            (isar0, 8, 1),  // SHA1
            (isar0, 12, 1), // SHA2
            (isar0, 16, 1), // CRC32
            (isar0, 20, 2), // LSE
            (isar0, 12, 2), // SHA512
            (isar0, 32, 1), // SHA3
            (isar1, 12, 1), // JSCVT
            (isar0, 44, 1), // DOTPROD
        ];
        let mut bits = 0;
        let mut number = 0;
        while number < fields.len() {
            let (value, at, least) = fields[number];
            if value >> at & 15 >= least {
                bits |= 1 << number;
            }
            number += 1;
        }
        Self(bits)
    }

    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_show_the_features() {
        for (isar0, isar1, bits) in [
            (0, 0, 0),
            (1 << 4, 0, 1 << 0),
            (2 << 4, 0, 1 << 0 | 1 << 1),
            (1 << 8, 0, 1 << 2),
            (1 << 12, 0, 1 << 3),
            (2 << 12, 0, 1 << 3 | 1 << 6),
            (1 << 16, 0, 1 << 4),
            (1 << 20, 0, 0), // 予約された値
            (2 << 20, 0, 1 << 5),
            (1 << 32, 0, 1 << 7),
            (1 << 44, 0, 1 << 9),
            (0, 1 << 12, 1 << 8),
            // 他の欄は見ない
            (!(0xf << 44 | 0xf << 32 | 0xff_fff0), !0xf000, 0),
        ] {
            let actual = Features::from_registers(isar0, isar1);
            assert_eq!(actual, Features::from_bits(bits), "{isar0:#x} {isar1:#x}");
        }
    }
}
