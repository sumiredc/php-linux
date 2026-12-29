<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Vm;

use PhpLinux\Exception\CommandStartException;
use PhpLinux\Exception\SessionClosedException;
use PhpLinux\Sandbox;
use PhpLinux\Session;
use PhpLinux\Tests\ChildPhp;

final class SessionTest extends VmTestCase
{
    public function testCloseIsIdempotent(): void
    {
        $session = Sandbox::open();
        self::assertCount(1, self::children());
        $session->close();
        self::assertSame([], self::children());
        $session->close();
        $e = self::assertThrows(SessionClosedException::class, fn() => self::sh($session, 'true'));
        self::assertSame('session_closed', $e->getErrorCode());
        self::assertFalse($e->isSessionAlive());
    }

    public function testDestructorCloses(): void
    {
        $session = Sandbox::open();
        self::assertCount(1, self::children());
        unset($session);
        self::assertSame([], self::children());
    }

    public function testExceptionInTheMiddleCloses(): void
    {
        $use = static function (): never {
            $session = Sandbox::open();
            self::sh($session, 'sleep 1000 & echo a');
            throw new \RuntimeException('途中の失敗');
        };
        try {
            $use();
        } catch (\RuntimeException $e) {
            self::assertSame('途中の失敗', $e->getMessage());
        }
        self::assertSame([], self::children());
    }

    public function testCloneAndSerializeAreForbidden(): void
    {
        $session = Sandbox::open();
        foreach ([
            fn() => clone $session,
            fn() => serialize($session),
            fn() => unserialize('O:16:"PhpLinux\Session":0:{}'),
        ] as $call) {
            try {
                $call();
                self::fail('例外にならない');
            } catch (\LogicException $e) {
                self::assertStringStartsWith('Session は', $e->getMessage());
            }
        }
        // 途中まで作られた複製が、元の VM を閉じていない
        self::assertSame("ok\n", self::exec($session, ['echo', 'ok'])->stdout);
    }

    public function testSessionsAreSeparate(): void
    {
        $a = Sandbox::open();
        $b = Sandbox::open();
        self::assertCount(2, self::children());
        self::sh($a, 'echo a >/tmp/a; echo a >/work/a; sleep 1234 &');
        self::assertSame("a\n", self::exec($a, ['cat', '/tmp/a'])->stdout);
        self::assertStringContainsString('sleep 1234', self::exec($a, ['ps'])->stdout);
        self::assertSame(1, self::exec($b, ['test', '-e', '/tmp/a'])->exitCode);
        self::assertSame('', self::exec($b, ['ls', '-A', '/work'])->stdout);
        self::assertStringNotContainsString('sleep 1234', self::exec($b, ['ps'])->stdout);
        $a->close();
        self::assertSame("ok\n", self::exec($b, ['echo', 'ok'])->stdout);
    }

    public function testForkedChildCannotTouchTheSession(): void
    {
        [$status, $stdout] = ChildPhp::run(<<<'PHP'
            $session = PhpLinux\Sandbox::open();
            $sh = fn(string $script) => $session->exec(['sh', '-c', $script])->stdout;
            $sh('echo kept >/tmp/f');
            $children = [
                function () use ($sh, $session) {
                    foreach ([
                        fn() => $sh('echo broken >/tmp/f'),
                        fn() => $session->writeFile('/tmp/f', 'broken'),
                        fn() => $session->readFile('/tmp/f'),
                    ] as $call) {
                        try {
                            $call();
                        } catch (PhpLinux\Exception\InvalidArgumentException $e) {
                            echo $e->getErrorCode(), ' ', var_export($e->isSessionAlive(), true), ' ', $e->getMessage(), "\n";
                        }
                    }
                    $session->close();
                    try {
                        $sh('true');
                    } catch (PhpLinux\Exception\SessionClosedException $e) {
                        echo $e->getErrorCode(), "\n";
                    }
                },
                // 何もせずに終わり、破棄だけが起きる
                function () {},
            ];
            foreach ($children as $child) {
                $pid = pcntl_fork();
                if ($pid === 0) {
                    $child();
                    exit;
                }
                pcntl_waitpid($pid, $status);
                echo $status, ' ', $sh('cat /tmp/f');
            }
            PHP);
        self::assertSame(
            str_repeat("invalid_request false fork した子プロセスからは、親プロセスのセッションを使えない\n", 3)
                . "session_closed\n0 kept\n0 kept\n",
            $stdout,
        );
        self::assertSame(0, $status);
    }

    public function testNothingRemainsAfterThePhpProcess(): void
    {
        foreach ([
            '' => 0,
            'exit(3);' => 3,
            'throw new Exception("e");' => 255,
            'require "/no-such-file";' => 255,
            'ini_set("memory_limit", "8M"); str_repeat("a", 1 << 30);' => 255,
            'posix_kill(getmypid(), SIGKILL);' => SIGKILL,
        ] as $end => $expected) {
            [$status, $stdout] = ChildPhp::run(
                '$session = PhpLinux\Sandbox::open(); echo trim(file_get_contents("/proc/thread-self/children")), "\n";' . $end,
            );
            self::assertSame($expected, $status, $stdout);
            $worker = (int) $stdout;
            self::assertGreaterThan(0, $worker, $stdout);
            // PHP が破棄できなくても、ワーカーは切断に気付いて自分で終わる
            self::assertProcessEnds($worker, $end);
        }
    }

    /**
     * PHP が何も閉じずに止められ、通信路の切断も伝わらない (fork した子プロセスが fd を持ち続ける) とき。
     */
    public function testDeadlinesAloneEndTheWorker(): void
    {
        foreach ([
            // 待機中に止められる
            ['idleTimeoutMs: 1500', '', 1500],
            // コマンドの実行中に止められる。idleTimeoutMs は数えない
            ['sessionTimeoutMs: 2500, idleTimeoutMs: 1200', '$session->exec(["sleep", "1000"], timeoutMs: 60_000);', 2500],
        ] as [$config, $running, $limitMs]) {
            $start = hrtime(true);
            [$status, $stdout] = ChildPhp::run(<<<PHP
                \$session = PhpLinux\Sandbox::open(new PhpLinux\Config({$config}));
                \$worker = trim(file_get_contents('/proc/thread-self/children'));
                \$parent = getmypid();
                \$holder = pcntl_fork();
                if (\$holder === 0) {
                    fclose(STDOUT);
                    usleep(300_000);
                    posix_kill(\$parent, SIGKILL);
                    sleep(60);
                }
                echo \$worker, ' ', \$holder, "\\n";
                {$running}
                sleep(60);
                PHP);
            self::assertSame(SIGKILL, $status, $stdout);
            self::assertMatchesRegularExpression('/^\d+ \d+\n$/D', $stdout);
            [$worker, $holder] = array_map(intval(...), explode(' ', $stdout));
            try {
                usleep(200_000);
                self::assertFileExists("/proc/{$worker}", '期限の前に終わった');
                self::assertProcessEnds($worker, $config, $limitMs + 2000);
                self::assertGreaterThanOrEqual($limitMs, (hrtime(true) - $start) / 1e6);
            } finally {
                posix_kill($holder, SIGKILL);
            }
        }
    }

    public function testRepeatedUseLeaksNothing(): void
    {
        $use = static function (): void {
            $session = Sandbox::open();
            self::assertSame(3_000_000, strlen(self::exec($session, ['cat'], str_repeat('a', 3_000_000))->stdout));
            self::assertThrows(CommandStartException::class, fn() => self::exec($session, ['no-such-command']));
        };
        $this->assertStable($use, 10, 25);
    }

    public function testExceptionFromASignalHandlerLeaksNothing(): void
    {
        $caught = 0;
        $async = pcntl_async_signals(false);
        pcntl_signal(SIGALRM, static fn() => throw new \RuntimeException('alarm'));
        try {
            // .so の呼び出し中に届いたシグナルのハンドラーは、.so から戻った直後に動く
            $interrupt = static function (float $after, \Closure $call) use (&$caught): void {
                $killer = proc_open(['sh', '-c', "sleep {$after}; kill -ALRM " . getmypid()], [], $pipes);
                self::assertIsResource($killer);
                try {
                    // try の前に届いても、例外はこの中で投げられる。先に届いていれば $call の中で処理される
                    pcntl_async_signals(true);
                    $call();
                    usleep(1_000_000); // 呼び出しの後に届くときは、ここで受け取る
                } catch (\RuntimeException $e) {
                    self::assertSame('alarm', $e->getMessage());
                    $caught++;
                } finally {
                    pcntl_async_signals(false);
                }
                while (proc_get_status($killer)['running']) {
                    usleep(1000);
                }
                proc_close($killer);
            };

            // 起動の途中と前後
            for ($i = 0; $i < 10; $i++) {
                $interrupt($i / 100, static fn(): Session => Sandbox::open());
                self::assertSame([], self::children());
            }
            self::assertSame(10, $caught);

            $session = Sandbox::open();
            $exec = static fn() => $interrupt(0.1, static fn() => self::sh($session, 'cat; sleep 0.2', str_repeat('a', 4_000_000)));
            $this->assertStable($exec, 5, 5);
            self::assertSame(20, $caught);
            self::assertSame("ok\n", self::exec($session, ['echo', 'ok'])->stdout);
        } finally {
            pcntl_signal(SIGALRM, SIG_DFL);
            pcntl_async_signals($async);
        }
    }

    /**
     * 慣らした後の繰り返しで、メモリと fd が増えないことを確かめる。
     */
    private function assertStable(\Closure $use, int $warmUp, int $count): void
    {
        $rssKb = static function (): int {
            $status = (string) file_get_contents('/proc/self/status');

            return preg_match('/^VmRSS:\s+(\d+) kB$/m', $status, $m) === 1 ? (int) $m[1] : self::fail($status);
        };
        $fds = static fn(): int => count((array) scandir('/proc/self/fd'));
        for ($i = 0; $i < $warmUp; $i++) {
            $use();
        }
        $before = [$rssKb(), $fds()];
        for ($i = 0; $i < $count; $i++) {
            $use();
        }
        self::assertLessThan(4096, $rssKb() - $before[0], 'RSS (KiB) が増えた');
        self::assertSame($before[1], $fds());
    }
}
