//! ホストの CPU にある命令。

use super::{Inst, Lane, PackedOp, ShuffleOp};

/// 起動時に確かめる、x86_64 の全ての CPU にあるとは限らない命令。ないのに動かすと、プロセスが止まる
#[derive(Clone, Copy, Debug)]
pub struct Processor {
    pub ssse3: bool,
    pub sse4_1: bool,
    pub fma: bool,
    pub f16c: bool,
    /// AES-NI
    pub aes: bool,
    pub pclmulqdq: bool,
    /// SHA-NI
    pub sha: bool,
}

impl Processor {
    pub const ALL: Self = Self {
        ssse3: true,
        sse4_1: true,
        fma: true,
        f16c: true,
        aes: true,
        pclmulqdq: true,
        sha: true,
    };

    /// 1 回目に CPUID を呼び、後は覚えた値を返す。システムコールは使わない。
    ///
    /// x86_64 でないホストでは、機械語を動かさずに形だけを確かめるため、全てあることにする
    pub fn current() -> Self {
        #[cfg(feature = "fuzzing")]
        if let Some(processor) = crate::fuzzing::processor() {
            return processor;
        }
        // FMA と F16C は VEX の形で、OS が YMM を保存しないと、CPU にあっても動かない。"avx" は OS の対応 (XCR0) も
        // 見るが、"f16c" は CPUID のビットしか見ない
        #[cfg(target_arch = "x86_64")]
        let vex = std::arch::is_x86_feature_detected!("avx");
        #[cfg(target_arch = "x86_64")]
        return Self {
            ssse3: std::arch::is_x86_feature_detected!("ssse3"),
            sse4_1: std::arch::is_x86_feature_detected!("sse4.1"),
            fma: std::arch::is_x86_feature_detected!("fma") && vex,
            f16c: std::arch::is_x86_feature_detected!("f16c") && vex,
            aes: std::arch::is_x86_feature_detected!("aes"),
            pclmulqdq: std::arch::is_x86_feature_detected!("pclmulqdq"),
            sha: std::arch::is_x86_feature_detected!("sha"),
        };
        #[cfg(not(target_arch = "x86_64"))]
        Self::ALL
    }

    pub fn runs(self, inst: &Inst) -> bool {
        match inst {
            Inst::Shuffle {
                op: ShuffleOp::Bytes,
                ..
            } => self.ssse3,
            Inst::Packed { op, lane, .. } => self.sse4_1 || is_sse2(*op, *lane),
            Inst::RoundFloat { .. } | Inst::WidenPacked { .. } => self.sse4_1,
            Inst::MultiplyAdd { .. } => self.fma,
            Inst::HalfToSingle { .. } | Inst::SingleToHalf { .. } => self.f16c,
            Inst::Aes { .. } => self.aes,
            Inst::CarrylessMultiply { .. } => self.pclmulqdq,
            Inst::Sha256 { .. } => self.sha,
            _ => true,
        }
    }
}

/// どの x86_64 の CPU にもある。他は SSE4.1
fn is_sse2(op: PackedOp, lane: Lane) -> bool {
    match op {
        PackedOp::Add | PackedOp::Subtract | PackedOp::Equal | PackedOp::Greater => true,
        PackedOp::MaximumSigned | PackedOp::MinimumSigned | PackedOp::Multiply => {
            lane == Lane::Word
        }
        PackedOp::MaximumUnsigned | PackedOp::MinimumUnsigned => lane == Lane::Byte,
    }
}
