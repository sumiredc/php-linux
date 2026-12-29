//! ホストの CPU にある命令。

use super::Inst;

/// 起動時に確かめる、x86_64 の全ての CPU にあるとは限らない命令。ないのに動かすと、プロセスが止まる
#[derive(Clone, Copy, Debug)]
pub struct Processor {
    pub sse4_1: bool,
    pub fma: bool,
    pub f16c: bool,
}

impl Processor {
    pub const ALL: Self = Self {
        sse4_1: true,
        fma: true,
        f16c: true,
    };

    /// 1 回目に CPUID を呼び、後は覚えた値を返す。システムコールは使わない。
    ///
    /// x86_64 でないホストでは、機械語を動かさずに形だけを確かめるため、全てあることにする
    pub fn current() -> Self {
        #[cfg(target_arch = "x86_64")]
        return Self {
            sse4_1: std::arch::is_x86_feature_detected!("sse4.1"),
            // どちらも VEX の形なので、OS が YMM を保存することも、合わせて確かめる
            fma: std::arch::is_x86_feature_detected!("fma"),
            f16c: std::arch::is_x86_feature_detected!("f16c"),
        };
        #[cfg(not(target_arch = "x86_64"))]
        Self::ALL
    }

    pub fn runs(self, inst: &Inst) -> bool {
        match inst {
            Inst::RoundFloat { .. } => self.sse4_1,
            Inst::MultiplyAdd { .. } => self.fma,
            Inst::HalfToSingle { .. } | Inst::SingleToHalf { .. } => self.f16c,
            _ => true,
        }
    }
}
