<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Vm;

use PhpLinux\Config;
use PhpLinux\Exception\CommandStartException;
use PhpLinux\Exception\EngineException;
use PhpLinux\Exception\InvalidArgumentException;
use PhpLinux\Exception\OutputLimitException;
use PhpLinux\Exception\SessionClosedException;
use PhpLinux\Sandbox;
use PhpLinux\Tests\ChildPhp;

final class ExecTest extends VmTestCase
{
    public function testReturnsOutputAndExitCode(): void
    {
        $session = Sandbox::open();
        $result = self::sh($session, 'echo out; echo err >&2; exit 3');
        self::assertSame(["out\n", "err\n", 3, null], [
            $result->stdout,
            $result->stderr,
            $result->exitCode,
            $result->signal,
        ]);

        $result = self::sh($session, 'sleep 0.2; kill -9 $$');
        self::assertSame(['', '', null, 9], [$result->stdout, $result->stderr, $result->exitCode, $result->signal]);
        self::assertGreaterThanOrEqual(200, $result->durationMs);

        // 同じ VM が続く
        self::sh($session, 'echo kept >/tmp/f');
        self::assertSame("kept\n", self::exec($session, ['cat', '/tmp/f'])->stdout);
    }

    public function testRegisteredImageRunsAsUserInWork(): void
    {
        $session = Sandbox::open(new Config(image: 'alpine'));
        $script = 'id -u; pwd; echo mine >file; cat /work/file; . /etc/os-release; echo "$ID"';
        self::assertSame("1000\n/work\nmine\nalpine\n", self::sh($session, $script)->stdout);
        self::assertSame("mine\n", self::exec($session, ['cat', 'file'])->stdout);
        self::assertSame("0\n", $session->exec(['id', '-u'], user: 'root')->stdout);
    }

    public function testJitDoesNotChangeTheResult(): void
    {
        $data = random_bytes(300_000);
        $session = Sandbox::open(new Config(jit: true));
        $result = self::exec($session, ['sha256sum'], stdin: $data);
        self::assertSame(hash('sha256', $data) . "  -\n", $result->stdout);
        $session->writeFile('/work/f', $data);
        self::assertTrue($session->readFile('/work/f') === $data);
    }

    public function testBinaryDataSurvives(): void
    {
        $session = Sandbox::open();
        foreach (['', "\0", "a\0\xff\r\n", random_bytes(3_000_000)] as $data) {
            $result = self::exec($session, ['cat'], stdin: $data);
            self::assertSame(0, $result->exitCode);
            self::assertTrue($result->stdout === $data, strlen($data) . ' バイトの入力と出力が違う');
        }
    }

    public function testEnvironmentIsExactlyWhatIsGiven(): void
    {
        putenv('FROM_HOST=1');
        $session = Sandbox::open();
        $result = self::exec($session, ['sh', '-c', 'echo "$A|$FROM_HOST|$PWD"'], env: ['A' => "b c\n日本語"]);
        self::assertSame("b c\n日本語||/work\n", $result->stdout);
        // シェルを介さず、引数がそのまま届く
        self::assertSame("\$A  ; '\n", self::exec($session, ['echo', "\$A  ; '"], env: ['A' => 'x'])->stdout);
    }

    public function testMemoryLimitReachesTheGuest(): void
    {
        $session = Sandbox::open(new Config(memoryLimitMb: 64));
        $script = "awk '/MemTotal/ { print (\$2 < 65536) }' /proc/meminfo";
        self::assertSame("1\n", self::sh($session, $script)->stdout);
    }

    public function testCommandThatCannotStart(): void
    {
        $session = Sandbox::open();
        $e = self::assertThrows(CommandStartException::class, fn() => self::exec($session, ['no-such-command']));
        self::assertSame('start_failed', $e->getErrorCode());
        self::assertStringContainsString('no-such-command', $e->getMessage());
        self::assertTrue($e->isSessionAlive());
        self::assertSame("ok\n", self::exec($session, ['echo', 'ok'])->stdout);
    }

    public function testInvalidInputKeepsTheSession(): void
    {
        $session = Sandbox::open();
        foreach ([
            '空の command' => fn() => $session->exec([]),
            'UTF-8 ではない' => fn() => $session->exec(["\xff"]),
            'NUL を含む' => fn() => $session->exec(["a\0"]),
            '= を含む名前' => fn() => $session->exec(['a'], env: ['A=B' => '']),
            '無期限' => fn() => $session->exec(['a'], timeoutMs: 0),
            '無制限の出力' => fn() => $session->exec(['a'], outputLimitBytes: 0),
            '負の期限' => fn() => $session->exec(['a'], timeoutMs: -1),
        ] as $name => $call) {
            $e = self::assertThrows(InvalidArgumentException::class, $call);
            self::assertSame('invalid_request', $e->getErrorCode(), $name);
            self::assertTrue($e->isSessionAlive(), $name);
        }
        self::assertSame("ok\n", self::exec($session, ['echo', 'ok'])->stdout);
    }

    public function testInvalidConfigOpensNothing(): void
    {
        foreach ([
            new Config(memoryLimitMb: 1),
            new Config(image: 'not-registered'),
            new Config(image: ''),
            new Config(image: ChildPhp::root() . '/lib/alpine.erofs'),
            new Config(image: "\xff"),
            new Config(bootTimeoutMs: 0),
            new Config(ioTimeoutMs: 0),
            new Config(sessionTimeoutMs: 0),
            new Config(idleTimeoutMs: 0),
        ] as $config) {
            $e = self::assertThrows(InvalidArgumentException::class, fn() => Sandbox::open($config));
            self::assertFalse($e->isSessionAlive());
        }
        // 残ったワーカーは tearDown() で見つかる
    }

    public function testOutputLimitKeepsPartialOutput(): void
    {
        $session = Sandbox::open();
        $data = str_repeat("0123456\n", 1_250_000);
        $e = self::assertThrows(OutputLimitException::class, fn() => self::sh($session, 'echo err >&2; cat', $data));
        self::assertSame('output_limit', $e->getErrorCode());
        self::assertSame("err\n", $e->getStderr());
        self::assertTrue($e->getStdout() === substr($data, 0, 8388608 - 4), strlen($e->getStdout()) . ' バイト');
        self::assertFalse($e->isSessionAlive());

        // .so を呼ぶ前に断るときも、VM がもうないことを伝える
        $e = self::assertThrows(InvalidArgumentException::class, fn() => $session->exec(["\xff"]));
        self::assertFalse($e->isSessionAlive());
        self::assertThrows(SessionClosedException::class, fn() => self::sh($session, 'true'));
    }

    public function testEndOfTheVmDuringACommand(): void
    {
        $session = Sandbox::open();
        $e = self::assertThrows(
            EngineException::class,
            fn() => $session->exec(['sh', '-c', 'echo before; sleep 0.1; poweroff -f; sleep 1000'], user: 'root'),
        );
        self::assertSame('engine_error', $e->getErrorCode());
        self::assertSame("before\n", $e->getStdout());
        self::assertFalse($e->isSessionAlive());

        $e = self::assertThrows(SessionClosedException::class, fn() => self::sh($session, 'true'));
        self::assertSame('worker_died', $e->getErrorCode());
        // もう使えないセッションも、普通に閉じられる
        $session->close();
    }

    public function testWorkerKilledWhileIdle(): void
    {
        $session = Sandbox::open();
        [$worker] = self::children();
        self::assertTrue(posix_kill($worker, SIGKILL));
        // 終わるのを待つ。最初のスレッドが先に終わることがあるため、残りがないことも確かめる。回収は .so がする
        $running = static fn(): bool => count((array) scandir("/proc/{$worker}/task")) > 3
            || !str_contains((string) file_get_contents("/proc/{$worker}/stat"), ') Z ');
        for ($i = 0; $i < 200 && $running(); $i++) {
            usleep(10_000);
        }
        $e = self::assertThrows(SessionClosedException::class, fn() => self::sh($session, 'true'));
        self::assertSame('worker_died', $e->getErrorCode());
        self::assertFalse($e->isSessionAlive());
    }

    public function testRunClosesTheVm(): void
    {
        $result = Sandbox::run(['uname', '-a']);
        self::assertSame(0, $result->exitCode);
        self::assertStringStartsWith('Linux ', $result->stdout);
        self::assertSame([], self::children());
        $result = Sandbox::run(['sh', '-c', 'cat; echo "$A"'], "a\0", new Config(image: 'alpine'), ['A' => 'b']);
        self::assertSame("a\0b\n", $result->stdout);
        self::assertThrows(CommandStartException::class, fn() => Sandbox::run(['no-such-command']));
        self::assertSame([], self::children());
        // 渡した値が届く
        self::assertThrows(InvalidArgumentException::class, fn() => Sandbox::run(['a'], timeoutMs: 0));
        self::assertThrows(InvalidArgumentException::class, fn() => Sandbox::run(['a'], env: ['=' => '']));
        self::assertThrows(InvalidArgumentException::class, fn() => Sandbox::run(['a'], '', new Config(memoryLimitMb: 1)));
        self::assertSame([], self::children());
    }
}
