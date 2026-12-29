<?php

declare(strict_types=1);

namespace PhpLinux\Tests;

use PhpLinux\Config;
use PhpLinux\Internal\Request;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

final class RequestTest extends TestCase
{
    public function testDefaultsAreAccepted(): void
    {
        self::assertSame(
            '{"image":null,"memory_limit_mb":128,"boot_timeout_ms":5000,"session_timeout_ms":600000,'
                . '"idle_timeout_ms":120000,"io_timeout_ms":5000,"jit":false}',
            Request::open(new Config()),
        );
        self::assertSame(
            '{"command":["a"],"env":{},"cwd":"/work","user":"user","timeout_ms":5000,"output_limit_bytes":8388608}',
            Request::exec(['a'], [], '/work', 'user', 5000, 8388608),
        );
    }

    /**
     * @return iterable<string, array{Config, string}>
     */
    public static function changedConfigs(): iterable
    {
        yield 'image' => [new Config(image: 'python'), '"image":"python"'];
        yield 'memoryLimitMb' => [new Config(memoryLimitMb: 256), '"memory_limit_mb":256'];
        yield 'bootTimeoutMs' => [new Config(bootTimeoutMs: 1), '"boot_timeout_ms":1'];
        yield 'sessionTimeoutMs' => [new Config(sessionTimeoutMs: 2), '"session_timeout_ms":2'];
        yield 'idleTimeoutMs' => [new Config(idleTimeoutMs: 3), '"idle_timeout_ms":3'];
        yield 'ioTimeoutMs' => [new Config(ioTimeoutMs: 4), '"io_timeout_ms":4'];
        yield 'jit' => [new Config(jit: true), '"jit":true'];
    }

    #[DataProvider('changedConfigs')]
    public function testChangedConfigIsSent(Config $config, string $expected): void
    {
        self::assertStringContainsString($expected, Request::open($config));
    }

    public function testExecIsEncoded(): void
    {
        self::assertSame(
            '{"command":["sh","/日本"],"env":{"A":"b","1":"c"},"cwd":"/","user":"root","timeout_ms":1,"output_limit_bytes":2}',
            Request::exec(['sh', '/日本'], ['A' => 'b', '1' => 'c'], '/', 'root', 1, 2),
        );
    }

    public function testListAsEnvIsNotTurnedIntoNames(): void
    {
        // オブジェクトにすると、0 という名前の環境変数として受け入れられてしまう
        self::assertStringContainsString('"env":["A=b"]', Request::exec(['a'], ['A=b'], '/', 'root', 1, 1));
    }

    public function testInvalidUtf8IsRefused(): void
    {
        $this->expectException(\JsonException::class);
        Request::exec(["\xff"], [], '/', 'root', 1, 1);
    }
}
