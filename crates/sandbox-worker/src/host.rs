use crate::trap::{self, Trap};

/// 変換後の C から呼ばれる関数を定義する。C へ公開する関数は、必ずこれで定義する。
///
/// 本体は `Result<戻り値, Trap>` を返す。`Err` は、本体の値を全て破棄してから VM を trap させる。
///
/// ゲストは呼び出しの深さを自由に選べる。スタックの残りが少ないときに呼ばれ、ロックの保持中や
/// malloc の途中で溢れると、それらが壊れたままプロセスが続いてしまう。これを防ぐため:
/// - 残りがホスト関数用の分 (64 KiB) より少なければ、本体に入る前に
///   [`Trap::StackExhausted`] にする。
/// - 本体の中のアクセス違反 (自分で使い切った場合を含む) と `wasm_rt_trap` の呼び出しは、
///   trap ではなくワーカーの不具合とみなし、プロセスを異常終了させる。
///
/// ゲストから来たポインタと長さは、アクセス違反に頼らず、使う前に範囲を検査する。
/// 本体で中断するときは、ロックや `RefCell` の借用を先に手放す ([`Task::new`](crate::Task::new))。
///
/// ```
/// use sandbox_worker::{Trap, host_functions};
///
/// host_functions! {
///     fn example_div(a: u32, b: u32) -> u32 {
///         a.checked_div(b).ok_or(Trap::DivideByZero)
///     }
/// }
/// ```
#[macro_export]
macro_rules! host_functions {
    ($(
        $(#[$attribute:meta])*
        fn $name:ident($($argument:ident: $type:ty),* $(,)?) $(-> $result:ty)? $body:block
    )*) => {$(
        $(#[$attribute])*
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name($($argument: $type),*) $(-> $result)? {
            $crate::host_call(move || $body)
        }
    )*};
}

/// [`host_functions!`] の中身。直接は使わない。
#[doc(hidden)]
#[inline(always)]
pub fn host_call<R>(body: impl FnOnce() -> Result<R, Trap>) -> R {
    // 本体の大きなフレームは検査の後で確保させる
    #[inline(never)]
    fn run<R>(body: impl FnOnce() -> Result<R, Trap>) -> Result<R, Trap> {
        body()
    }

    let outer = trap::enter_host();
    let result = run(body);
    trap::leave_host(outer);
    // ここに残る値は Copy だけなので、フレームを捨ててよい
    match result {
        Ok(value) => value,
        Err(trap) => trap::raise(trap),
    }
}

/// [`host_functions!`] の本体から、変換後の C を呼ぶ。`body` の間の trap とスタック溢れは、ワーカーの
/// 不具合ではなく、普段の C と同じく VM の停止になる。
///
/// # Safety
///
/// trap すると、ホスト関数のフレームも、デストラクターを動かさずに捨てる。[`Task::new`](crate::Task::new)
/// の条件を、`body` だけでなく、呼び出し元のホスト関数も満たすこと。
#[doc(hidden)]
#[inline(always)]
pub unsafe fn call_c<R>(body: impl FnOnce() -> R) -> R {
    let outer = trap::enter_c();
    let result = body();
    trap::leave_c(outer);
    result
}
