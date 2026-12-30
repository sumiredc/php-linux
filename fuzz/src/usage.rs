//! 処理が使ったスタックと CPU 時間。

use std::arch::asm;
use std::time::Duration;

/// 調べるスタックの深さ。これより深く使っても、この値になる
const DEPTH: usize = 128 << 10;

/// 埋める 8 バイトの数。SP のすぐ下は、この処理が使うため残す
const WORDS: usize = DEPTH / 8 - 32;

const PAINT: u64 = 0x5afe_57ac_5afe_57ac;

/// `f` を動かし、使ったスタックの大きさを返す。
///
/// 今より下を決まった値で埋めておき、変わった所を調べる。AddressSanitizer は、変数をヒープに移すことも、間に隙間を
/// 置くこともあるため、製品での値とは違う
#[inline(never)]
pub fn stack_during<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let top: usize;
    // SAFETY: SP の下だけに書く。メインスレッドのスタックは、触った所まで伸びる。テストのスレッドにも、DEPTH より多くある。
    // 埋める間は何も呼ばないため、他のフレームは壊れない
    unsafe {
        #[cfg(target_arch = "x86_64")]
        asm!(
            "mov {top}, rsp",
            "lea rdi, [{top} - {depth}]",
            "rep stosq",
            top = out(reg) top,
            depth = const DEPTH,
            inout("rcx") WORDS => _,
            out("rdi") _,
            in("rax") PAINT,
            options(nostack),
        );
        #[cfg(target_arch = "aarch64")]
        asm!(
            "mov {top}, sp",
            "sub {at}, {top}, {depth}",
            "2:",
            "str {paint}, [{at}], #8",
            "subs {count}, {count}, #1",
            "b.ne 2b",
            top = out(reg) top,
            at = out(reg) _,
            depth = in(reg) DEPTH,
            count = inout(reg) WORDS => _,
            paint = in(reg) PAINT,
            options(nostack),
        );
    }
    let value = f();
    let left: usize;
    // SAFETY: 上で埋めた範囲を読むだけ。Rust で書くと、カバレッジの計測で遅くなる
    unsafe {
        #[cfg(target_arch = "x86_64")]
        asm!(
            "repe scasq",
            // 違う値の分も引いてある。全て同じなら、0 で終わる
            "je 2f",
            "inc rcx",
            "2:",
            inout("rcx") WORDS => left,
            inout("rdi") top - DEPTH => _,
            in("rax") PAINT,
            options(nostack, readonly),
        );
        #[cfg(target_arch = "aarch64")]
        asm!(
            "2:",
            "ldr {read}, [{at}], #8",
            "cmp {read}, {paint}",
            "b.ne 3f",
            "subs {count}, {count}, #1",
            "b.ne 2b",
            "3:",
            read = out(reg) _,
            at = inout(reg) top - DEPTH => _,
            count = inout(reg) WORDS => left,
            paint = in(reg) PAINT,
            options(nostack, readonly),
        );
    }
    (value, DEPTH - 8 * (WORDS - left))
}

/// `f` を動かし、このスレッドが使った CPU 時間を返す。待たされた時間は入らない
pub fn cpu_time_during<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let now = || {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: 書き込み先は正しい
        let status = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
        assert_eq!(status, 0);
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    };
    let before = now();
    let value = f();
    (value, now() - before)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stack_is_measured() {
        let use_stack = |size| {
            #[inline(never)]
            fn deep(left: usize) -> usize {
                let bytes = std::hint::black_box([1_u8; 1024]);
                if left > 0 {
                    deep(left - 1)
                } else {
                    bytes[left].into()
                }
            }
            stack_during(|| deep(size)).1
        };
        let (shallow, deep) = (use_stack(0), use_stack(20));
        assert!((1024..8192).contains(&shallow), "{shallow}");
        assert!((21 << 10..DEPTH).contains(&deep), "{deep}");
        // 深すぎても、上限より大きいことは分かる
        assert!(use_stack(200) > DEPTH - 2048);
    }
}
