//! コマンドの実行時間のうち、`kw_run` の中 (ゲストの計算) にいる割合を測る。`bench/kw-run.sh` から使う。
//!
//! JIT が速くできるのは `kw_run` の中だけなので、割合が s なら、全体は 1 / (1 - s) 倍より速くならない。
//!
//! 製品のコードには測る仕組みを入れず、リンカの `--wrap` で `kw_run` の呼び出しをここへ向ける (`build.rs`)。
//! 測ること自体の負荷で値が歪んでいないかを、次の 3 つを比べて確かめる。
//! - 測らない: 実行時間の基準
//! - 時計: `kw_run` の前後で時計を読み、差を足す
//! - 標本: 入ったときと出たときに印だけを付け、別のスレッドが一定の間隔で印を見る
//!
//! 引数: イメージのファイル、回数。標準入力: `名前、引数の数、引数...` の繰り返し (それぞれ NUL で終わる)

#[cfg(not(kernel_linked))]
fn main() {
    panic!("kernel/out がない。kernel/build.sh を実行する");
}

#[cfg(kernel_linked)]
#[path = "../tests/common/mod.rs"]
mod common;

#[cfg(kernel_linked)]
fn main() {
    linked::main();
}

#[cfg(kernel_linked)]
mod linked {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::Read;
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, Ordering::Relaxed};
    use std::time::{Duration, Instant};
    use std::{env, io, mem, thread};

    use sandbox_worker::session::{self, Command, Session};
    use sandbox_worker::{Exit, Halt, Image, JitSettings, call_c, host_functions};

    use super::common::{Machine, SUCCESS, TIMEOUT, config, wait};

    #[derive(Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    enum Mode {
        Off,
        Clock,
        Sample,
    }

    static MODE: AtomicU8 = AtomicU8::new(Mode::Off as u8);
    static CALLS: AtomicU64 = AtomicU64::new(0);
    static NANOS: AtomicU64 = AtomicU64::new(0);
    static INSIDE: AtomicBool = AtomicBool::new(false);
    /// カーネルを動かすスレッド
    static THREAD: AtomicI32 = AtomicI32::new(0);
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);

    unsafe extern "C" {
        fn __real_w2c_kernel_kw_run(kernel: *mut c_void, cpu: u64, regs: u64) -> u32;
    }

    host_functions! {
        fn __wrap_w2c_kernel_kw_run(kernel: *mut c_void, cpu: u64, regs: u64) -> u32 {
            // SAFETY: カーネルが渡した引数を、そのまま使う。呼ぶ間、ロックなどを持たない
            let run = || unsafe { call_c(|| __real_w2c_kernel_kw_run(kernel, cpu, regs)) };
            let mode = MODE.load(Relaxed);
            // 数えるのも測るときだけにして、測らないときの負荷を減らす
            let kind = if mode == Mode::Clock as u8 {
                CALLS.fetch_add(1, Relaxed);
                let start = START.elapsed();
                let kind = run();
                let nanos = (START.elapsed() - start).as_nanos() as u64;
                NANOS.fetch_add(nanos, Relaxed);
                kind
            } else if mode == Mode::Sample as u8 {
                INSIDE.store(true, Relaxed);
                let kind = run();
                INSIDE.store(false, Relaxed);
                kind
            } else {
                if THREAD.load(Relaxed) == 0 {
                    // SAFETY: 引数に条件はない
                    THREAD.store(unsafe { libc::gettid() }, Relaxed);
                }
                run()
            };
            Ok(kind)
        }
    }

    /// カーネルを動かすスレッドが使った CPU 時間
    fn thread_time() -> Duration {
        // clock_gettime(2) の、スレッドごとの時計の番号 (pthread_getcpuclockid と同じ)
        let clock = !THREAD.load(Relaxed) << 3 | 6;
        // SAFETY: 全て 0 でも正しい
        let mut time: libc::timespec = unsafe { mem::zeroed() };
        // SAFETY: time は書き込める
        assert_eq!(unsafe { libc::clock_gettime(clock, &mut time) }, 0);
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }

    struct Measured {
        elapsed: Duration,
        /// カーネルのスレッドの CPU 時間
        cpu: Duration,
        /// `elapsed` のうち `kw_run` の中にいた割合。測らないときは NaN
        share: f64,
        calls: u64,
        instructions: u64,
    }

    fn measure(machine: &Machine, mode: Mode, args: &[&str]) -> Measured {
        const INTERVAL: Duration = Duration::from_micros(100);
        MODE.store(mode as u8, Relaxed);
        CALLS.store(0, Relaxed);
        NANOS.store(0, Relaxed);
        let instructions = || {
            let stats = machine.handle.jit_stats();
            stats.translated + stats.kwemu
        };
        let before = (thread_time(), instructions());
        let done = AtomicBool::new(false);
        let start = Instant::now();
        let (elapsed, sampled) = thread::scope(|scope| {
            let sampler = scope.spawn(|| {
                let (mut inside, mut total) = (0u64, 0u64);
                while mode == Mode::Sample && !done.load(Relaxed) {
                    thread::sleep(INTERVAL);
                    inside += u64::from(INSIDE.load(Relaxed));
                    total += 1;
                }
                inside as f64 / total as f64
            });
            let output = machine.run(args, b"");
            let elapsed = start.elapsed();
            done.store(true, Relaxed);
            assert_eq!(output.end, SUCCESS, "{:?}", output.text());
            (elapsed, sampler.join().unwrap())
        });
        let measured = Measured {
            elapsed,
            cpu: thread_time() - before.0,
            share: match mode {
                Mode::Off => f64::NAN,
                Mode::Clock => NANOS.load(Relaxed) as f64 / elapsed.as_nanos() as f64,
                Mode::Sample => sampled,
            },
            calls: CALLS.load(Relaxed),
            instructions: instructions() - before.1,
        };
        MODE.store(Mode::Off as u8, Relaxed);
        INSIDE.store(false, Relaxed);
        measured
    }

    /// 最小〜最大
    fn range(values: impl Iterator<Item = f64>, digits: usize) -> String {
        let (low, high) = values.fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
            (low.min(value), high.max(value))
        });
        format!("{low:.digits$}〜{high:.digits$}")
    }

    fn power_off(machine: Machine) {
        let command = Command::new(&["poweroff", "-f"], [("LANG", "C")], "/", "root").unwrap();
        let mut session = Session::new(machine.connect(session::PORT), command);
        // 終了状態は届かず、エラーになる
        while session.poll().is_ok() {
            wait(&session, TIMEOUT);
        }
        assert_eq!(machine.finish().exit, Exit::Halt(Halt::PowerOff));
    }

    pub fn main() {
        // cargo bench は、最後に --bench を足す
        let args: Vec<_> = env::args().skip(1).filter(|arg| arg != "--bench").collect();
        let [image, rounds] = &args[..] else {
            panic!("引数: イメージのファイル、回数");
        };
        let rounds: usize = rounds.parse().unwrap();
        let mut input = String::new();
        io::stdin().read_to_string(&mut input).unwrap();
        let mut input = input.split_terminator('\0');
        let mut workloads = Vec::new();
        while let Some(name) = input.next() {
            let count = input.next().unwrap().parse().unwrap();
            workloads.push((name, input.by_ref().take(count).collect::<Vec<_>>()));
        }

        LazyLock::force(&START);
        let boot = |jit| {
            // 前の VM のスレッドは終わっているが、番号を覚え直す
            THREAD.store(0, Relaxed);
            let mut config = config(256);
            config.image = Some(Image::new(File::open(image).unwrap()).unwrap());
            config.jit = jit;
            let machine = Machine::boot(config);
            for (_, args) in &workloads {
                // イメージを読む時間を除く
                assert_eq!(machine.run(args, b"").end, SUCCESS);
            }
            machine
        };
        const MODES: [Mode; 3] = [Mode::Off, Mode::Clock, Mode::Sample];
        for (title, jit) in [
            ("JIT なし", None),
            ("JIT あり", Some(JitSettings::default())),
        ] {
            let machine = boot(jit);
            println!("{title}\n");
            println!(
                "| 処理 | 時間 (ms、測らない) | 時間 (ms、時計) | CPU 時間 / 時間 (%) | kw_run の割合 (%、時計) | (%、標本) \
                 | kw_run の回数 | 命令 (100 万) |"
            );
            println!("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |");
            for (name, args) in &workloads {
                // 他の処理の影響が偏らないように、交互に測る
                let results: Vec<_> = (0..rounds)
                    .map(|_| MODES.map(|mode| measure(&machine, mode, args)))
                    .collect();
                let column = |mode: usize, value: fn(&Measured) -> f64, digits| {
                    range(results.iter().map(|round| value(&round[mode])), digits)
                };
                let millis = |m: &Measured| m.elapsed.as_secs_f64() * 1e3;
                println!(
                    "| {name} | {} | {} | {} | {} | {} | {} | {} |",
                    column(0, millis, 0),
                    column(1, millis, 0),
                    column(
                        0,
                        |m| m.cpu.as_secs_f64() / m.elapsed.as_secs_f64() * 100.0,
                        1
                    ),
                    column(1, |m| m.share * 100.0, 1),
                    column(2, |m| m.share * 100.0, 1),
                    column(1, |m| m.calls as f64, 0),
                    column(1, |m| m.instructions as f64 / 1e6, 1),
                );
            }
            println!();
            power_off(machine);
        }
    }
}
