<?php

declare(strict_types=1);

namespace PhpLinux\Internal;

use FFI;
use FFI\CData;

/**
 * `.so` から受け取り、必ず返さなければならない物。返すのは `Vm` か、リクエストの終わりの `closeAll()`。
 *
 * 致命的エラーでは `finally` も `__destruct` も動かず、PHP-FPM のプロセスは次のリクエストに使われる。そのため、
 * 閉じていない物の一覧を持ち、`register_shutdown_function` で閉じる。
 *
 * 一覧は、`Vm` や `Session` ではなくこのオブジェクトを持つ。前者を持つと `__destruct` が動かなくなる。`WeakMap` で
 * 持ってはいけない。致命的エラーの後は、`__destruct` を呼ばずにローカル変数が片付けられ、閉じる前に一覧から消える。
 *
 * @internal
 */
final class Handle
{
    /** @var array<int, self> 閉じていない物。キーは `spl_object_id` */
    private static array $open = [];

    /** `closeAll()` を、このリクエストの終わりに呼ぶように登録したか */
    private static bool $registered = false;

    /** `sandbox_session *`。`sandbox_open` が書き込み、開けなければ NULL。閉じたら null */
    private ?CData $session;

    /** 解放していない `sandbox_result *` */
    private ?CData $result = null;

    public function __construct(private readonly FFI $ffi)
    {
        $this->session = $ffi->new('sandbox_session *');
        if (!self::$registered) {
            register_shutdown_function(self::closeAll(...));
            self::$registered = true;
        }
        self::$open[spl_object_id($this)] = $this;
    }

    public function session(): ?CData
    {
        return $this->session;
    }

    public function close(): void
    {
        if (!isset(self::$open[spl_object_id($this)])) {
            return;
        }
        Vm::uninterrupted(function (): void {
            $this->freeResult();
            if ($this->session !== null && !FFI::isNull($this->session)) {
                // 止められない環境では、関数から戻った直後に max_execution_time のエラーが割り込む。手放してから
                // 閉じるまでの間に、他の関数を呼ばない
                [$session, $this->session] = [$this->session, null];
                $this->ffi->sandbox_close($session);
            }
            unset(self::$open[spl_object_id($this)]);
        });
    }

    /**
     * 次の `freeResult()` か `close()` で解放する。
     */
    public function hold(CData $result): void
    {
        $this->result = $result;
    }

    public function freeResult(): void
    {
        if ($this->result !== null) {
            [$result, $this->result] = [$this->result, null];
            $this->ffi->sandbox_result_free($result);
        }
    }

    private static function closeAll(): void
    {
        // 1 つのプロセスが続けてリクエストを処理する環境では、次に開くときに登録し直す
        self::$registered = false;
        // ハンドラーの例外や時間切れで、残りを閉じずに終わらせない
        Vm::uninterrupted(static function (): void {
            foreach (self::$open as $handle) {
                $handle->close();
            }
        });
    }
}
