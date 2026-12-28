//! 実際のカーネルでの、起動以外の動作。

#[cfg(not(kernel_linked))]
#[test]
#[ignore = "kernel/out がない。kernel/build.sh を実行する"]
fn kernel() {}

#[cfg(kernel_linked)]
mod common;

#[cfg(kernel_linked)]
mod linked {
    use std::io::ErrorKind;
    use std::thread;
    use std::time::{Duration, Instant};

    use sandbox_worker::{Exit, Halt, Handle, Vm};

    use super::common::{Machine, PROMPT, config};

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
}
