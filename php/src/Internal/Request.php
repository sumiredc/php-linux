<?php

declare(strict_types=1);

namespace PhpLinux\Internal;

use PhpLinux\Config;

/**
 * `.so` に渡す JSON を作る。値の検査は `.so` に任せる。
 *
 * @internal
 */
final class Request
{
    /**
     * `.so` がまだ対応していない項目と、その既定値。
     *
     * 既定値のままなら送らない。変えられていれば送り、`.so` に断らせる。黙って無視すると、制限が効いていると
     * 誤解させるため。`.so` が対応したら、その行を消す (#17、#23)。
     */
    private const array UNSUPPORTED = [
        'boot_timeout_ms' => 5000,
        'session_timeout_ms' => 600000,
        'idle_timeout_ms' => 120000,
        'io_timeout_ms' => 5000,
        'timeout_ms' => 5000,
        'output_limit_bytes' => 8388608,
    ];

    /**
     * @throws \JsonException
     */
    public static function open(Config $config): string
    {
        return self::encode([
            'image' => $config->image,
            'memory_limit_mb' => $config->memoryLimitMb,
            'boot_timeout_ms' => $config->bootTimeoutMs,
            'session_timeout_ms' => $config->sessionTimeoutMs,
            'idle_timeout_ms' => $config->idleTimeoutMs,
            'io_timeout_ms' => $config->ioTimeoutMs,
            'jit' => $config->jit,
        ]);
    }

    /**
     * @param array<mixed> $command
     * @param array<mixed> $env
     *
     * @throws \JsonException
     */
    public static function exec(
        array $command,
        #[\SensitiveParameter]
        array $env,
        string $cwd,
        string $user,
        int $timeoutMs,
        int $outputLimitBytes,
    ): string {
        return self::encode([
            'command' => $command,
            // 空の配列は [] になる。名前のない ['A=b'] も配列のまま送り、.so に断らせる
            'env' => $env === [] ? new \stdClass() : $env,
            'cwd' => $cwd,
            'user' => $user,
            'timeout_ms' => $timeoutMs,
            'output_limit_bytes' => $outputLimitBytes,
        ]);
    }

    /**
     * @param array<string, mixed> $fields
     */
    private static function encode(#[\SensitiveParameter] array $fields): string
    {
        foreach (self::UNSUPPORTED as $name => $default) {
            if (($fields[$name] ?? null) === $default) {
                unset($fields[$name]);
            }
        }

        return json_encode($fields, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE);
    }
}
