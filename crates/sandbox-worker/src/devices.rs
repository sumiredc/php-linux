//! 用意しないデバイス。
//!
//! 初期化が `-ENODEV` を返すと、カーネルはそのデバイスを登録せず、他の関数も呼ばない。
//! それでも呼ばれたら、カーネルが壊れているとみなして VM を trap させる。

use crate::vm::Host;
use crate::{Trap, host_functions};

const ENODEV: i32 = -19;

host_functions! {
    /// kwemu 自身の JIT は使わない
    fn w2c_unkernel_kw_host_jit_caps(_host: &Host) -> u32 {
        Ok(0)
    }

    /// 0 は、大きさが分からないことを表す
    fn w2c_unkernel_wasm_driver_console_size(_host: &Host) -> u32 {
        Ok(0)
    }

    /// ホスト側のスタックの内容を文字列で返す関数。見せる物はないため、空にする
    fn w2c_unkernel_wasm_dump_stacktrace(host: &Host, buffer: u64, size: u64) {
        if size > 0 {
            // 範囲外なら書かない。伝える手段はなく、カーネルのログが乱れるだけで済む
            let _ = host.memory.write(buffer, &[0]);
        }
        Ok(())
    }
}

macro_rules! probes_without_a_device {
    ($($name:ident -> $type:ty;)*) => {
        host_functions! {$(
            fn $name(_host: &Host) -> $type {
                Ok(ENODEV as $type)
            }
        )*}

        /// 名前と関数。`vm/hostile.rs` で使う
        #[cfg(any(all(test, kernel_linked), feature = "fuzzing"))]
        pub(crate) const PROBES: &[(&str, *const ())] =
            &[$((stringify!($name), $name as *const ())),*];
    };
}

// 使わない引数は宣言しない。どちらの CPU の呼び出し規約でも、余分な引数は無視される

probes_without_a_device! {
    w2c_unkernel_wasm_driver_bt_init -> u32;
    w2c_unkernel_wasm_driver_camera_init -> u64;
    w2c_unkernel_wasm_driver_fb_init -> u64;
    w2c_unkernel_wasm_driver_input_init -> u64;
    w2c_unkernel_wasm_driver_net_init -> u64;
    w2c_unkernel_wasm_driver_serial_init -> u32;
    w2c_unkernel_wasm_driver_shm_init -> u32;
    w2c_unkernel_wasm_driver_sound_init -> u64;
    w2c_unkernel_wasm_driver_usb_init -> u32;
    w2c_unkernel_wasm_driver_virtio_init -> u32;
}

macro_rules! absent_functions {
    ($($name:ident)*) => {
        host_functions! {$(
            fn $name(host: &Host) {
                host.handle.push_output(
                    concat!("[host] ", stringify!($name), " は用意していない\n").as_bytes(),
                );
                Err(Trap::Unreachable)
            }
        )*}

        #[cfg(any(all(test, kernel_linked), feature = "fuzzing"))]
        pub(crate) const ABSENT: &[(&str, *const ())] =
            &[$((stringify!($name), $name as *const ())),*];
    };
}

absent_functions! {
    w2c_unkernel_kw_host_jit_compile
    w2c_unkernel_kw_host_jit_free
    w2c_unkernel_wasm_driver_bt_close
    w2c_unkernel_wasm_driver_bt_info
    w2c_unkernel_wasm_driver_bt_open
    w2c_unkernel_wasm_driver_bt_recv
    w2c_unkernel_wasm_driver_bt_rx_len
    w2c_unkernel_wasm_driver_bt_send
    w2c_unkernel_wasm_driver_bt_status
    w2c_unkernel_wasm_driver_camera_frame
    w2c_unkernel_wasm_driver_camera_stream
    w2c_unkernel_wasm_driver_fb_attach
    w2c_unkernel_wasm_driver_fb_mode
    w2c_unkernel_wasm_driver_input_read
    w2c_unkernel_wasm_driver_input_state
    w2c_unkernel_wasm_driver_net_recv
    w2c_unkernel_wasm_driver_net_rx_len
    w2c_unkernel_wasm_driver_net_send
    w2c_unkernel_wasm_driver_serial_close
    w2c_unkernel_wasm_driver_serial_config
    w2c_unkernel_wasm_driver_serial_open
    w2c_unkernel_wasm_driver_serial_read
    w2c_unkernel_wasm_driver_serial_set_signals
    w2c_unkernel_wasm_driver_serial_status
    w2c_unkernel_wasm_driver_serial_write
    w2c_unkernel_wasm_driver_shm_attach
    w2c_unkernel_wasm_driver_shm_detach
    w2c_unkernel_wasm_driver_shm_reply
    w2c_unkernel_wasm_driver_shm_request
    w2c_unkernel_wasm_driver_sound_capture_event
    w2c_unkernel_wasm_driver_sound_event
    w2c_unkernel_wasm_driver_sound_read
    w2c_unkernel_wasm_driver_sound_write
    w2c_unkernel_wasm_driver_usb_cancel
    w2c_unkernel_wasm_driver_usb_changed
    w2c_unkernel_wasm_driver_usb_port
    w2c_unkernel_wasm_driver_usb_port_op
    w2c_unkernel_wasm_driver_usb_reap
    w2c_unkernel_wasm_driver_usb_submit
    w2c_unkernel_wasm_driver_virtio_config
    w2c_unkernel_wasm_driver_virtio_features
    w2c_unkernel_wasm_driver_virtio_interrupt
    w2c_unkernel_wasm_driver_virtio_notify
    w2c_unkernel_wasm_driver_virtio_queue_max
    w2c_unkernel_wasm_driver_virtio_queue_set
    w2c_unkernel_wasm_driver_virtio_set_features
    w2c_unkernel_wasm_driver_virtio_status
    w2c_unkernel_wasm_snapshot_point
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handle::Handle;
    use crate::memory::Memory;
    use crate::wasi::Wasi;

    #[test]
    fn the_stack_trace_is_an_empty_string() {
        let host = Host::new(
            Memory::new(1, 1).unwrap(),
            Handle::new().unwrap(),
            Wasi::new(Vec::new(), Vec::new()),
        );
        let end = host.memory.size();
        // SAFETY: host は生きている
        let dump = |buffer, size| unsafe { w2c_unkernel_wasm_dump_stacktrace(&host, buffer, size) };
        let word = || host.memory.read_u32(end - 4);
        host.memory.write_u32(end - 4, u32::MAX).unwrap();
        // 書く場所がないか、範囲の外
        dump(end - 4, 0);
        for buffer in [end, 1 << 32, u64::MAX] {
            dump(buffer, 1);
            dump(buffer, u64::MAX);
        }
        assert_eq!(word(), Ok(u32::MAX));
        // 大きさを偽られても、1 バイトしか書かない
        dump(end - 4, u64::MAX);
        assert_eq!(word(), Ok(0xffff_ff00));
    }
}
