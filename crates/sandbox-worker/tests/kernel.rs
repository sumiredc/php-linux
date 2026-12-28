//! 変換したカーネルを実際にリンクし、このランタイムの上で動くことを確かめる。
//!
//! ホスト関数はまだないため、最初の呼び出しで trap させる。実装したら (#5)、起動テストに置き換える。

#[cfg(not(kernel_linked))]
#[test]
#[ignore = "kernel/out がない。kernel/build.sh を実行する"]
fn kernel() {}

#[cfg(kernel_linked)]
mod linked {
    use std::ffi::c_void;
    use std::mem::{self, offset_of};
    use std::ptr;

    use sandbox_worker::{Memory, RawFuncRefTable, RawMemory, Runtime, Stack, Step, Task, Trap};

    /// `kernel.h` の `w2c_kernel`
    #[repr(C)]
    struct Kernel {
        unkernel: *mut c_void,
        wasi: *mut c_void,
        memory: *mut RawMemory,
        stack_pointer: u64,
        globals: [u64; 5],
        table: RawFuncRefTable,
    }

    unsafe extern "C" {
        static wasm2c_kernel_min_env_memory: u64;
        static wasm2c_kernel_max_env_memory: u64;
        /// `env` は `w2c_env_memory` にそのまま渡る
        fn wasm2c_kernel_instantiate(
            kernel: *mut Kernel,
            env: *mut RawMemory,
            unkernel: *mut c_void,
            wasi: *mut c_void,
        );
        fn wasm2c_kernel_free(kernel: *mut Kernel);
        fn w2c_kernel_0x5F_indirect_function_table(kernel: *mut Kernel) -> *mut RawFuncRefTable;
        fn w2c_kernel_0x5Fstart(kernel: *mut Kernel);
        fn w2c_kernel_ret_from_fork(kernel: *mut Kernel, prev: u64, next: u64);
        fn wasm_rt_trap(code: u32) -> !;
    }

    #[unsafe(no_mangle)]
    extern "C" fn w2c_env_memory(env: *mut RawMemory) -> *mut RawMemory {
        env
    }

    /// instantiate してから `entry` を呼ぶ。どちらも Task の中で動かす。
    fn run(entry: unsafe fn(*mut Kernel)) -> Step<()> {
        let runtime = Runtime::new().unwrap();
        // SAFETY: 書き換えない定数
        let (min, max) = unsafe { (wasm2c_kernel_min_env_memory, wasm2c_kernel_max_env_memory) };
        let memory = Memory::new(min.max(1024), max).unwrap();
        // SAFETY: 整数とポインタだけで、全て 0 でも正しい
        let mut kernel: Kernel = unsafe { mem::zeroed() };
        let pointer = &raw mut kernel;
        let raw = memory.as_ptr();

        // SAFETY: kernel と memory は、Task を捨てた後まで生きている
        let mut task = unsafe {
            Task::<()>::new(Stack::new(512 * 1024).unwrap(), move |_| {
                wasm2c_kernel_instantiate(pointer, raw, ptr::null_mut(), ptr::null_mut());
                entry(pointer);
            })
        };
        let step = runtime.resume(&mut task, &memory);
        drop(task);

        // SAFETY: カーネルはもう動いていない
        unsafe {
            let table = w2c_kernel_0x5F_indirect_function_table(pointer);
            assert_eq!(table as usize - pointer as usize, offset_of!(Kernel, table));
            assert!((*table).size > 0);
            assert!(!(*table).data.is_null());
            wasm2c_kernel_free(pointer);
            assert!((*pointer).table.data.is_null());
        }
        step
    }

    #[test]
    fn runs_until_the_first_host_function() {
        // SAFETY: instantiate 済みの kernel が渡る
        let step = run(|kernel| unsafe { w2c_kernel_0x5Fstart(kernel) });
        assert_eq!(step, Step::Trap(Trap::Unreachable));
    }

    #[test]
    fn out_of_bounds_access_by_the_kernel_traps() {
        // 変換された本物の load / store に、アクセスできないアドレスを使わせる
        const INVALID: u64 = 0xfff0_0000;
        // SAFETY: 範囲外アクセスは trap になる
        let step = run(|kernel| unsafe { w2c_kernel_ret_from_fork(kernel, INVALID, INVALID) });
        assert_eq!(step, Step::Trap(Trap::OutOfBounds));
    }

    macro_rules! unimplemented_host_functions {
        ($($name:ident)*) => {$(
            #[unsafe(no_mangle)]
            extern "C" fn $name() -> ! {
                // SAFETY: Task の中で呼ばれ、戻らない
                unsafe { wasm_rt_trap(Trap::Unreachable as u32) }
            }
        )*};
    }

    unimplemented_host_functions! {
        w2c_unkernel_kw_host_jit_caps
        w2c_unkernel_kw_host_jit_compile
        w2c_unkernel_kw_host_jit_free
        w2c_unkernel_wasm_driver_block_info
        w2c_unkernel_wasm_driver_block_reap
        w2c_unkernel_wasm_driver_block_submit
        w2c_unkernel_wasm_driver_bt_close
        w2c_unkernel_wasm_driver_bt_info
        w2c_unkernel_wasm_driver_bt_init
        w2c_unkernel_wasm_driver_bt_open
        w2c_unkernel_wasm_driver_bt_recv
        w2c_unkernel_wasm_driver_bt_rx_len
        w2c_unkernel_wasm_driver_bt_send
        w2c_unkernel_wasm_driver_bt_status
        w2c_unkernel_wasm_driver_camera_frame
        w2c_unkernel_wasm_driver_camera_init
        w2c_unkernel_wasm_driver_camera_stream
        w2c_unkernel_wasm_driver_console_size
        w2c_unkernel_wasm_driver_fb_attach
        w2c_unkernel_wasm_driver_fb_init
        w2c_unkernel_wasm_driver_fb_mode
        w2c_unkernel_wasm_driver_input_init
        w2c_unkernel_wasm_driver_input_read
        w2c_unkernel_wasm_driver_input_state
        w2c_unkernel_wasm_driver_net_init
        w2c_unkernel_wasm_driver_net_recv
        w2c_unkernel_wasm_driver_net_rx_len
        w2c_unkernel_wasm_driver_net_send
        w2c_unkernel_wasm_driver_serial_close
        w2c_unkernel_wasm_driver_serial_config
        w2c_unkernel_wasm_driver_serial_init
        w2c_unkernel_wasm_driver_serial_open
        w2c_unkernel_wasm_driver_serial_read
        w2c_unkernel_wasm_driver_serial_set_signals
        w2c_unkernel_wasm_driver_serial_status
        w2c_unkernel_wasm_driver_serial_write
        w2c_unkernel_wasm_driver_shm_attach
        w2c_unkernel_wasm_driver_shm_detach
        w2c_unkernel_wasm_driver_shm_init
        w2c_unkernel_wasm_driver_shm_reply
        w2c_unkernel_wasm_driver_shm_request
        w2c_unkernel_wasm_driver_sound_capture_event
        w2c_unkernel_wasm_driver_sound_event
        w2c_unkernel_wasm_driver_sound_init
        w2c_unkernel_wasm_driver_sound_read
        w2c_unkernel_wasm_driver_sound_write
        w2c_unkernel_wasm_driver_usb_cancel
        w2c_unkernel_wasm_driver_usb_changed
        w2c_unkernel_wasm_driver_usb_init
        w2c_unkernel_wasm_driver_usb_port
        w2c_unkernel_wasm_driver_usb_port_op
        w2c_unkernel_wasm_driver_usb_reap
        w2c_unkernel_wasm_driver_usb_submit
        w2c_unkernel_wasm_driver_virtio_config
        w2c_unkernel_wasm_driver_virtio_features
        w2c_unkernel_wasm_driver_virtio_init
        w2c_unkernel_wasm_driver_virtio_interrupt
        w2c_unkernel_wasm_driver_virtio_notify
        w2c_unkernel_wasm_driver_virtio_queue_max
        w2c_unkernel_wasm_driver_virtio_queue_set
        w2c_unkernel_wasm_driver_virtio_set_features
        w2c_unkernel_wasm_driver_virtio_status
        w2c_unkernel_wasm_driver_vsock_init
        w2c_unkernel_wasm_driver_vsock_keep
        w2c_unkernel_wasm_driver_vsock_recv
        w2c_unkernel_wasm_driver_vsock_rx_len
        w2c_unkernel_wasm_driver_vsock_send
        w2c_unkernel_wasm_dump_stacktrace
        w2c_unkernel_wasm_snapshot_point
        w2c_unkernel_wasm_switch_to
        w2c_wasi__snapshot__preview1_args_get
        w2c_wasi__snapshot__preview1_args_sizes_get
        w2c_wasi__snapshot__preview1_clock_time_get
        w2c_wasi__snapshot__preview1_fd_close
        w2c_wasi__snapshot__preview1_fd_filestat_get
        w2c_wasi__snapshot__preview1_fd_prestat_get
        w2c_wasi__snapshot__preview1_fd_read
        w2c_wasi__snapshot__preview1_fd_write
        w2c_wasi__snapshot__preview1_path_open
        w2c_wasi__snapshot__preview1_poll_oneoff
        w2c_wasi__snapshot__preview1_proc_exit
        w2c_wasi__snapshot__preview1_random_get
        w2c_wasi__snapshot__preview1_sched_yield
    }
}
