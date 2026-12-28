//! 起動、シェルのコマンド、電源断。
//!
//! プロセス全体の最大 RSS を測るため、このファイルにはテストを 1 つだけ置く。
#![cfg(kernel_linked)]

mod common;

use std::fs;
use std::io::{self, Write};
use std::time::Instant;

use common::{Machine, PROMPT, config};
use sandbox_worker::{Exit, Halt};

#[test]
fn boots_runs_commands_and_powers_off() {
    let config = config(128);
    let start = Instant::now();
    let machine = Machine::boot(config);
    machine.wait_for(PROMPT);
    let ready = start.elapsed();

    // 入力がそのまま表示されるため、コマンドの文字列には現れない形の出力で確かめる
    machine.handle.console_input(
        b"uname -sm; echo $((6 * 7))-$(echo nested | wc -c); false; echo status=$?\npoweroff -f\n",
    );
    let handle = machine.handle.clone();
    let finished = machine.finish();
    let total = start.elapsed();

    let console = &finished.console;
    assert_eq!(finished.exit, Exit::Halt(Halt::PowerOff), "{console}");
    for expected in ["Linux aarch64\r\n", "\n42-7\r\n", "\nstatus=1\r\n"] {
        assert!(
            console.contains(expected),
            "{expected:?} がない:\n{console}"
        );
    }
    assert_eq!(handle.tasks(), 0);

    // eprintln! と違い、成功しても表示される
    writeln!(
        io::stderr(),
        "起動: {} ms, 電源断まで: {} ms, 最大 RSS: {}, 最大タスク数: {}",
        ready.as_millis(),
        total.as_millis(),
        max_rss(),
        handle.peak_tasks(),
    )
    .unwrap();
}

fn max_rss() -> String {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));
    line.unwrap().trim().to_owned()
}
