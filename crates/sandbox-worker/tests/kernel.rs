//! 実際のカーネルでの、起動以外の動作。

#[cfg(not(kernel_linked))]
#[test]
#[ignore = "kernel/out がない。kernel/build.sh を実行する"]
fn kernel() {}

#[cfg(kernel_linked)]
mod common;

#[cfg(kernel_linked)]
mod linked {
    use std::io::{ErrorKind, Read, Write};
    use std::thread;
    use std::time::{Duration, Instant};

    use sandbox_worker::{Exit, Halt, Handle, Vm, VsockStream};

    use super::common::{Machine, PROMPT, TIMEOUT, config};

    #[test]
    fn idle_kernel_does_not_use_the_cpu() {
        const IDLE: Duration = Duration::from_secs(2);
        let start = Instant::now();
        let machine = Machine::boot(config(128));
        machine.wait_for(PROMPT);
        thread::sleep(IDLE);
        // 待機中のカーネルが、別のスレッドからの入力で起きる
        machine.handle.console_input(b"poweroff -f\n");
        let finished = machine.finish();
        assert_eq!(finished.exit, Exit::Halt(Halt::PowerOff));
        let waited = start.elapsed() - finished.cpu;
        assert!(waited > IDLE * 3 / 4, "待ったのは {waited:?} だけ");
    }

    #[test]
    fn timers_wake_the_idle_kernel() {
        let machine = Machine::boot(config(128));
        machine.wait_for(PROMPT);
        let start = Instant::now();
        machine
            .handle
            .console_input(b"sleep 0.3; sleep 0.3; poweroff -f\n");
        assert_eq!(machine.finish().exit, Exit::Halt(Halt::PowerOff));
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(600), "{elapsed:?}");
        assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
    }

    #[test]
    fn finished_tasks_do_not_leave_stacks() {
        let machine = Machine::boot(config(128));
        machine.wait_for(PROMPT);
        let before = machine.handle.tasks();
        assert!(before > 0);
        machine.handle.console_input(
            b"i=0; while [ $i -lt 300 ]; do (:); i=$((i+1)); done; echo forked=$i; poweroff -f\n",
        );
        let handle = machine.handle.clone();
        let finished = machine.finish();
        assert_eq!(finished.exit, Exit::Halt(Halt::PowerOff));
        assert!(finished.console.contains("forked=300\r\n"));
        let peak = handle.peak_tasks();
        assert!(peak < before + 50, "{before} -> {peak}");
    }

    #[test]
    fn console_keeps_only_the_tail() {
        let machine = Machine::boot(config(128));
        machine.wait_for(PROMPT);
        machine
            .handle
            .console_input(b"yes | head -c 100000; echo the-$((1 + 1))nd; poweroff -f\n");
        let handle = machine.handle.clone();
        let finished = machine.finish();
        assert_eq!(finished.exit, Exit::Halt(Halt::PowerOff));
        assert_eq!(handle.console_tail().len(), 64 * 1024);
        assert!(finished.console.contains("the-2nd\r\n"));
    }

    #[test]
    fn reboot_and_panic_are_told_apart_from_power_off() {
        let machine = Machine::boot(config(128));
        machine.wait_for(PROMPT);
        machine.handle.console_input(b"reboot -f\n");
        assert_eq!(machine.finish().exit, Exit::Halt(Halt::Restart));

        let mut without_init = config(128);
        without_init.cmdline = b"console=hvc0 rdinit=/none".to_vec();
        match Machine::boot(without_init).finish().exit {
            Exit::Panic(text) => assert!(text.contains("root"), "{text}"),
            exit => panic!("{exit:?}"),
        }
    }

    #[test]
    fn boots_with_the_smallest_and_the_largest_memory() {
        for memory_mb in [64, 2048] {
            let machine = Machine::boot(config(memory_mb));
            machine.wait_for(PROMPT);
            machine.handle.console_input(b"poweroff -f\n");
            assert_eq!(machine.finish().exit, Exit::Halt(Halt::PowerOff));
        }
    }

    #[test]
    fn invalid_memory_size_is_an_error() {
        for memory_mb in [0, 1, 1 << 20, u32::MAX] {
            let result = Vm::new(config(memory_mb), Handle::new().unwrap());
            assert_eq!(result.err().unwrap().kind(), ErrorKind::InvalidInput);
        }
    }

    /// ゲストのサービスが待ち受けを始めるまで、繋ぎ直す。
    fn connect(machine: &Machine, port: u32) -> VsockStream {
        let start = Instant::now();
        loop {
            let stream = machine.handle.connect(port).unwrap();
            let error = loop {
                match stream.finish_connect() {
                    Ok(()) => return stream,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        assert!(start.elapsed() < TIMEOUT, "{}", machine.console());
                        stream.wait(Some(TIMEOUT));
                    }
                    Err(error) => break error,
                }
            };
            assert_eq!(error.kind(), ErrorKind::ConnectionRefused, "{error}");
            assert!(start.elapsed() < TIMEOUT, "{}", machine.console());
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// `input` を送り切り、相手が閉じるまでに届いたデータを返す。
    fn exchange(mut stream: &VsockStream, mut input: &[u8]) -> Vec<u8> {
        let start = Instant::now();
        let mut output = Vec::new();
        let mut buffer = vec![0; 64 * 1024];
        if input.is_empty() {
            stream.shutdown_write();
        }
        loop {
            assert!(start.elapsed() < TIMEOUT, "残り {}", input.len());
            let mut blocked = true;
            if !input.is_empty() {
                match stream.write(input) {
                    Ok(count) => {
                        input = &input[count..];
                        blocked = false;
                    }
                    Err(error) => assert_eq!(error.kind(), ErrorKind::WouldBlock, "{error}"),
                }
                if input.is_empty() {
                    stream.shutdown_write();
                }
            }
            match stream.read(&mut buffer) {
                Ok(0) => return output,
                Ok(count) => {
                    output.extend(&buffer[..count]);
                    blocked = false;
                }
                Err(error) => assert_eq!(error.kind(), ErrorKind::WouldBlock, "{error}"),
            }
            if blocked {
                stream.wait(Some(TIMEOUT));
            }
        }
    }

    #[test]
    fn session_service_accepts_a_connection_during_boot() {
        // コンソールを待たず、起動と同時に繋ぎ始める
        let machine = Machine::boot(config(128));
        let mut stream = &connect(&machine, 1022);
        // 最初のフレームは OPEN でなければならない。違うと ERROR (5) が返り、接続が閉じる
        stream.write_all(&[2, 0, 0, 0]).unwrap();
        let mut answer = Vec::new();
        let start = Instant::now();
        loop {
            let mut buffer = [0; 256];
            match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => answer.extend(&buffer[..count]),
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    assert!(start.elapsed() < TIMEOUT, "{}", machine.console());
                    stream.wait(Some(TIMEOUT));
                }
                Err(error) => panic!("{error}"),
            }
        }
        assert_eq!(answer.first(), Some(&5), "{answer:?}");

        // 待っている間に VM が止まると、すぐに分かる
        let stream = connect(&machine, 1022);
        let read = |mut stream: &VsockStream| stream.read(&mut [0]).unwrap_err().kind();
        assert_eq!(read(&stream), ErrorKind::WouldBlock);
        machine.wait_for(PROMPT);
        machine.handle.console_input(b"poweroff -f\n");
        stream.wait(Some(TIMEOUT));
        assert_eq!(read(&stream), ErrorKind::ConnectionAborted);
        assert_eq!(machine.finish().exit, Exit::Halt(Halt::PowerOff));
    }

    #[test]
    fn large_data_goes_through_the_guest() {
        // どちらの受信バッファ (256 KiB) よりも大きい
        const SIZE: usize = 600_000;
        let data: Vec<u8> = (0..SIZE as u32)
            .map(|i| (i.wrapping_mul(0x9e37_79b1) >> 24) as u8)
            .collect();
        let machine = Machine::boot(config(128));
        machine.wait_for(PROMPT);
        // 1 本目は両方向に同時に流し、2 本目で、1 本目に送った物を送り返させる
        machine.handle.console_input(
            b"yes | head -c 600000 | kwbox vsock listen 5000 >/tmp/data; \
              kwbox vsock listen 5001 </tmp/data; poweroff -f\n",
        );
        // カーネルが待機に入ってから繋ぎ、割り込みだけで起こす
        machine.wait_for("listening on port 5000");
        thread::sleep(Duration::from_millis(100));
        let lines = exchange(&connect(&machine, 5000), &data);
        assert!(lines == b"y\n".repeat(SIZE / 2), "{} バイト", lines.len());
        let output = exchange(&connect(&machine, 5001), &[]);
        assert!(output == data, "{} バイト", output.len());
        assert_eq!(machine.finish().exit, Exit::Halt(Halt::PowerOff));
    }

    #[test]
    fn connections_without_a_listener_are_refused_both_ways() {
        let machine = Machine::boot(config(128));
        machine.wait_for(PROMPT);
        let stream = machine.handle.connect(5000).unwrap();
        let start = Instant::now();
        let error = loop {
            match stream.finish_connect() {
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    assert!(start.elapsed() < TIMEOUT);
                    stream.wait(Some(TIMEOUT));
                }
                result => break result.unwrap_err(),
            }
        };
        assert_eq!(error.kind(), ErrorKind::ConnectionRefused);

        machine
            .handle
            .console_input(b"kwbox vsock connect 5000 </dev/null; echo status=$?; poweroff -f\n");
        let finished = machine.finish();
        let console = finished.console;
        assert!(
            console.contains("connect: Connection reset by peer"),
            "{console}"
        );
        assert!(console.contains("status=1\r\n"), "{console}");
    }
}
