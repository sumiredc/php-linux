<?php

declare(strict_types=1);

namespace PhpLinux\Internal;

use FFI;
use FFI\CData;

/**
 * 1 つの VM。FFI を使うのは、このクラスだけにする。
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

    /**
     * @param ?CData $session `sandbox_session *`。閉じたら null
     */
    private function __construct(private readonly FFI $ffi, private ?CData $session) {}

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

        return self::withoutSignalHandlers(static function () use ($ffi, $json): self {
            $out = $ffi->new('sandbox_session *');
            $result = $ffi->sandbox_open($json, strlen($json), FFI::addr($out));
            // 結果を読む途中で失敗しても閉じるように、先に持ち主を決める
            $vm = FFI::isNull($out) ? null : new self($ffi, $out);
            $outcome = self::take($ffi, $result);

            return $outcome->status === Status::Ok && $vm !== null ? $vm : throw $outcome->exception();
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
        return $this->session
            ?? throw Outcome::failure(Status::SessionClosed, 'セッションは close() で閉じてある')->exception();
    }

    /**
     * @param \Closure(): CData $call `sandbox_result *` を返す
     */
    private function call(#[\SensitiveParameter] \Closure $call): Outcome
    {
        return self::withoutSignalHandlers(function () use ($call): Outcome {
            $outcome = self::take($this->ffi, $call());
            $this->alive = $outcome->sessionAlive;

            return $outcome;
        });
    }

    public function close(): void
    {
        // 先に手放し、二重に閉じないようにする
        [$session, $this->session] = [$this->session, null];
        if ($session !== null) {
            $this->ffi->sandbox_close($session);
        }
    }

    /**
     * 結果を PHP の値に写し、解放する。
     */
    private static function take(FFI $ffi, CData $result): Outcome
    {
        try {
            return Outcome::parse(
                self::bytes($ffi, $result, 'sandbox_result_meta'),
                self::bytes($ffi, $result, 'sandbox_result_stdout'),
                self::bytes($ffi, $result, 'sandbox_result_stderr'),
            );
        } finally {
            $ffi->sandbox_result_free($result);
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
     * 非同期のシグナルハンドラー (`pcntl_async_signals`) を、`$call` が終わるまで待たせる。
     *
     * ハンドラーは `.so` の関数が戻った直後にも動く。そこで例外が投げられると、戻り値のポインタを変数に
     * 入れる前に失い、解放できなくなる。
     *
     * @template T
     * @param \Closure(): T $call
     * @return T
     */
    private static function withoutSignalHandlers(#[\SensitiveParameter] \Closure $call): mixed
    {
        if (!function_exists('pcntl_async_signals') || !pcntl_async_signals()) {
            return $call();
        }
        pcntl_async_signals(false);
        // try の中で return すると、finally の終わりでハンドラーが例外を投げたときに、戻り値が破棄されずに
        // 失われる。VM なら、閉じられずに残る
        try {
            $value = $call();
        } finally {
            pcntl_async_signals(true);
            pcntl_signal_dispatch();
        }

        return $value;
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
