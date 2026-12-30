//! 許可したシステムコール以外を使えなくする。
//!
//! 変換後のカーネルのコードやホスト関数に欠陥があり、ワーカーが乗っ取られても、ホストに触れさせない。
//! 許可するのは [`rules`] にある物だけで、ポインタの先は見ない (後から書き換えられるため)。
//!
//! # 違反したとき
//!
//! プロセス全体を終わらせる (`KILL_PROCESS`)。エラーを返すと、乗っ取ったコードが次の手を試せるため。
//! `.so` には、ワーカーがシグナル 31 (SIGSYS) で終わったと見え、`engine_error` になる。
//!
//! 例外は 3 つで、どれもエラーを返し、何もしない。glibc が、断られたら他の方法で続ける。
//!
//! - `openat` は `EACCES`: 無くてもよい設定 (`/proc/sys/vm/overcommit_memory` など) を動作中に読みに行く。スレッドが
//!   使い終わったメモリを返すときに起きる。
//! - `mremap` は `ENOMEM`: 大きな `realloc` で使う。断ると、新しく確保して写す。`RLIMIT_DATA` に数えない領域も
//!   広げられるため、許可しない。
//! - `mprotect` は `ENOMEM`: 書いた後に権限を外すと、`RLIMIT_DATA` に数えられないメモリが残る。使う物は、全て
//!   適用する前に権限を決める ([`Stacks`](crate::task::Stacks))。malloc の領域は 1 つにしてある
//!   ([`share_heap`](super::isolation::share_heap)) ため、動作中には使わない。
//!
//! # libc の違い
//!
//! ワーカーは使う人の環境でビルドするため、対応する glibc (2.34 以上) が使いうる物も入れてある。環境変数は
//! 空なので、glibc の動きを変える設定 (`GLIBC_TUNABLES`) は考えない。足りない物の調べ方は README にある。
//!
//! # 使わない物
//!
//! - `exit`: スレッドが 1 つだけ終わることはない。
//! - `clone`、`set_robust_list`、`rseq` など: スレッドは全て、適用する前に動き始めている。
//! - `recvmsg`、`sendmsg`: fd を受け渡せる。

use std::ffi::{c_int, c_long, c_ushort};
use std::{io, process};

use sandbox_proto::{IMAGE_FD, WORKER_FD};

#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xc000_003e; // AUDIT_ARCH_X86_64
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xc000_00b7; // AUDIT_ARCH_AARCH64

const KILL: u32 = libc::SECCOMP_RET_KILL_PROCESS;
const ALLOW: u32 = libc::SECCOMP_RET_ALLOW;

/// 失われてもよいメモリ (Linux 6.11)。glibc 2.41 以上の `getrandom` が使う。libc crate にはまだない
const MAP_DROPPABLE: c_int = 0x08;

/// 全スレッドに適用する。以後は外せず、緩められない。
///
/// 他のスレッドは、作られただけでなく、動き始めていること。動き始めに使うシステムコールは許可しない。
///
/// `SPEC_ALLOW` は付けない。Linux 5.15 以前の x86_64 では、投機実行への対策が有効になり、その分遅くなりうるが、
/// 信頼できないコードを動かすため、対策を優先する。
pub(super) fn apply() -> io::Result<()> {
    let filter = compile(&rules(process::id()));
    let program = libc::sock_fprog {
        len: c_ushort::try_from(filter.len()).expect("フィルターは短い"),
        filter: filter.as_ptr().cast_mut(),
    };
    // SAFETY: program と、それが指す filter は、呼び出しの間有効
    let result = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            libc::SECCOMP_FILTER_FLAG_TSYNC,
            &raw const program,
        )
    };
    match result {
        0 => Ok(()),
        -1 => Err(io::Error::last_os_error()),
        thread => Err(io::Error::other(format!(
            "スレッド {thread} に適用できない"
        ))),
    }
}

/// 1 つのシステムコールの扱い
struct Rule {
    number: c_long,
    /// 全てを満たすときだけ `result` にする。満たさなければ終わらせる
    conditions: Vec<Condition>,
    result: u32,
}

/// 引数の条件: `mask` をかけた値が、`any_of` のどれかと等しい。
struct Condition {
    argument: u32,
    /// カーネルが 64 ビットとして読む引数。上位 32 ビットが 0 であることも求める。
    ///
    /// `int` の引数では、カーネルは上位を捨てるため、見なくても違う値にはならない。
    wide: bool,
    mask: u32,
    any_of: Vec<u32>,
}

/// `int` の引数が、`any_of` のどれか
fn int(argument: u32, any_of: &[c_int]) -> Condition {
    Condition {
        argument,
        wide: false,
        mask: u32::MAX,
        any_of: any_of.iter().map(|value| *value as u32).collect(),
    }
}

/// `int` の引数が、`bits` 以外のビットを含まない
fn int_within(argument: u32, bits: c_int) -> Condition {
    Condition {
        mask: !bits as u32,
        ..int(argument, &[0])
    }
}

/// 64 ビットの引数が、`bits` 以外のビットを含まない
fn long_within(argument: u32, bits: c_int) -> Condition {
    Condition {
        wide: true,
        ..int_within(argument, bits)
    }
}

/// ポインタの引数が NULL
fn null(argument: u32) -> Condition {
    long_within(argument, 0)
}

/// 許可する物の全て。前から順に調べるため、よく使う物を先に置く。
fn rules(pid: u32) -> Vec<Rule> {
    let allow = |number, conditions| Rule {
        number,
        conditions,
        result: ALLOW,
    };
    let any = |number| allow(number, vec![]);
    // 実行権限と、aarch64 の BTI や MTE を含まない。読み取りだけの物や、触れない物は、RLIMIT_DATA に数えられずに
    // ページテーブルを増やせる
    let data = libc::PROT_READ | libc::PROT_WRITE;

    vec![
        // 待機と、スレッド間の知らせ
        #[cfg(target_arch = "x86_64")]
        any(libc::SYS_poll), // aarch64 にはなく、libc が ppoll を使う
        any(libc::SYS_ppoll),
        any(libc::SYS_read),
        any(libc::SYS_write),
        // PI futex と requeue は、カーネルの欠陥が繰り返し見つかっている
        allow(
            libc::SYS_futex,
            vec![Condition {
                mask: !(libc::FUTEX_PRIVATE_FLAG | libc::FUTEX_CLOCK_REALTIME) as u32,
                ..int(
                    1,
                    &[
                        libc::FUTEX_WAIT,
                        libc::FUTEX_WAKE,
                        libc::FUTEX_WAIT_BITSET,
                        libc::FUTEX_WAKE_BITSET,
                    ],
                )
            }],
        ),
        any(libc::SYS_sched_yield),
        // シグナルで止められた待機の続き
        any(libc::SYS_restart_syscall),
        // 時計。普段は vDSO で済み、使えない環境でだけ呼ばれる
        allow(
            libc::SYS_clock_gettime,
            vec![int(0, &[libc::CLOCK_REALTIME, libc::CLOCK_MONOTONIC])],
        ),
        // 通信路。宛先と、MSG_OOB などの使わない機能を断る
        allow(
            libc::SYS_recvfrom,
            vec![
                int(0, &[WORKER_FD]),
                int_within(3, libc::MSG_DONTWAIT),
                null(4),
            ],
        ),
        allow(
            libc::SYS_sendto,
            vec![
                int(0, &[WORKER_FD]),
                int_within(3, libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL),
                null(4),
            ],
        ),
        // イメージ
        allow(libc::SYS_pread64, vec![int(0, &[IMAGE_FD])]),
        // vsock の接続ごとの Event
        any(libc::SYS_eventfd2),
        any(libc::SYS_close),
        // malloc。実行できるメモリは、作ることも、後から変えることもできない
        allow(
            libc::SYS_mmap,
            vec![
                // 場所を選べると、少ないメモリを離して置き、ページテーブルを増やせる
                null(0),
                Condition {
                    wide: true,
                    ..int(2, &[data])
                },
                // ファイル、共有、MAP_FIXED を断り、MAP_ANONYMOUS を必須にする
                Condition {
                    any_of: vec![libc::MAP_ANONYMOUS as u32],
                    ..long_within(3, libc::MAP_PRIVATE | libc::MAP_NORESERVE | MAP_DROPPABLE)
                },
            ],
        ),
        any(libc::SYS_munmap),
        // 理由はモジュールの説明にある
        Rule {
            number: libc::SYS_mprotect,
            conditions: vec![],
            result: libc::SECCOMP_RET_ERRNO | libc::ENOMEM as u32,
        },
        Rule {
            number: libc::SYS_mremap,
            conditions: vec![],
            result: libc::SECCOMP_RET_ERRNO | libc::ENOMEM as u32,
        },
        allow(
            libc::SYS_madvise,
            vec![int(2, &[libc::MADV_DONTNEED, libc::MADV_HUGEPAGE])],
        ),
        any(libc::SYS_brk),
        any(libc::SYS_getrandom),
        // 理由はモジュールの説明にある
        Rule {
            number: libc::SYS_openat,
            conditions: vec![],
            result: libc::SECCOMP_RET_ERRNO | libc::EACCES as u32,
        },
        // ゲストの trap
        any(libc::SYS_rt_sigreturn),
        any(libc::SYS_sigaltstack),
        // 終了、panic、abort。シグナルは自分にだけ送れる
        any(libc::SYS_exit_group),
        any(libc::SYS_rt_sigaction),
        any(libc::SYS_rt_sigprocmask),
        any(libc::SYS_getpid),
        any(libc::SYS_gettid),
        allow(libc::SYS_tgkill, vec![int(0, &[pid as c_int])]),
        // malloc が壊れたことを、glibc が stderr に書く
        allow(libc::SYS_writev, vec![int(0, &[libc::STDERR_FILENO])]),
        // 最適化しないビルドの std が、閉じる前に fd を確かめる
        allow(libc::SYS_fcntl, vec![int(1, &[libc::F_GETFD])]),
    ]
}

/// `struct seccomp_data` の、番号と CPU の位置
const NUMBER_AT: u32 = 0;
const ARCH_AT: u32 = 4;

/// 引数の下位 32 ビットの位置。上位はその 4 バイト後 (リトルエンディアン)
fn argument_at(index: u32) -> u32 {
    16 + 8 * index
}

/// 許可リストを、カーネルが解釈する BPF にする。
///
/// CPU が違えば KILL。次に、番号が一致する規則を前から探し、条件を 1 つでも満たさなければ KILL、全て
/// 満たせば `result` にする。どの規則とも一致しなければ KILL。
///
/// x32 ABI は、x86_64 と同じ CPU とみなされるが、番号のビット 30 が立つため、どの規則とも一致しない。
fn compile(rules: &[Rule]) -> Vec<libc::sock_filter> {
    let mut filter = vec![
        load(ARCH_AT),
        jump(ARCH, 1, 0),
        finish(KILL),
        load(NUMBER_AT),
    ];
    for rule in rules {
        let mut body: Vec<_> = rule.conditions.iter().flat_map(check).collect();
        body.push(finish(rule.result));
        filter.push(jump(rule.number as u32, 0, body.len()));
        filter.extend(body);
    }
    filter.push(finish(KILL));
    filter
}

/// 条件を満たせば次へ進み、満たさなければ KILL にする。
fn check(condition: &Condition) -> Vec<libc::sock_filter> {
    let low = argument_at(condition.argument);
    let mut code = vec![];
    if condition.wide {
        code.extend([load(low + 4), jump(0, 1, 0), finish(KILL)]);
    }
    code.extend([
        load(low),
        instruction(libc::BPF_ALU | libc::BPF_AND, condition.mask),
    ]);
    // 一致したら、残りの比較と KILL を飛び越える
    let count = condition.any_of.len();
    code.extend((0..count).map(|i| jump(condition.any_of[i], count - i, 0)));
    code.push(finish(KILL));
    code
}

fn load(at: u32) -> libc::sock_filter {
    instruction(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, at)
}

fn finish(result: u32) -> libc::sock_filter {
    instruction(libc::BPF_RET, result)
}

/// 読んだ値が `value` と等しければ `equal`、違えば `different` だけ、命令を飛ばす。
fn jump(value: u32, equal: usize, different: usize) -> libc::sock_filter {
    let skip = |count| u8::try_from(count).expect("規則は短い");
    libc::sock_filter {
        jt: skip(equal),
        jf: skip(different),
        ..instruction(libc::BPF_JMP | libc::BPF_JEQ, value)
    }
}

fn instruction(code: u32, k: u32) -> libc::sock_filter {
    libc::sock_filter {
        code: (code | libc::BPF_K) as u16,
        jt: 0,
        jf: 0,
        k,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::io::Read;
    use std::os::unix::process::ExitStatusExt;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::process::{Command, ExitStatus};
    use std::sync::mpsc;
    use std::time::Duration;
    use std::{env, hint, ptr, thread};

    use sandbox_proto::exit_status;

    use super::*;
    use crate::handle::Handle;
    use crate::mapping::Mapping;
    use crate::memory::RESERVE_BYTES;
    use crate::worker::isolation::{MemoryBudget, limit_resources};

    const CHILD: &str = "PHP_LINUX_TEST_SECCOMP_CHILD";

    /// `test` だけを動かす別のプロセスとして自分を起動し直し、その中でだけ `true` を返す。
    ///
    /// 他のテストと同じプロセスで fork すると、子がその fd を持ち続け、切断が伝わらなくなる。
    pub(crate) fn alone(test: &str) -> bool {
        if env::var_os(CHILD).is_some() {
            return true;
        }
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "--nocapture", test])
            .env(CHILD, "1")
            // ワーカーの share_heap と同じ
            .env("MALLOC_ARENA_MAX", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        // 名前を間違えると、何も動かさずに成功する
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{output:?}"
        );
        false
    }

    /// `body` が panic した子の終了コード
    const FAILED: i32 = 99;

    /// 子プロセスで `prepare` を動かし、ワーカーと同じフィルターをかけてから、その結果を `body` に渡す。
    ///
    /// [`alone`] の中で呼ぶ。glibc は、fork した子でも malloc を使えるようにする。
    pub(crate) fn confined<T>(prepare: impl FnOnce() -> T, body: impl FnOnce(T)) -> ExitStatus {
        // SAFETY: 子は _exit で終わり、親のテストの続きを動かさない。wstatus は書き込める
        unsafe {
            let pid = libc::fork();
            assert!(pid >= 0, "{}", io::Error::last_os_error());
            if pid == 0 {
                libc::alarm(60);
                let result = catch_unwind(AssertUnwindSafe(|| {
                    let prepared = prepare();
                    let (on, off) = (1 as libc::c_ulong, 0 as libc::c_ulong);
                    assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, on, off, off, off), 0);
                    // ワーカーと同じ。終わるたびにコアダンプの処理が動くと、CI では 1 回に 0.1 秒かかる
                    assert_eq!(libc::prctl(libc::PR_SET_DUMPABLE, off, off, off, off), 0);
                    apply().unwrap();
                    body(prepared);
                }));
                libc::_exit(if result.is_ok() { 0 } else { FAILED });
            }
            let mut wstatus = 0;
            assert_eq!(libc::waitpid(pid, &mut wstatus, 0), pid);
            ExitStatus::from_raw(wstatus)
        }
    }

    fn call(number: c_long, arguments: [u64; 6]) -> c_long {
        let [a, b, c, d, e, f] = arguments;
        // SAFETY: テストが渡すのは、このプロセスの Rust の値を壊さない引数だけ
        unsafe { libc::syscall(number, a, b, c, d, e, f) }
    }

    /// 子でその呼び出しだけを行い、許可されたかを返す。引数の指す先には、触れる物を渡さない。
    fn allowed(number: c_long, arguments: [u64; 6]) -> bool {
        let status = confined(
            || (),
            |()| {
                call(number, arguments);
            },
        );
        match (status.code(), status.signal()) {
            (Some(0), None) => true,
            (None, Some(libc::SIGSYS)) => false,
            _ => panic!("{number} {arguments:x?}: {status}"),
        }
    }

    /// `rules` にある番号の全て。増やすときは、ここにも書き、必要な理由を確かめる
    const LISTED: &[c_long] = &[
        #[cfg(target_arch = "x86_64")]
        libc::SYS_poll,
        libc::SYS_ppoll,
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_futex,
        libc::SYS_sched_yield,
        libc::SYS_restart_syscall,
        libc::SYS_clock_gettime,
        libc::SYS_recvfrom,
        libc::SYS_sendto,
        libc::SYS_pread64,
        libc::SYS_eventfd2,
        libc::SYS_close,
        libc::SYS_mmap,
        libc::SYS_munmap,
        libc::SYS_mprotect,
        libc::SYS_mremap,
        libc::SYS_madvise,
        libc::SYS_brk,
        libc::SYS_getrandom,
        libc::SYS_openat,
        libc::SYS_rt_sigreturn,
        libc::SYS_sigaltstack,
        libc::SYS_exit_group,
        libc::SYS_rt_sigaction,
        libc::SYS_rt_sigprocmask,
        libc::SYS_getpid,
        libc::SYS_gettid,
        libc::SYS_tgkill,
        libc::SYS_writev,
        libc::SYS_fcntl,
    ];

    #[test]
    fn everything_else_kills_the_process() {
        if !alone("worker::seccomp::tests::everything_else_kills_the_process") {
            return;
        }
        let listed: Vec<_> = rules(0).iter().map(|rule| rule.number).collect();
        assert_eq!(listed, LISTED);
        // カーネルが seccomp を通さず、決まった場所以外から呼ぶと SIGILL で終わらせる (uretprobe と uprobe)
        let bypasses =
            |number: &c_long| cfg!(target_arch = "x86_64") && [335, 336].contains(number);
        // まだない番号も含める
        let others = (0..600).filter(|number| !listed.contains(number) && !bypasses(number));
        for number in others {
            assert!(!allowed(number, [0; 6]), "{number}");
        }
        for number in [1023, 0x7fff_ffff] {
            assert!(!allowed(number, [0; 6]), "{number}");
        }
        // 違反したスレッドだけでなく、プロセス全体が終わる
        let status = confined_thread(|| {
            call(libc::SYS_getppid, [0; 6]);
        });
        assert_eq!(status.signal(), Some(libc::SIGSYS), "{status}");
    }

    /// 32 ビットの命令を試せない環境でも、CPU を最初に確かめることを保証する
    #[test]
    fn the_architecture_is_checked_first() {
        let filter = compile(&rules(0));
        let start: Vec<_> = filter[..3]
            .iter()
            .map(|i| (i.code, i.jt, i.jf, i.k))
            .collect();
        let code = |bits: u32| bits as u16;
        let expected = [
            (code(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS), 0, 0, 4),
            (
                code(libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K),
                1,
                0,
                ARCH,
            ),
            (code(libc::BPF_RET | libc::BPF_K), 0, 0, KILL),
        ];
        assert_eq!(start, expected);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn other_abis_kill_the_process() {
        if !alone("worker::seccomp::tests::other_abis_kill_the_process") {
            return;
        }
        // x32
        let numbers = rules(0).into_iter().map(|rule| rule.number);
        for number in numbers.chain(512..548) {
            assert!(!allowed(number | 0x4000_0000, [0; 6]), "{number}");
        }

        // 32 ビットの getuid。x86_64 の 24 は、引数を問わず許可する sched_yield で、番号だけ見ると通してしまう
        let getuid = |()| {
            let mut result = 24_i64;
            // SAFETY: getuid はメモリに触れない
            unsafe {
                std::arch::asm!("int 0x80", inout("rax") result, out("r8") _, out("r9") _,
                    out("r10") _, out("r11") _);
            }
            hint::black_box(result);
        };
        let signal = confined(|| (), getuid).signal();
        // 32 ビットに対応しないカーネルでは、命令自体が使えない
        // SAFETY: 子で int 0x80 だけを動かす
        let supported = unsafe {
            let pid = libc::fork();
            if pid == 0 {
                getuid(());
                libc::_exit(0);
            }
            let mut wstatus = 0;
            assert_eq!(libc::waitpid(pid, &mut wstatus, 0), pid);
            wstatus == 0
        };
        let expected = if supported {
            libc::SIGSYS
        } else {
            libc::SIGSEGV
        };
        assert_eq!(signal, Some(expected));
    }

    #[test]
    fn arguments_are_checked() {
        if !alone("worker::seccomp::tests::arguments_are_checked") {
            return;
        }
        const HIGH: u64 = 1 << 32;
        let (r, w, x) = (
            libc::PROT_READ as u64,
            libc::PROT_WRITE as u64,
            libc::PROT_EXEC as u64,
        );
        let mmap = |prot, flags: c_int| {
            let arguments = [0, 4096, prot, flags as u64, -1_i64 as u64, 0];
            allowed(libc::SYS_mmap, arguments)
        };
        let private = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
        for prot in [0, r, w, r | w] {
            let mapped = mmap(prot, private | libc::MAP_NORESERVE);
            assert_eq!(mapped, prot == r | w, "{prot}");
        }
        for at in [4096, HIGH] {
            let arguments = [at, 4096, r | w, private as u64, -1_i64 as u64, 0];
            assert!(!allowed(libc::SYS_mmap, arguments), "{at:x}");
        }
        assert!(mmap(r | w, MAP_DROPPABLE | libc::MAP_ANONYMOUS));
        for prot in [
            x,
            r | x,
            r | w | x,
            r | HIGH,
            r | w | HIGH,
            x | HIGH,
            r | w | 0x10,
            r | w | 0x0100_0000,
        ] {
            assert!(!mmap(prot, private), "{prot:x}");
        }
        for flags in [
            libc::MAP_PRIVATE,
            libc::MAP_SHARED | libc::MAP_ANONYMOUS,
            private | libc::MAP_FIXED,
            private | libc::MAP_HUGETLB,
            private | libc::MAP_LOCKED,
        ] {
            assert!(!mmap(r | w, flags), "{flags:x}");
        }

        let own = u64::from(process::id()); // 親。子の番号とは違う
        let (socket, image) = (WORKER_FD as u64, IMAGE_FD as u64);
        let dontwait = libc::MSG_DONTWAIT as u64;
        let nosignal = libc::MSG_NOSIGNAL as u64;
        let oob = libc::MSG_OOB as u64;
        let private = libc::FUTEX_PRIVATE_FLAG as u64;
        let futex = |op: c_int| (libc::SYS_futex, [0, op as u64 | private, 0, 0, 0, 0]);
        let cases: &[(c_long, [u64; 6], bool)] = &[
            (libc::SYS_recvfrom, [socket, 0, 0, dontwait, 0, 0], true),
            // カーネルは int の上位を捨てる
            (
                libc::SYS_recvfrom,
                [socket | HIGH, 0, 0, dontwait, 0, 0],
                true,
            ),
            (libc::SYS_recvfrom, [image, 0, 0, dontwait, 0, 0], false),
            (libc::SYS_recvfrom, [socket, 0, 0, oob, 0, 0], false),
            (libc::SYS_recvfrom, [socket, 0, 0, dontwait, 8, 0], false),
            (
                libc::SYS_sendto,
                [socket, 0, 0, dontwait | nosignal, 0, 0],
                true,
            ),
            (libc::SYS_sendto, [5, 0, 0, dontwait, 0, 0], false),
            (
                libc::SYS_sendto,
                [socket, 0, 0, dontwait | oob, 0, 0],
                false,
            ),
            (libc::SYS_sendto, [socket, 0, 0, dontwait, 8, 0], false),
            (libc::SYS_sendto, [socket, 0, 0, dontwait, HIGH, 0], false),
            (libc::SYS_pread64, [image, 0, 0, 0, 0, 0], true),
            (libc::SYS_pread64, [socket, 0, 0, 0, 0, 0], false),
            (libc::SYS_writev, [2, 0, 0, 0, 0, 0], true),
            (libc::SYS_writev, [socket, 0, 0, 0, 0, 0], false),
            (libc::SYS_madvise, [0, 0, 4, 0, 0, 0], true),
            (libc::SYS_madvise, [0, 0, 8, 0, 0, 0], false),
            (libc::SYS_madvise, [0, 0, 14, 0, 0, 0], true),
            (libc::SYS_madvise, [0, 0, 100, 0, 0, 0], false),
            (libc::SYS_clock_gettime, [1, 0, 0, 0, 0, 0], true),
            (libc::SYS_clock_gettime, [2, 0, 0, 0, 0, 0], false),
            (libc::SYS_fcntl, [0, 1, 0, 0, 0, 0], true),
            (libc::SYS_fcntl, [0, 0, 0, 0, 0, 0], false),
            (libc::SYS_fcntl, [0, 4, 0, 0, 0, 0], false),
            (libc::SYS_tgkill, [own, own, 0, 0, 0, 0], false),
            (libc::SYS_tgkill, [1, 1, 0, 0, 0, 0], false),
        ];
        for (number, arguments, expected) in cases {
            let actual = allowed(*number, *arguments);
            assert_eq!(actual, *expected, "{number} {arguments:x?}");
        }
        // 終了のタイマーを止めるか延ばす手段
        for number in [
            libc::SYS_timer_create,
            libc::SYS_timer_settime,
            libc::SYS_timer_delete,
            libc::SYS_clock_settime,
            libc::SYS_execve,
            libc::SYS_clone,
        ] {
            assert!(!allowed(number, [0; 6]), "{number}");
        }
        for (op, expected) in [
            (libc::FUTEX_WAKE, true),
            (libc::FUTEX_WAKE_BITSET, true),
            (libc::FUTEX_LOCK_PI, false),
            (libc::FUTEX_CMP_REQUEUE_PI, false),
            (libc::FUTEX_REQUEUE, false),
        ] {
            let (number, arguments) = futex(op);
            assert_eq!(allowed(number, arguments), expected, "futex {op}");
        }
    }

    /// メモリの権限は、広げることも、狭めることも、実行できるようにすることもできない。
    #[test]
    fn protection_never_changes() {
        if !alone("worker::seccomp::tests::protection_never_changes") {
            return;
        }
        let prepare = || {
            let memory = Mapping::reserve(8192).unwrap();
            memory.allow(0, 4096).unwrap();
            memory
        };
        let status = confined(prepare, |memory| {
            for (page, prot) in (0..2).flat_map(|page| (0..8).map(move |prot| (page, prot))) {
                // SAFETY: 断られ、何も変わらない
                let result = unsafe {
                    libc::mprotect(memory.base().as_ptr().add(page * 4096).cast(), 4096, prot)
                };
                let error = io::Error::last_os_error().raw_os_error();
                assert_eq!((result, error), (-1, Some(libc::ENOMEM)), "{page} {prot}");
            }
        });
        assert_eq!(status.code(), Some(0), "{status}");
    }

    /// `openat` は、終わらせずに断る。
    #[test]
    fn opening_a_file_fails() {
        if !alone("worker::seccomp::tests::opening_a_file_fails") {
            return;
        }
        let status = confined(
            || (),
            |()| {
                let error = std::fs::File::open("/dev/null").unwrap_err();
                assert_eq!(error.raw_os_error(), Some(libc::EACCES));
            },
        );
        assert_eq!(status.code(), Some(0), "{status}");
    }

    /// 適用する前から動いていた別のスレッドで `body` を動かす。
    fn confined_thread(body: impl FnOnce() + Send + 'static) -> ExitStatus {
        let prepare = || {
            let (start, started) = mpsc::sync_channel(0);
            let (sender, done) = mpsc::channel();
            thread::spawn(move || {
                started.recv().unwrap();
                started.recv().unwrap();
                body();
                sender.send(()).unwrap();
                // ワーカーと同じく、スレッドは終わらせない
                loop {
                    thread::park();
                }
            });
            // 受け取られるまで待つ
            start.send(()).unwrap();
            (start, done)
        };
        confined(prepare, |(start, done)| {
            start.send(()).unwrap();
            done.recv_timeout(Duration::from_secs(50)).unwrap();
        })
    }

    /// 標準ライブラリと glibc が、必要になってから使う物を通す。スレッドによって malloc の動きが違う。
    fn ordinary_work() {
        // 増やす、縮める、返す
        for size in [1000, 60_000, 1 << 20] {
            let mut blocks: Vec<_> = (0..200).map(|_| vec![1_u8; size]).collect();
            blocks.truncate(1);
            drop(blocks);
        }
        let mut growing = Vec::new();
        for i in 0..2_000_000_u64 {
            growing.push(i);
        }
        hint::black_box(&growing);
        let mut map = HashMap::new();
        map.insert(1, 2);
        let mut random = [0_u8; 16];
        // SAFETY: random は書き込める
        assert_eq!(
            unsafe { libc::getrandom(random.as_mut_ptr().cast(), 16, 0) },
            16
        );
        let handle = Handle::new().unwrap();
        drop(handle.connect(1).unwrap());
        thread::yield_now();
        thread::park_timeout(Duration::from_millis(1));
    }

    #[test]
    fn ordinary_work_is_allowed() {
        if !alone("worker::seccomp::tests::ordinary_work_is_allowed") {
            return;
        }
        let status = confined(|| (), |()| ordinary_work());
        assert_eq!(status.code(), Some(0), "メインスレッド: {status}");
        let status = confined_thread(ordinary_work);
        assert_eq!(status.code(), Some(0), "別のスレッド: {status}");
    }

    const LIMIT: usize = 64 << 20;

    fn limit_memory() {
        let limit = libc::rlimit {
            rlim_cur: LIMIT as u64,
            rlim_max: LIMIT as u64,
        };
        // SAFETY: limit は読み取れる
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_DATA, &limit) }, 0);
    }

    /// 書いたメモリの権限を狭めると、中身は残るのに `RLIMIT_DATA` から外れる。繰り返して、上限より多くのメモリを
    /// 使えないこと。
    #[test]
    fn protection_does_not_hide_memory_from_the_limit() {
        if !alone("worker::seccomp::tests::protection_does_not_hide_memory_from_the_limit") {
            return;
        }
        const LEN: usize = 16 << 20;
        for prot in [libc::PROT_NONE, libc::PROT_READ] {
            let status = confined(limit_memory, |()| {
                let mut taken = 0;
                loop {
                    // SAFETY: 場所を指定しない新しい割り当てで、触れるのはその中だけ
                    unsafe {
                        let at = map_anywhere(LEN);
                        if at == libc::MAP_FAILED {
                            break;
                        }
                        at.write_bytes(1, LEN);
                        libc::mprotect(at, LEN, prot);
                    }
                    taken += LEN;
                    assert!(taken <= LIMIT, "上限を超えて使えた");
                }
            });
            assert_eq!(status.code(), Some(0), "{prot}: {status}");
        }
    }

    fn map_anywhere(len: usize) -> *mut libc::c_void {
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
        // SAFETY: 場所を指定しない新しい割り当てなので、既存のメモリに影響しない
        unsafe { libc::mmap(ptr::null_mut(), len, prot, flags, -1, 0) }
    }

    /// 使ったページを返しても、予約の中には、それを指すページテーブルが残る。離れた所を順に使い、上限に
    /// 数えられないまま増やせないこと。
    #[test]
    fn page_tables_do_not_grow_without_limit() {
        if !alone("worker::seccomp::tests::page_tables_do_not_grow_without_limit") {
            return;
        }
        const TABLE: usize = 2 << 20; // ページテーブル 1 つが指す範囲
        const SPAN: usize = 1 << 40;
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
        let prepare = || {
            let status = std::fs::File::open("/proc/self/status").unwrap();
            // 予約より広い所でも、同じこと
            (real_limits(), Mapping::reserve(SPAN).unwrap(), status)
        };
        let status = confined(prepare, |(_memory, span, mut status)| {
            for at in span.range().step_by(TABLE).take(100_000) {
                let page: *mut libc::c_void = ptr::with_exposed_provenance_mut(at);
                // SAFETY: 自分の予約の中のページだけを変える
                unsafe {
                    if libc::mprotect(page, 4096, libc::PROT_READ | libc::PROT_WRITE) != 0 {
                        break;
                    }
                    page.cast::<u8>().write_volatile(1);
                    libc::munmap(page, 4096);
                    if libc::mmap(page, 4096, libc::PROT_NONE, flags, -1, 0) != page {
                        break;
                    }
                }
            }
            let mut text = [0; 4096];
            let len = status.read(&mut text).unwrap();
            let text = std::str::from_utf8(&text[..len]).unwrap();
            let size = text.lines().find_map(|line| line.strip_prefix("VmPTE:"));
            let size = size.unwrap().trim().strip_suffix(" kB").unwrap();
            assert!(size.parse::<u32>().unwrap() < 16 << 10, "{size} KiB");
        });
        assert_eq!(status.code(), Some(0), "{status}");
    }

    /// 溜めたシグナルは、同じユーザーの全てのプロセスで数える。溜めて、他のワーカーのタイマーを作れなく
    /// できないこと。
    #[test]
    fn queued_signals_do_not_block_other_workers() {
        if !alone("worker::seccomp::tests::queued_signals_do_not_block_other_workers") {
            return;
        }
        let status = confined(real_limits, |_memory| {
            // SAFETY: mask は sigfillset が初期化する。シグナルは自分にだけ送る
            unsafe {
                let mut mask = std::mem::zeroed();
                libc::sigfillset(&mut mask);
                libc::sigprocmask(libc::SIG_SETMASK, &mask, ptr::null_mut());
                let (process, thread) = (libc::getpid(), libc::gettid());
                let sent = libc::syscall(libc::SYS_tgkill, process, thread, libc::SIGRTMIN());
                let error = io::Error::last_os_error().raw_os_error();
                assert_eq!((sent, error), (-1, Some(libc::EAGAIN)));
            }
        });
        assert_eq!(status.code(), Some(0), "{status}");
    }

    /// ワーカーと同じ予約と上限。メモリは 128 MB で、`RLIMIT_DATA` は 600 MiB ほどになる
    fn real_limits() -> Mapping {
        const GUEST: usize = 128 << 20;
        let memory = Mapping::reserve(RESERVE_BYTES).unwrap();
        memory.allow(0, GUEST).unwrap();
        let budget = MemoryBudget::new(128, false);
        limit_resources(&budget, Duration::from_secs(600)).unwrap();
        memory
    }

    /// 予約の残りは、一度に全てを求めても、読み書きできるようにならない。
    #[test]
    fn the_whole_reservation_does_not_become_writable() {
        if !alone("worker::seccomp::tests::the_whole_reservation_does_not_become_writable") {
            return;
        }
        let status = confined(real_limits, |memory| {
            for start in [128 << 20, RESERVE_BYTES / 2, RESERVE_BYTES - (1 << 30)] {
                let error = memory.allow(start, RESERVE_BYTES - start).unwrap_err();
                assert_eq!(error.raw_os_error(), Some(libc::ENOMEM));
            }
        });
        assert_eq!(status.code(), Some(0), "{status}");
    }

    /// メインスレッドのスタックにある番地
    fn main_stack() -> usize {
        unsafe extern "C" {
            static environ: *const *const libc::c_char;
        }
        // SAFETY: 読むだけ。始めの環境変数の文字列は、スタックの一番上にある
        unsafe { *environ as usize }
    }

    /// `RLIMIT_DATA` に数えられないスタックは、写しても、伸ばしても増えない。
    #[test]
    fn the_main_stack_does_not_grow() {
        if !alone("worker::seccomp::tests::the_main_stack_does_not_grow") {
            return;
        }
        let page = main_stack() & !4095;
        let status = confined(real_limits, |_memory| {
            // SAFETY: 断られ、何も変わらない
            let moved = unsafe {
                libc::mremap(
                    ptr::without_provenance_mut(page),
                    4096,
                    1 << 30,
                    libc::MREMAP_MAYMOVE,
                )
            };
            assert_eq!(moved, libc::MAP_FAILED);
            assert_eq!(
                io::Error::last_os_error().raw_os_error(),
                Some(libc::ENOMEM)
            );
        });
        assert_eq!(status.code(), Some(0), "{status}");
        // 分けた後の下側も、伸びない
        for split in [false, true] {
            let status = confined(real_limits, |_memory| {
                // SAFETY: このスレッドのスタックではない。伸びなければ、異常終了する
                unsafe {
                    if split {
                        let hole = ptr::without_provenance_mut(page - (64 << 10));
                        assert_eq!(libc::munmap(hole, 4096), 0);
                    }
                    ptr::without_provenance_mut::<u8>(page - (4 << 20)).write_volatile(1);
                }
            });
            assert_eq!(status.signal(), Some(libc::SIGSEGV), "{split}: {status}");
        }
    }

    /// `mremap` がなくても、大きな `realloc` は続けられる。
    #[test]
    fn large_buffers_can_grow() {
        if !alone("worker::seccomp::tests::large_buffers_can_grow") {
            return;
        }
        let status = confined(real_limits, |_memory| {
            let mut buffer = vec![7_u8; 1 << 20];
            for size in [4 << 20, 32 << 20, 100 << 20] {
                buffer.reserve_exact(size - buffer.len());
                buffer.resize(size, 7);
                assert!(buffer.iter().all(|byte| *byte == 7));
            }
            buffer.truncate(2 << 20);
            buffer.shrink_to_fit();
            assert!(buffer.iter().all(|byte| *byte == 7));
        });
        assert_eq!(status.code(), Some(0), "{status}");
    }

    fn allocate(size: usize) {
        loop {
            hint::black_box(vec![1_u8; size].leak());
        }
    }

    #[test]
    fn failures_still_end_the_process_normally() {
        if !alone("worker::seccomp::tests::failures_still_end_the_process_normally") {
            return;
        }
        let status = confined(crate::worker::exit_on_panic, |()| panic!("from the guest"));
        assert_eq!(status.code(), Some(exit_status::PANIC), "{status}");

        let abort = Some(libc::SIGABRT);
        assert_eq!(confined(|| (), |()| process::abort()).signal(), abort);
        // メモリ不足
        for size in [100, 10_000, 1 << 20] {
            let status = confined(limit_memory, |()| allocate(size));
            assert_eq!(status.signal(), abort, "{size}: {status}");
        }
        // glibc が、壊れたヒープを見つけて文を書く
        let status = confined(
            || Box::into_raw(Box::new([0_u64; 8])),
            // SAFETY: 誤った引数。glibc は必ず見つけて abort する
            |block| unsafe { libc::free(block.cast::<u8>().add(8).cast()) },
        );
        assert_eq!(status.signal(), abort, "{status}");
        // ワーカーの不具合による違反
        let status = confined(
            || (),
            |()| {
                // SAFETY: 異常終了することを確かめる
                unsafe { ptr::null_mut::<u8>().wrapping_add(8).write_volatile(1) }
            },
        );
        assert_eq!(status.signal(), Some(libc::SIGSEGV), "{status}");
    }

    #[test]
    fn each_syscall_has_one_rule() {
        let numbers: Vec<_> = rules(1).iter().map(|rule| rule.number).collect();
        // 同じ番号の 2 つ目の規則は、調べられない
        for (i, number) in numbers.iter().enumerate() {
            assert!(!numbers[..i].contains(number), "{number}");
        }
    }
}
