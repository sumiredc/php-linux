<?php

declare(strict_types=1);

namespace PhpLinux\Tests\FrankenPhp;

use PhpLinux\Tests\ChildPhp;
use PhpLinux\Tests\FrankenPhp;
use PhpLinux\Tests\Vm\VmTestCase;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * README の「FrankenPHP」の設定で、worker モードから VM を使う。
 */
final class WorkerModeTest extends TestCase
{
    private const int THREADS = 4;

    private ?FrankenPhp $server = null;

    protected function tearDown(): void
    {
        $server = $this->server;
        $this->server = null;
        if ($server === null) {
            return;
        }
        try {
            // 応答を調べない所で出た警告も見つける
            self::assertDoesNotMatchRegularExpression('/PHP (Warning|Notice|Deprecated)/', $server->log());
            if ($server->isRunning()) {
                self::assertSame([], $server->workers(), 'ワーカーが残っている');
            }
        } finally {
            $server->stop();
        }
    }

    /**
     * @param array<string, string> $ini
     */
    private function start(int $threads, array $ini = []): FrankenPhp
    {
        return $this->server = new FrankenPhp([
            'opcache.preload' => ChildPhp::root() . '/php/preload.php',
            'display_errors' => '1',
            'html_errors' => '0',
            'log_errors' => '1',
            ...$ini,
        ], $threads);
    }

    /**
     * 全てのスレッドで同時に送り、応答を順に返す。`$code` の `meet('名前')` は、全員が来るまで待つ。
     *
     * @param list<string> $bodies
     * @return list<string>
     */
    private static function simultaneously(FrankenPhp $server, string $code, array $bodies): array
    {
        $dir = $server->path('meet-' . bin2hex(random_bytes(8)));
        mkdir($dir);
        $count = count($bodies);
        $meet = <<<PHP
            \$meet = static function (string \$point): void {
                touch("{$dir}/{\$point}-" . bin2hex(random_bytes(8)));
                for (\$i = 0; count(glob("{$dir}/{\$point}-*")) < {$count}; \$i++) {
                    \$i < 3000 || throw new Exception("{\$point} に、全員が揃わない");
                    usleep(10_000);
                }
            };

            PHP;
        $connections = array_map(static fn(string $body) => $server->send($meet . $code, $body), $bodies);

        return array_map($server->response(...), $connections);
    }

    public function testThreadsUseSeparateSessionsAtTheSameTime(): void
    {
        $server = $this->start(self::THREADS);
        $code = <<<'PHP'
            $body = file_get_contents('php://input');
            $me = substr($body, 0, 4);
            $session = PhpLinux\Sandbox::open();
            $session->writeFile("/work/{$me}", $body);
            $sh = fn(string $script, string $stdin = '') => $session->exec(['sh', '-c', $script], stdin: $stdin, timeoutMs: 60_000);
            $sh("echo >/tmp/{$me}; sleep {$me} &");
            $meet('ready');
            // どの VM にも、ワーカーが残した sleep 1 がある
            $seen = $sh('ls /work; cd /tmp; ls -d [0-9]*; ps | grep -o "sleep [0-9][0-9][0-9]*$"')->stdout;
            $meet('seen');
            $result = $sh("cat; cat /work/{$me} >&2", $body);
            $file = $session->readFile("/work/{$me}");
            $meet('sleep');
            $start = hrtime(true);
            $sh('sleep 4');
            $end = hrtime(true);
            $meet('done');
            echo json_encode([
                'seen' => $seen,
                'same' => [$result->stdout === $body, $result->stderr === $body, $file === $body],
                'start' => $start,
                'end' => $end,
                'thread' => readlink('/proc/thread-self'),
                'worker' => trim(file_get_contents('/proc/thread-self/children')),
            ]);
            PHP;
        // 2 回目は、スクリプトと .so を使い回す
        for ($round = 0; $round < 2; $round++) {
            $bodies = $expected = [];
            for ($i = 0; $i < self::THREADS; $i++) {
                $me = (string) (1111 * ($i + 1));
                $bodies[] = $me . random_bytes(500_000);
                $expected[] = "{$me}\n{$me}\nsleep {$me}\n";
            }
            $answers = [];
            foreach (self::simultaneously($server, $code, $bodies) as $response) {
                $answer = json_decode($response, true);
                self::assertIsArray($answer, $response);
                /** @var array{seen: string, same: list<bool>, start: int, end: int, thread: string, worker: string} $answer */
                $answers[] = $answer;
            }
            self::assertSame($expected, array_column($answers, 'seen'));
            self::assertSame(array_fill(0, self::THREADS, [true, true, true]), array_column($answers, 'same'));

            // 1 つのプロセスの別々のスレッドで動いた
            $threads = array_column($answers, 'thread');
            self::assertCount(self::THREADS, array_unique($threads));
            self::assertCount(1, array_unique(array_map(dirname(...), $threads)));
            self::assertCount(self::THREADS, array_unique(array_column($answers, 'worker')));
            // 4 秒以上かかる物が、全て 8 秒より短い間に収まるなら、その中央では全てが動いている。呼び出しの時刻が
            // 重なるだけでは、.so の中で順番を待っていても分からない
            foreach ($answers as $answer) {
                self::assertGreaterThanOrEqual(4e9, $answer['end'] - $answer['start']);
            }
            $span = max(0, ...array_column($answers, 'end')) - min(PHP_INT_MAX, ...array_column($answers, 'start'));
            self::assertLessThan(8e9, $span, '同時に動いていない');
        }
    }

    /**
     * 使っている途中で他のスレッドのスクリプトが終わり、`.so` を手放しても、続けられる。
     */
    public function testEndingThreadsDoNotDisturbTheOthers(): void
    {
        $server = $this->start(self::THREADS);
        $code = <<<'PHP'
            $end = file_get_contents('php://input');
            $session = PhpLinux\Sandbox::open();
            $meet('ready');
            if ($end === 'exit') {
                exit;
            }
            if ($end === 'memory') {
                str_repeat('a', 1 << 30);
            }
            echo $session->exec(['sh', '-c', 'sleep 1; cat; echo ok'], stdin: $end, timeoutMs: 60_000)->stdout;
            PHP;
        for ($round = 0; $round < 3; $round++) {
            $responses = self::simultaneously($server, $code, ['a ', 'exit', 'b ', 'memory']);
            self::assertSame(["a ok\n", '', "b ok\n"], array_slice($responses, 0, 3));
            self::assertStringContainsString('Allowed memory size', $responses[3]);
        }
    }

    /**
     * @return iterable<string, array{string, string, bool, bool}> リクエストの終わらせ方、応答に含まれる文、
     *     static 変数の VM が残るか、スクリプトが始め直されるか
     */
    public static function endings(): iterable
    {
        yield 'close' => ['$session->close(); Kept::$session->close();', '', false, false];
        yield '閉じ忘れ' => ['', '', true, false];
        yield '例外' => ['throw new Exception("途中の失敗");', '途中の失敗', true, false];
        yield 'Error' => ['strlen();', 'ArgumentCountError', true, false];
        yield 'eval の構文エラー' => ['eval("}");', 'Parse error', true, false];
        yield 'exit' => ['exit;', '', false, true];
        yield '失敗の exit' => ['exit(1);', '', false, true];
        yield '大きな確保での memory_limit' => ['str_repeat("a", 1 << 30);', 'Allowed memory size', false, true];
        yield '小さな確保での memory_limit' => ['while (true) { $all[] = new stdClass(); }', 'Allowed memory size', false, true];
        yield '再帰での memory_limit' => ['$f = function () use (&$f) { $f(); }; $f();', 'Allowed memory size', false, true];
        yield 'max_execution_time' => ['set_time_limit(1); while (true);', 'Maximum execution time', false, true];
        yield 'スクリプトの終わり' => ['Kept::$stop = true;', '', false, true];
        yield '先に登録した shutdown 関数の exit' => ['Kept::$stop = true;', '', false, true];
    }

    /**
     * リクエストの終わりに参照がなくなる VM は、どの終わり方でも閉じる。static 変数に入れてしまった VM は、スクリプトの
     * 終わりに閉じる。
     */
    #[DataProvider('endings')]
    public function testEveryEndingClosesTheVm(string $end, string $expected, bool $keeps, bool $restarts): void
    {
        $server = $this->start(1);
        $before = str_contains((string) $this->dataName(), 'shutdown') ? 'register_shutdown_function(fn() => exit(1));' : '';
        $response = $server->request(<<<PHP
            {$before}
            Kept::\$session = PhpLinux\Sandbox::open();
            \$session = PhpLinux\Sandbox::open();
            echo Kept::\$script, ' ', trim(file_get_contents('/proc/thread-self/children')), ";\\n";
            ob_end_flush();
            flush(); // memory_limit のエラーは、まだ送っていない出力を捨てる
            {$end}
            PHP);
        if (preg_match('/^(\w+) (\d+) \d+;\n/', $response, $m) !== 1) {
            self::fail($response);
        }
        self::assertStringContainsString($expected, $response);

        // 1 つのスレッドで動かしているため、次の応答が来れば、前のリクエストかスクリプトの後始末は終わっている
        self::assertSame($restarts, $server->request('echo Kept::$script;') !== $m[1]);
        self::assertSame($keeps ? [(int) $m[2]] : [], $server->workers());
        if ($keeps) {
            // 次のリクエストからも使えてしまう
            self::assertSame("ok\n", $server->request(<<<'PHP'
                echo Kept::$session->exec(['echo', 'ok'], timeoutMs: 60_000)->stdout;
                Kept::$session = null;
                PHP));
        }
        self::assertSame([], $server->workers());
        self::assertTrue($server->isRunning());
    }

    /**
     * README の `finally` で閉じる理由。残らなくなったら、README を直す。
     */
    public function testCyclicReferencesKeepTheVmUntilTheyAreCollected(): void
    {
        $server = $this->start(1);
        self::assertSame('', $server->request(<<<'PHP'
            $service = new stdClass();
            $service->self = $service;
            $service->session = PhpLinux\Sandbox::open();
            PHP));
        self::assertSame('', $server->request(''));
        self::assertCount(1, $server->workers());
        self::assertSame('', $server->request('gc_collect_cycles();'));
        self::assertSame([], $server->workers());
    }

    /**
     * PHP-FPM では正しい閉じ方が、worker モードでは、リクエストのたびに VM を増やす。
     */
    public function testShutdownFunctionsPileUpUntilTheScriptEnds(): void
    {
        $server = $this->start(1);
        for ($i = 1; $i <= 3; $i++) {
            self::assertSame('', $server->request(<<<'PHP'
                $session = PhpLinux\Sandbox::open();
                register_shutdown_function(function () use ($session) {
                    $session->close();
                });
                PHP));
            self::assertSame('', $server->request('gc_collect_cycles();'));
            self::assertCount($i, $server->workers());
        }
        self::assertSame('', $server->request('Kept::$stop = true;'));
        self::assertSame('', $server->request(''));
        self::assertSame([], $server->workers());
    }

    /**
     * static 変数に残した VM は、期限で終わる。プロセスの回収は、次に使うか、閉じるときになる。
     */
    public function testForgottenSessionEndsAtTheIdleTimeout(): void
    {
        $server = $this->start(1);
        $server->request('Kept::$session = PhpLinux\Sandbox::open(new PhpLinux\Config(idleTimeoutMs: 2000));');
        $workers = $server->workers();
        self::assertCount(1, $workers);
        self::assertTrue(VmTestCase::isRunning($workers[0]));
        // スレッドが他のリクエストを受けていても、期限は延びない
        for ($i = 0; $i < 300 && VmTestCase::isRunning($workers[0]); $i++) {
            self::assertSame('', $server->request('usleep(50_000);'));
        }
        self::assertFalse(VmTestCase::isRunning($workers[0]), '期限を過ぎても、動いている');
        self::assertSame($workers, $server->workers(), '回収を待っているはず');

        self::assertSame('idle_timeout', $server->request(<<<'PHP'
            try {
                Kept::$session->exec(['true']);
            } catch (PhpLinux\Exception\SessionClosedException $e) {
                echo $e->getErrorCode();
            }
            PHP));
        self::assertSame([], $server->workers());
    }

    /**
     * worker モードでなければ、PHP-FPM と同じく、リクエストごとに全て閉じる。
     */
    public function testOrdinaryScriptsCloseTheVmAtTheEndOfTheRequest(): void
    {
        $server = $this->start(1);
        $response = $server->request(<<<'PHP'
            Kept::$session = PhpLinux\Sandbox::open();
            echo Kept::$session->exec(['echo', 'ok'], timeoutMs: 60_000)->stdout;
            PHP, script: 'classic');
        self::assertSame("ok\n", $response);
        // 応答の後に閉じる。同じスレッドで次のリクエストが終われば、済んでいる
        self::assertSame('', $server->request('', script: 'classic'));
        self::assertSame([], $server->workers());
    }

    /**
     * ZTS は実時間で数える。`.so` を呼ぶ間だけ、そのスレッドの制限を止める。
     */
    public function testTimeLimitIsStoppedDuringCallsInEveryThread(): void
    {
        $server = $this->start(self::THREADS);
        $responses = self::simultaneously($server, <<<'PHP'
            $session = PhpLinux\Sandbox::open();
            $meet('ready');
            set_time_limit(1);
            echo $session->exec(['sh', '-c', 'sleep 2; echo ok'], timeoutMs: 60_000)->stdout, ini_get('max_execution_time'), "\n";
            ob_end_flush();
            flush();
            // 戻した制限は働く
            for ($end = hrtime(true) + 20e9; hrtime(true) < $end;);
            echo '過ぎなかった';
            PHP, array_fill(0, self::THREADS, ''));
        foreach ($responses as $response) {
            self::assertStringStartsWith("ok\n1\n", $response);
            self::assertStringContainsString('Maximum execution time of 1 second exceeded', $response);
        }
        self::assertTrue($server->isRunning());
    }

    /**
     * README の「止められない環境」の避け方。
     */
    public function testLimitThatCannotBeStoppedIsAnOrdinaryFatalError(): void
    {
        $server = $this->start(1, [
            'disable_functions' => 'set_time_limit',
            'max_execution_time' => '5',
            'fatal_error_backtraces' => '0',
        ]);
        $response = $server->request(<<<'PHP'
            echo PhpLinux\Sandbox::open()->exec(['sh', '-c', 'sleep 8; echo ok'], timeoutMs: 60_000)->stdout;
            PHP);
        self::assertStringContainsString('Maximum execution time of 5 seconds exceeded', $response);
        self::assertSame("ok\n", $server->request("echo PhpLinux\Sandbox::run(['echo', 'ok'], timeoutMs: 60_000)->stdout;"));
    }

    public function testRestartingWorkersClosesTheVms(): void
    {
        $server = $this->start(self::THREADS);
        $keep = <<<'PHP'
            Kept::$session = PhpLinux\Sandbox::open();
            $meet('ready');
            echo Kept::$session->exec(['echo', 'ok'], timeoutMs: 60_000)->stdout;
            PHP;
        // 2 回目は、PHP ごと始め直した後に使う
        for ($round = 0; $round < 2; $round++) {
            self::assertSame(
                array_fill(0, self::THREADS, "ok\n"),
                self::simultaneously($server, $keep, array_fill(0, self::THREADS, '')),
            );
            self::assertCount(self::THREADS, $server->workers());
            $server->restartWorkers();
            self::assertSame([], $server->workers());
        }
    }

    /**
     * FrankenPHP は、始め直すときに 6 秒を過ぎたリクエストを、PHP の時間切れとして止める。これは `set_time_limit(0)`
     * では防げない。
     */
    public function testRestartDuringALongCallIsAnOrdinaryFatalError(): void
    {
        $server = $this->start(1, ['fatal_error_backtraces' => '0']);
        $connection = $server->send(<<<'PHP'
            $session = PhpLinux\Sandbox::open();
            touch(__DIR__ . '/started');
            echo $session->exec(['sh', '-c', 'sleep 9; echo ok'], timeoutMs: 60_000)->stdout;
            PHP);
        for ($i = 0; $i < 1000 && !file_exists($server->path('started')); $i++) {
            usleep(10_000);
        }
        $server->restartWorkers();
        self::assertStringContainsString('Maximum execution time of', $server->response($connection));
        self::assertSame([], $server->workers());
        self::assertSame("ok\n", $server->request("echo PhpLinux\Sandbox::run(['echo', 'ok'], timeoutMs: 60_000)->stdout;"));
    }

    /**
     * @return iterable<string, array{int}>
     */
    public static function signals(): iterable
    {
        yield 'SIGTERM' => [FrankenPhp::SIGTERM];
        yield 'SIGKILL' => [FrankenPhp::SIGKILL];
    }

    #[DataProvider('signals')]
    public function testStoppedServerLeavesNothing(int $signal): void
    {
        $server = $this->start(2);
        $connections = [
            $server->send('Kept::$session = PhpLinux\Sandbox::open(); touch(__DIR__ . "/kept");'),
            $server->send(<<<'PHP'
                $session = PhpLinux\Sandbox::open();
                touch(__DIR__ . '/running');
                echo $session->exec(['sh', '-c', 'sleep 3; echo ok'], timeoutMs: 60_000)->stdout;
                PHP),
        ];
        for ($i = 0; $i < 1000 && !(file_exists($server->path('kept')) && file_exists($server->path('running'))); $i++) {
            usleep(10_000);
        }
        self::assertSame('', $server->response($connections[0]));
        $workers = $server->workers();
        self::assertCount(2, $workers);
        array_map(static fn(int $worker) => self::assertTrue(VmTestCase::isRunning($worker)), $workers);

        $server->signal($signal);
        if ($signal === FrankenPhp::SIGTERM) {
            // 動いているリクエストは、終わるまで待つ
            self::assertSame("ok\n", $server->response($connections[1]));
            self::assertSame([0, 0], $server->wait());
        } else {
            self::assertSame([-1, $signal], $server->wait());
        }
        foreach ($workers as $worker) {
            VmTestCase::assertProcessEnds($worker, 'FrankenPHP が終わった後に、ワーカーが残っている');
        }
    }

    public function testOnlyPreloadedCodeCanUseFfi(): void
    {
        $server = $this->start(self::THREADS);
        $header = var_export(ChildPhp::root() . '/lib/php_linux_sandbox.ffi.h', true);
        $responses = self::simultaneously($server, <<<PHP
            \$meet('ready');
            echo PHP_SAPI, ' ', ini_get('ffi.enable'), ' ', error_reporting() === E_ALL ? 'E_ALL' : '警告を隠している', "\n";
            foreach ([fn() => FFI::cdef('int getpid(void);'), fn() => FFI::load({$header})] as \$call) {
                try {
                    \$call();
                    echo "使えた\n";
                } catch (FFI\Exception \$e) {
                    echo \$e->getMessage(), "\n";
                }
            }
            echo PhpLinux\Sandbox::run(['echo', 'ok'], timeoutMs: 60_000)->stdout;
            PHP, array_fill(0, self::THREADS, ''));
        $restricted = "FFI API is restricted by \"ffi.enable\" configuration directive\n";
        self::assertSame(
            array_fill(0, self::THREADS, "frankenphp preload E_ALL\n{$restricted}{$restricted}ok\n"),
            $responses,
        );
    }

    /**
     * preload しないなら、`ffi.enable=true` が要る。
     */
    public function testWorksWithoutPreloading(): void
    {
        $server = $this->start(self::THREADS, ['opcache.preload' => '', 'ffi.enable' => 'true']);
        self::assertSame(array_fill(0, self::THREADS, "ok\n"), self::simultaneously($server, <<<'PHP'
            $meet('ready');
            echo PhpLinux\Sandbox::run(['echo', 'ok'], timeoutMs: 60_000)->stdout;
            PHP, array_fill(0, self::THREADS, '')));
    }

    /**
     * PHP は、`ffi.preload` で読み込んだヘッダーを、起動時のスレッドにしか見せない。効くようになったら、README を直す。
     */
    public function testFfiPreloadDoesNotReachTheThreads(): void
    {
        $root = ChildPhp::copyPackage(); // lib/ がない
        copy(ChildPhp::root() . '/php/preload.php', "{$root}/php/preload.php");
        $server = $this->start(1, [
            'opcache.preload' => "{$root}/php/preload.php",
            'ffi.preload' => ChildPhp::root() . '/lib/php_linux_sandbox.ffi.h',
        ]);
        self::assertStringContainsString("Failed loading scope 'PHP_LINUX_SANDBOX'", $server->request(<<<'PHP'
            try {
                PhpLinux\Sandbox::open();
                echo '開けた';
            } catch (PhpLinux\Exception\EngineException $e) {
                echo $e->getMessage();
            }
            PHP));
    }
}
