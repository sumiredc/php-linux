<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Vm;

use PhpLinux\Exception\SandboxException;
use PhpLinux\Result;
use PhpLinux\Session;
use PHPUnit\Framework\TestCase;

/**
 * 本物の VM を動かすテスト。終わったときに、ワーカーが残っていないことも確かめる。
 */
abstract class VmTestCase extends TestCase
{
    protected function tearDown(): void
    {
        self::assertSame([], self::children(), 'ワーカーが残っている');
    }

    /**
     * 既定のユーザーと作業ディレクトリで動かす。期限は、遅いランナーでも失敗しないように延ばす。
     *
     * @param list<string> $command
     * @param array<string, string> $env
     */
    protected static function exec(Session $session, array $command, string $stdin = '', array $env = []): Result
    {
        return $session->exec($command, stdin: $stdin, env: $env, timeoutMs: 60_000);
    }

    protected static function sh(Session $session, string $script, string $stdin = ''): Result
    {
        return self::exec($session, ['sh', '-c', $script], stdin: $stdin);
    }

    /**
     * @template T of SandboxException
     * @param class-string<T> $class
     * @param \Closure(): mixed $call
     * @return T
     */
    protected static function assertThrows(string $class, \Closure $call): SandboxException
    {
        try {
            $call();
        } catch (SandboxException $e) {
            self::assertInstanceOf($class, $e, $e->getMessage());

            return $e;
        }
        self::fail("{$class} が投げられない");
    }

    public static function assertProcessEnds(int $pid, string $message, int $limitMs = 2000): void
    {
        for ($i = 0; $i < $limitMs / 10 && file_exists("/proc/{$pid}"); $i++) {
            usleep(10_000);
        }
        self::assertFileDoesNotExist("/proc/{$pid}", $message);
    }

    /**
     * 動いているワーカーの PID。
     *
     * @phpstan-impure
     * @return list<int>
     */
    protected static function children(): array
    {
        $pids = trim((string) file_get_contents('/proc/thread-self/children'));

        return $pids === '' ? [] : array_map(intval(...), explode(' ', $pids));
    }

    /**
     * ワーカーが、回収を待つだけの状態になるまで true。最初のスレッドが先に終わることがあるため、残りがないことも
     * 確かめる。回収は .so がする。
     */
    protected static function isRunning(int $worker): bool
    {
        return count((array) scandir("/proc/{$worker}/task")) > 3
            || !str_contains((string) file_get_contents("/proc/{$worker}/stat"), ') Z ');
    }
}
