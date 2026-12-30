<?php

declare(strict_types=1);

namespace PhpLinux\Internal;

use FFI;
use FFI\CData;

/**
 * 1 つの VM。FFI を使うのは、このクラスと `Handle` だけにする。
 *
 * `CData` は外に出さない。`.so` が返した結果は、PHP の文字列に写してすぐに解放する。
 *
 * クロージャの引数には `SensitiveParameter` を付ける。取り込んだ環境変数や stdin が、例外のトレースから見えるため。
 *
 * @internal
 */
final class Vm
{
    private const string SCOPE = 'PHP_LINUX_SANDBOX';
    private const int ABI_VERSION = 1;
    /** `install.sh` が作るヘッダー。パッケージのルートからの相対パス */
    private const string HEADER = 'lib/php_linux_sandbox.ffi.h';

    private static ?FFI $library = null;

    /** 直前の呼び出しで分かった状態 */
    private bool $alive = true;

    private readonly Handle $handle;

    private function __construct(private readonly FFI $ffi)
    {
        $this->handle = new Handle($ffi);
    }

    public function __destruct()
    {
        // 非同期のシグナルハンドラーの例外が、close() の始まりに割り込むと、閉じないまま終わる。
        // もう一度呼べば必ず閉じる。閉じてあれば何もしない
        try {
            $this->close();
        } finally {
            $this->close();
        }
    }

    /**
     * @param \Closure(): string $request
     */
    public static function open(#[\SensitiveParameter] \Closure $request): self
    {
        $ffi = self::library();
        $json = self::encode($request, sessionAlive: false);

        return self::uninterrupted(static function () use ($ffi, $json): self {
            // 開いた直後に致命的エラーが起きても閉じるように、持ち主を先に作る
            $vm = new self($ffi);
            $out = FFI::addr($vm->session());
            $outcome = $vm->take(static fn(): CData => $ffi->sandbox_open($json, strlen($json), $out));

            return $outcome->status === Status::Ok ? $vm : throw $outcome->exception();
        });
    }

    /**
     * @param \Closure(): string $request
     */
    public function exec(#[\SensitiveParameter] \Closure $request, #[\SensitiveParameter] string $stdin): Outcome
    {
        $session = $this->session();
        $json = self::encode($request, $this->alive);

        return $this->call(
            fn(): CData => $this->ffi->sandbox_exec($session, $json, strlen($json), $stdin, strlen($stdin)),
        );
    }

    public function writeFile(string $path, #[\SensitiveParameter] string $data): Outcome
    {
        $session = $this->session();

        return $this->call(
            fn(): CData => $this->ffi->sandbox_write_file($session, $path, strlen($path), $data, strlen($data)),
        );
    }

    public function readFile(string $path, int $maxBytes): Outcome
    {
        $session = $this->session();
        // size_t にすると、大きな正の数になる
        if ($maxBytes < 0) {
            throw Outcome::failure(Status::InvalidRequest, 'maxBytes が負の数', $this->alive)->exception();
        }

        return $this->call(
            fn(): CData => $this->ffi->sandbox_read_file($session, $path, strlen($path), $maxBytes),
        );
    }

    private function session(): CData
    {
        return $this->handle->session()
            ?? throw Outcome::failure(Status::SessionClosed, 'セッションは close() で閉じてある')->exception();
    }

    /**
     * @param \Closure(): CData $call `sandbox_result *` を返す
     */
    private function call(#[\SensitiveParameter] \Closure $call): Outcome
    {
        return self::uninterrupted(function () use ($call): Outcome {
            $outcome = $this->take($call);
            $this->alive = $outcome->sessionAlive;

            return $outcome;
        });
    }

    public function close(): void
    {
        $this->handle->close();
    }

    /**
     * `.so` を呼び、結果を PHP の値に写して解放する。
     *
     * @param \Closure(): CData $call `sandbox_result *` を返す
     */
    private function take(#[\SensitiveParameter] \Closure $call): Outcome
    {
        $result = $call();
        $this->handle->hold($result);
        try {
            return Outcome::parse(
                self::bytes($this->ffi, $result, 'sandbox_result_meta'),
                self::bytes($this->ffi, $result, 'sandbox_result_stdout'),
                self::bytes($this->ffi, $result, 'sandbox_result_stderr'),
            );
        } finally {
            $this->handle->freeResult();
        }
    }

    /**
     * @param 'sandbox_result_meta'|'sandbox_result_stdout'|'sandbox_result_stderr' $field
     */
    private static function bytes(FFI $ffi, CData $result, string $field): string
    {
        $len = $ffi->new('size_t');
        $data = $ffi->{$field}($result, FFI::addr($len));
        /** @var int<0, max> $size */
        $size = $len->cdata;

        return FFI::string($data, $size);
    }

    /**
     * @param \Closure(): string $request
     */
    private static function encode(#[\SensitiveParameter] \Closure $request, bool $sessionAlive): string
    {
        try {
            return $request();
        } catch (\JsonException $e) {
            $message = "指定した値を JSON にできない。文字列は UTF-8 で渡す: {$e->getMessage()}";
            // $e のトレースは json_encode の引数を持ち、環境変数などの秘密がログに残りうるため、つなげない
            throw Outcome::failure(Status::InvalidRequest, $message, $sessionAlive)->exception();
        }
    }

    /**
     * 非同期のシグナルハンドラー (`pcntl_async_signals`) を `$call` が終わるまで待たせ、`max_execution_time` も止める。
     *
     * どちらも、`.so` の関数が戻った直後に割り込む。そこで例外やエラーになると、戻り値のポインタを変数に入れる前に
     * 失い、解放できなくなる。PHP 8.5 以上では、PHP ごと SIGSEGV で落ちる。
     *
     * @template T
     * @param \Closure(): T $call
     * @return T
     */
    public static function uninterrupted(#[\SensitiveParameter] \Closure $call): mixed
    {
        if (!function_exists('pcntl_async_signals') || !pcntl_async_signals()) {
            return self::withoutTimeLimit($call);
        }
        pcntl_async_signals(false);
        // try の中で return すると、finally の終わりでハンドラーが例外を投げたときに、戻り値が破棄されずに
        // 失われる。VM なら、閉じられずに残る
        try {
            $value = self::withoutTimeLimit($call);
        } finally {
            pcntl_async_signals(true);
            pcntl_signal_dispatch();
        }

        return $value;
    }

    /**
     * 終わったら元の値に戻し、始めから数え直す。入れ子なら外側に任せる。止められない環境 (`disable_functions` や
     * `php_admin_value`) では、そのまま呼ぶ。
     *
     * ハンドラーの例外が割り込むと戻せないため、`uninterrupted()` だけから使う。
     *
     * @template T
     * @param \Closure(): T $call
     * @return T
     */
    private static function withoutTimeLimit(#[\SensitiveParameter] \Closure $call): mixed
    {
        $limit = function_exists('set_time_limit') && function_exists('ini_get')
            ? (int) ini_get('max_execution_time')
            : 0;
        if ($limit <= 0) {
            return $call();
        }
        // 時間切れの後の shutdown 関数には、PHP は制限をかけない。戻すと、かけてしまう
        $restore = !self::timedOut();
        set_time_limit(0);
        try {
            return $call();
        } finally {
            if ($restore) {
                set_time_limit($limit);
            }
        }
    }

    private static function timedOut(): bool
    {
        $error = function_exists('error_get_last') ? error_get_last() : null;

        return $error !== null && $error['type'] === E_ERROR
            && str_starts_with($error['message'], 'Maximum execution time');
    }

    private static function library(): FFI
    {
        return self::$library ??= self::load();
    }

    private static function load(): FFI
    {
        if (!extension_loaded('ffi')) {
            throw self::unusable('PHP の ffi 拡張がない');
        }
        try {
            // preload されていれば、これだけで済む
            $ffi = FFI::scope(self::SCOPE);
        } catch (FFI\Exception $noScope) {
            $header = dirname(__DIR__, 3) . '/' . self::HEADER;
            if (!is_file($header)) {
                throw self::unusable("preload されておらず ({$noScope->getMessage()})、{$header} もない", $noScope);
            }
            try {
                $ffi = FFI::load($header) ?? throw self::unusable("{$header} を読み込めない");
            } catch (FFI\Exception $e) {
                throw self::unusable("{$header} を読み込めない: {$e->getMessage()}", $e);
            }
        }

        try {
            $version = $ffi->sandbox_abi_version();
        } catch (FFI\Exception $e) {
            throw self::unusable("ABI の版が分からない: {$e->getMessage()}", $e);
        }
        if ($version !== self::ABI_VERSION) {
            throw self::unusable("ABI の版が違う (PHP は " . self::ABI_VERSION . "、.so は {$version})");
        }

        return $ffi;
    }

    private static function unusable(string $reason, ?\Throwable $previous = null): \Throwable
    {
        return Outcome::failure(Status::EngineError, ".so を使えない: {$reason}")->exception($previous);
    }
}
