<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Vm;

use PhpLinux\Config;
use PhpLinux\Exception\EngineException;
use PhpLinux\Exception\OutputLimitException;
use PhpLinux\Exception\SandboxException;
use PhpLinux\Exception\SessionClosedException;
use PhpLinux\Exception\TimeoutException;
use PhpLinux\Sandbox;
use PhpLinux\Session;

/**
 * 期限、出力、プロセス数、メモリの上限。どの場合も PHP は生き残り、すぐに次の VM を使える。
 */
final class LimitTest extends VmTestCase
{
    public function testEndlessCommandsTimeOutWithPartialOutput(): void
    {
        foreach ([
            '無限ループ' => 'while :; do :; done',
            'SIGTERM を無視する' => 'trap "" TERM; while :; do sleep 1; done',
        ] as $name => $script) {
            $session = Sandbox::open();
            $command = ['sh', '-c', "echo out; echo err >&2; {$script}"];
            $e = self::assertEndsAt(1000, TimeoutException::class, fn() => $session->exec($command, timeoutMs: 1000));
            self::assertSame(['timeout', "out\n", "err\n"], [$e->getErrorCode(), $e->getStdout(), $e->getStderr()], $name);
            self::assertGreaterThanOrEqual(1000, $e->getDurationMs());
            self::assertSame([], self::children());
            self::assertThrows(SessionClosedException::class, fn() => self::sh($session, 'true'));
            self::assertSame("ok\n", self::exec(Sandbox::open(), ['echo', 'ok'])->stdout);
        }
    }

    public function testUnusedSessionEndsByItself(): void
    {
        $session = Sandbox::open(new Config(idleTimeoutMs: 1000));
        $start = hrtime(true);
        self::sh($session, 'sleep 1.5');
        [$worker] = self::children();
        // 閉じても呼んでもいないのに終わり、回収されるのを待っている
        while (!str_contains((string) file_get_contents("/proc/{$worker}/stat"), ') Z ')) {
            self::assertLessThan(4500, (hrtime(true) - $start) / 1e6);
            usleep(10_000);
        }
        self::assertGreaterThanOrEqual(2500, (hrtime(true) - $start) / 1e6);
        $e = self::assertThrows(SessionClosedException::class, fn() => self::sh($session, 'true'));
        self::assertSame('idle_timeout', $e->getErrorCode());
        self::assertFalse($e->isSessionAlive());
        self::assertSame([], self::children());
    }

    public function testSessionTimeoutCoversOpenAndEveryCall(): void
    {
        $exec = static function () use (&$session): void {
            $session = Sandbox::open(new Config(sessionTimeoutMs: 3000));
            self::exec($session, ['sleep', '1000']);
        };
        $e = self::assertEndsAt(3000, TimeoutException::class, $exec);
        self::assertSame('session_timeout', $e->getErrorCode());
        self::assertSame([], self::children());
        assert($session instanceof Session);
        $e = self::assertThrows(SessionClosedException::class, fn() => $session->readFile('/etc/passwd'));
        self::assertSame('session_timeout', $e->getErrorCode());
    }

    public function testRunPassesTheDeadline(): void
    {
        self::assertEndsAt(500, TimeoutException::class, fn() => Sandbox::run(['sleep', '1000'], timeoutMs: 500), 5000);
        self::assertSame([], self::children());
    }

    public function testOpenTimesOut(): void
    {
        $open = fn() => Sandbox::open(new Config(bootTimeoutMs: 10));
        $e = self::assertEndsAt(10, TimeoutException::class, $open);
        self::assertSame('timeout', $e->getErrorCode());
        self::assertSame([], self::children());
    }

    public function testFileOperationsTimeOutWithoutContent(): void
    {
        $session = Sandbox::open(new Config(ioTimeoutMs: 1000));
        // 手順で使う cat を、終わらない物に置き換える
        $script = 'cp "$(command -v busybox)" /tmp/busybox; echo x >/work/f; rm /bin/cat;'
            . 'printf "#!/tmp/busybox sh\necho partial\nexec /tmp/busybox sleep 1000\n" >/bin/cat; chmod 755 /bin/cat';
        self::assertSame(0, $session->exec(['sh', '-c', $script], user: 'root', timeoutMs: 60_000)->exitCode);
        $e = self::assertEndsAt(1000, TimeoutException::class, fn() => $session->readFile('/work/f'));
        self::assertSame('', $e->getStdout());
        self::assertFalse($e->isSessionAlive());
        self::assertSame([], self::children());
    }

    public function testOutputLimitBoundsMemory(): void
    {
        $session = Sandbox::open();
        $exec = fn(string $script) => $session->exec(['sh', '-c', $script], timeoutMs: 60_000, outputLimitBytes: 100_000);
        $exact = $exec('yes | head -c 60000; yes | head -c 40000 >&2');
        self::assertSame([60000, 40000], [strlen($exact->stdout), strlen($exact->stderr)]);

        memory_reset_peak_usage();
        $before = memory_get_usage();
        $e = self::assertThrows(OutputLimitException::class, fn() => $exec('yes'));
        self::assertLessThan(1_000_000, memory_get_peak_usage() - $before);
        self::assertSame('output_limit', $e->getErrorCode());
        self::assertSame(str_repeat("y\n", 50_000), $e->getStdout());
        self::assertFalse($e->isSessionAlive());
        self::assertSame([], self::children());
    }

    public function testForkBombEndsTheVm(): void
    {
        foreach (['user', 'root'] as $user) {
            $session = Sandbox::open(new Config(memoryLimitMb: 64));
            $command = ['sh', '-c', 'b() { b | b & }; b; sleep 1000'];
            $e = self::assertThrows(EngineException::class, fn() => $session->exec($command, user: $user, timeoutMs: 60_000));
            self::assertStringContainsString('プロセスとスレッドの数が、上限を超えた', $e->getMessage());
            self::assertSame(['engine_error', false], [$e->getErrorCode(), $e->isSessionAlive()]);
            self::assertSame([], self::children());
            self::assertThrows(SessionClosedException::class, fn() => self::sh($session, 'true'));
        }
        self::assertSame("ok\n", self::exec(Sandbox::open(), ['echo', 'ok'])->stdout);
    }

    public function testOutOfMemoryKillsOnlyTheCommand(): void
    {
        $session = Sandbox::open(new Config(memoryLimitMb: 64));
        $result = self::exec($session, ['tail', '/dev/zero']);
        self::assertSame([null, 9], [$result->exitCode, $result->signal]);
        self::assertSame("ok\n", self::exec($session, ['echo', 'ok'])->stdout);
        $session->close();
    }

    /**
     * 期限より前に戻らず、過ぎたらすぐに戻る。`.so` は、ワーカーの終了を 2 秒までしか待たない。
     *
     * @template T of SandboxException
     * @param class-string<T> $class
     * @param \Closure(): mixed $call
     * @param int $extraMs 期限に含まれない、起動などの時間
     * @return T
     */
    private static function assertEndsAt(int $limitMs, string $class, \Closure $call, int $extraMs = 0): SandboxException
    {
        $start = hrtime(true);
        $e = self::assertThrows($class, $call);
        $tookMs = (hrtime(true) - $start) / 1e6;
        self::assertGreaterThanOrEqual($limitMs, $tookMs);
        self::assertLessThan($limitMs + $extraMs + 2000, $tookMs);

        return $e;
    }
}
