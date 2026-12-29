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
        return json_encode($fields, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE);
    }
}
