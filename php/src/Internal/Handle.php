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
 * 持つと、致命的エラーの後にローカル変数を片付ける版の PHP で、閉じる前に一覧から消える。
 *
 * @internal
 */
final class Handle
{
    /** 致命的エラーの後で、閉じる処理が使うメモリ */
    private const int RESERVE = 64 * 1024;

    /** @var array<int, self> 閉じていない物。キーは `spl_object_id` */
    private static array $open = [];

    /** `RESERVE` バイトの文字列。使うときに空ける。null なら、`closeAll()` を登録していない */
    private static ?string $reserve = null;

    /** `sandbox_session *`。`sandbox_open` が書き込み、開けなければ NULL。閉じたら null */
    private ?CData $session;

    /** 解放していない `sandbox_result *` */
    private ?CData $result = null;

    public function __construct(private readonly FFI $ffi)
    {
        $this->session = $ffi->new('sandbox_session *');
        if (self::$reserve === null) {
            self::$reserve = str_repeat("\0", self::RESERVE);
            register_shutdown_function(self::closeAll(...));
        }
        self::$open[spl_object_id($this)] = $this;
    }

    public function session(): ?CData
    {
        return $this->session;
    }

    public function close(): void
    {
        $this->freeResult();
        // 先に手放し、二重に閉じないようにする
        [$session, $this->session] = [$this->session, null];
        if ($session !== null && !FFI::isNull($session)) {
            $this->ffi->sandbox_close($session);
        }
        unset(self::$open[spl_object_id($this)]);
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
        [$result, $this->result] = [$this->result, null];
        if ($result !== null) {
            $this->ffi->sandbox_result_free($result);
        }
    }

    private static function closeAll(): void
    {
        // 1 つのプロセスが続けてリクエストを処理する環境では、次に開くときに登録し直す
        self::$reserve = null;
        // ハンドラーの例外で、残りを閉じずに終わらせない
        Vm::withoutSignalHandlers(static function (): void {
            foreach (self::$open as $handle) {
                $handle->close();
            }
        });
    }
}
