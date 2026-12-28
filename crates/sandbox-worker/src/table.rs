use std::ffi::{c_char, c_void};
use std::mem;
use std::ptr;

use crate::host_functions;

/// `wasm_rt_funcref_t`。空の要素は全て NULL。
#[repr(C)]
#[derive(Debug)]
pub struct RawFuncRef {
    pub func_type: *const c_char,
    pub func: Option<unsafe extern "C" fn()>,
    /// `wasm_rt_tailcallee_t`。末尾呼び出しは使わないため、常に NULL
    pub func_tailcallee: *const c_void,
    pub module_instance: *mut c_void,
}

/// `wasm_rt_funcref_table_t`
#[repr(C)]
#[derive(Debug)]
pub struct RawFuncRefTable {
    pub data: *mut RawFuncRef,
    pub size: u32,
    pub max_size: u32,
}

host_functions! {
    /// `max_elements` は記録するだけにする。上限がないときは `UINT32_MAX` が渡り、
    /// 後から広げる関数 (table.grow) もないため。
    ///
    /// # Safety
    ///
    /// `table` は書き込み可能であること。元の中身は解放しない。
    fn wasm_rt_allocate_funcref_table(
        table: *mut RawFuncRefTable,
        elements: u32,
        max_elements: u32,
    ) {
        // 要素数 0 で NULL が返るのを、失敗と取り違えないようにする
        let count = elements.max(1) as usize;
        // SAFETY: 引数に条件はない。0 で埋めた RawFuncRef は空の要素として正しい
        let data = unsafe { libc::calloc(count, mem::size_of::<RawFuncRef>()) };
        if data.is_null() {
            eprintln!("関数テーブルを確保できない ({elements} 個)");
            std::process::abort();
        }
        // SAFETY: 呼び出し側の条件による
        unsafe {
            table.write(RawFuncRefTable {
                data: data.cast(),
                size: elements,
                max_size: max_elements,
            });
        }
        Ok(())
    }

    /// # Safety
    ///
    /// `table` は `wasm_rt_allocate_funcref_table` で確保した物か、全て 0 であること。
    fn wasm_rt_free_funcref_table(table: *mut RawFuncRefTable) {
        // SAFETY: 呼び出し側の条件による。2 回呼ばれてもよいように空にする
        unsafe {
            libc::free((*table).data.cast());
            table.write(RawFuncRefTable {
                data: ptr::null_mut(),
                size: 0,
                max_size: 0,
            });
        }
        Ok(())
    }
}
