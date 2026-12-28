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
     * 基本シェルで動かす。イメージを登録できるようになるまで (#14)、root しかなく、/work もない。
     *
     * @param list<string> $command
     * @param array<string, string> $env
     */
    protected static function exec(Session $session, array $command, string $stdin = '', array $env = []): Result
    {
        return $session->exec($command, stdin: $stdin, env: $env, cwd: '/', user: 'root');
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
}
