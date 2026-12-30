<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Vm;

use PhpLinux\Tests\ChildPhp;
use PhpLinux\Tests\Fpm;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\Attributes\Group;
use PHPUnit\Framework\TestCase;

/**
 * README の「PHP-FPM」の設定で、本物の FPM から VM を使う。FPM は root で起動し、メモリを測るテスト以外は 1 つを使い回す。
 */
#[Group('fpm')]
final class FpmTest extends TestCase
{
    private const int CHILDREN = 2;

    /** 3 MB の結果を 5 回残したときの増加より、十分に小さい */
    private const int LEAK_KB = 8192;

    private static string $dir;
    private static Fpm $fpm;

    public static function setUpBeforeClass(): void
    {
        self::$dir = self::directory();
        self::$fpm = self::start(self::$dir, self::CHILDREN);
    }

    private static function directory(): string
    {
        $dir = sys_get_temp_dir() . '/php-linux-fpm-' . bin2hex(random_bytes(8));
        mkdir($dir);
        chmod($dir, 0777); // www-data も書く

        return $dir;
    }

    /**
     * @param string $preload preload で動かすコードに足す物
     */
    private static function start(string $dir, int $children, string $preload = ''): Fpm
    {
        $root = ChildPhp::root();
        // Composer のオートローダーを使い、このパッケージの一部を先に読み込む、アプリの preload
        file_put_contents("{$dir}/preload.php", <<<PHP
            <?php
            require '{$root}/vendor/autoload.php';
            class_exists(PhpLinux\Exception\FileException::class);
            require '{$root}/php/preload.php';
            {$preload}
            PHP);

        return new Fpm($dir, [
            'ffi.preload' => "{$root}/lib/php_linux_sandbox.ffi.h",
            'opcache.preload' => "{$dir}/preload.php",
            'opcache.preload_user' => 'www-data',
            'display_errors' => '1',
            'log_errors' => '0',
        ], $children);
    }

    public static function tearDownAfterClass(): void
    {
        self::$fpm->stop();
    }

    protected function tearDown(): void
    {
        self::assertSame([], self::$fpm->workers(), 'リクエストの後に、ワーカーが残っている');
    }

    public function testBinaryDataSurvives(): void
    {
        $body = implode('', array_map(chr(...), range(0, 255))) . random_bytes(3_000_000);
        $response = self::request(<<<'PHP'
            $session = PhpLinux\Sandbox::open();
            $session->writeFile('/work/f', file_get_contents('php://input'));
            $result = $session->exec(['sh', '-c', 'cat; cat f >&2'], stdin: $session->readFile('/work/f'), timeoutMs: 60_000);
            echo $result->stdout, $result->stderr;
            PHP, $body);
        self::assertTrue($response === $body . $body, substr($response, 0, 1000));
    }

    public function testOrdinaryScriptsCannotUseFfi(): void
    {
        $header = var_export(ChildPhp::root() . '/lib/php_linux_sandbox.ffi.h', true);
        $response = self::request(<<<PHP
            echo PHP_SAPI, ' ', ini_get('ffi.enable'), ' ', posix_getpwuid(posix_geteuid())['name'], "\n";
            foreach ([
                fn() => FFI::cdef('int getpid(void);'),
                fn() => FFI::load({$header}),
                fn() => FFI::scope('PHP_LINUX_SANDBOX'),
            ] as \$call) {
                try {
                    \$call();
                    echo "使えた\n";
                } catch (FFI\Exception \$e) {
                    echo \$e->getMessage(), "\n";
                }
            }
            echo PhpLinux\Sandbox::run(['echo', 'ok'])->stdout;
            PHP);
        $restricted = "FFI API is restricted by \"ffi.enable\" configuration directive\n";
        self::assertSame("fpm-fcgi preload www-data\n" . str_repeat($restricted, 3) . "ok\n", $response);
    }

    public function testSimultaneousRequestsAreSeparate(): void
    {
        // 両方の VM が準備を終えてから中を見て、両方が見終わるまで閉じない
        $code = <<<'PHP'
            [$me, $other] = explode(' ', file_get_contents('php://input'));
            $meet = function (string $point) use ($me, $other): void {
                touch(__DIR__ . "/{$point}-{$me}");
                for ($i = 0; !file_exists(__DIR__ . "/{$point}-{$other}"); $i++) {
                    $i < 6000 || throw new Exception("{$other} が {$point} に来ない");
                    usleep(10_000);
                    clearstatcache();
                }
            };
            $session = PhpLinux\Sandbox::open();
            $session->writeFile("/work/{$me}", $me);
            $sh = fn(string $script) => $session->exec(['sh', '-c', $script], timeoutMs: 60_000)->stdout;
            $sh("echo >/tmp/{$me}; sleep {$me} &");
            $meet('ready');
            // どの VM にも、ワーカーが残した sleep 1 がある
            $seen = $sh('ls /work; cd /tmp; ls -d [0-9]*; ps | grep -o "sleep [0-9][0-9][0-9]*$"');
            $meet('seen');
            echo json_encode([getmypid(), trim(file_get_contents('/proc/thread-self/children')), $seen]);
            PHP;
        $connections = [self::$fpm->send($code, '1111 2222'), self::$fpm->send($code, '2222 1111')];
        [$a, $b] = array_map(
            static fn($connection) => (array) json_decode($response = self::$fpm->response($connection), true) ?: self::fail($response),
            $connections,
        );
        self::assertSame(["1111\n1111\nsleep 1111\n", "2222\n2222\nsleep 2222\n"], [$a[2], $b[2]]);
        self::assertNotSame($a[0], $b[0]);
        self::assertNotSame($a[1], $b[1]);
    }

    public function testReusedProcessStartsClean(): void
    {
        $pids = [];
        for ($i = 0; $i <= self::CHILDREN; $i++) {
            // 閉じずに終わる
            $response = self::request(<<<'PHP'
                $session = PhpLinux\Sandbox::open();
                $script = 'ls -A /work; ls /tmp; ps | grep "sleep [0-9][0-9][0-9]*$"; echo >/work/f; echo >/tmp/f; sleep 1000 &';
                echo getmypid(), ' ', $session->exec(['sh', '-c', $script], timeoutMs: 60_000)->stdout;
                PHP);
            self::assertMatchesRegularExpression('/^\d+ $/', $response);
            self::assertSame([], self::$fpm->workers());
            $pids[] = $response;
        }
        self::assertLessThan(count($pids), count(array_unique($pids)), '同じプロセスが使われていない');
    }

    /**
     * @return iterable<string, array{string, string}> リクエストの終わらせ方と、応答に含まれる文
     */
    public static function endings(): iterable
    {
        yield '閉じ忘れ' => ['', ''];
        yield 'exit' => ['exit(1);', ''];
        yield '例外' => ['throw new Exception("途中の失敗");', '途中の失敗'];
        yield '大きな確保での memory_limit' => ['str_repeat("a", 1 << 30);', 'Allowed memory size'];
        yield '小さな確保での memory_limit' => ['while (true) { $all[] = new stdClass(); }', 'Allowed memory size'];
        yield '再帰での memory_limit' => ['function f() { f(); } f();', 'Allowed memory size'];
        yield 'max_execution_time' => ['set_time_limit(1); while (true);', 'Maximum execution time'];
        yield '先に登録した shutdown 関数の exit' => ['', ''];
    }

    /**
     * FPM のプロセスは残るため、ワーカーは切断では終わらない。
     */
    #[DataProvider('endings')]
    public function testEveryEndingClosesTheVm(string $end, string $expected): void
    {
        $before = str_contains((string) $this->dataName(), 'shutdown') ? 'register_shutdown_function(fn() => exit(1));' : '';
        // ローカル変数だけにある物と、static 変数に入れてしまった物
        $response = self::request(<<<PHP
            final class Holder { public static \$session; }
            function handle() {
                \$session = PhpLinux\Sandbox::open();
                echo 'workers=', trim(file_get_contents('/proc/thread-self/children')), ";\\n";
                ob_end_flush();
                flush(); // memory_limit のエラーは、まだ送っていない出力を捨てる
                {$end}
            }
            {$before}
            Holder::\$session = PhpLinux\Sandbox::open();
            handle();
            PHP);
        self::assertMatchesRegularExpression('/^workers=\d+ \d+;/', $response);
        self::assertStringContainsString($expected, $response);
        self::assertSame([], self::$fpm->workers());
    }

    /**
     * PHP の文字列に写せなかった結果も、`.so` の側に残さない。
     */
    public function testFatalErrorsLeakNoResults(): void
    {
        $fpm = self::start(self::directory(), 1);
        try {
            $growth = self::growthKb($fpm, static function () use ($fpm): void {
                $response = $fpm->response($fpm->send(<<<'PHP'
                    ini_set('memory_limit', '4M');
                    PhpLinux\Sandbox::run(['head', '-c', '3000000', '/dev/zero'], timeoutMs: 60_000);
                    PHP));
                self::assertStringContainsString('Allowed memory size', $response);
                self::assertSame([], $fpm->workers());
            });
            self::assertLessThan(self::LEAK_KB, $growth, 'RSS (KiB) が増えた');
        } finally {
            $fpm->stop();
        }
    }

    /**
     * `$request` を繰り返す間の、FPM のプロセスの RSS の増加。
     *
     * `$fpm` のプロセスは 1 つだけにして、どれが受けるかで結果を変えない。
     *
     * @param \Closure(int): void $request 何回目かを受け取る
     */
    private static function growthKb(Fpm $fpm, \Closure $request): int
    {
        $children = $fpm->processes();
        self::assertCount(1, $children);
        // 始めの数回は、漏れがなくても増える
        for ($i = 0; $i < 3; $i++) {
            $request($i);
        }
        $before = $fpm->rssKb($children[0]);
        for (; $i < 8; $i++) {
            $request($i);
        }

        return $fpm->rssKb($children[0]) - $before;
    }

    /**
     * 漏れの測り方そのものの確認。
     */
    public function testLeaksAndReplacedProcessesAreFound(): void
    {
        // FFI は、preload したコードだけが使える
        $fpm = self::start(self::directory(), 1, <<<'PHP'
            function leak(int $bytes): void
            {
                $libc = FFI::cdef('void *malloc(size_t size); void *memset(void *to, int value, size_t size);');
                $libc->memset($libc->malloc($bytes), 1, $bytes);
            }
            PHP);
        try {
            $request = static fn(string $code): string => $fpm->response($fpm->send($code));
            $leak = static function () use ($request): void {
                self::assertSame('leaked', $request('leak(3_000_000); echo "leaked";'));
            };
            self::assertGreaterThan(self::LEAK_KB, self::growthKb($fpm, $leak));

            // 漏らすプロセスが途中で終わり、代わりのプロセスが続きを受ける
            $this->expectException(\RuntimeException::class);
            $this->expectExceptionMessage('が終わっている');
            self::growthKb($fpm, static function (int $i) use ($request, $leak): void {
                $leak();
                if ($i === 5) {
                    self::assertSame('last', $request('echo "last"; fastcgi_finish_request(); posix_kill(getmypid(), 9);'));
                }
            });
        } finally {
            $fpm->stop();
        }
    }

    public function testNothingIsLeftOnTheDisk(): void
    {
        $dir = self::directory();
        $fpm = self::start($dir, 1);
        // www-data のファイルも消す
        self::assertSame('1', $fpm->response($fpm->send('echo file_put_contents(__DIR__ . "/f", "a");')));
        self::assertFileExists("{$dir}/f");
        $fpm->stop();
        self::assertDirectoryDoesNotExist($dir);

        $dir = self::directory();
        try {
            self::start($dir, 1, 'throw new Exception();');
            self::fail('起動できた');
        } catch (\RuntimeException $e) {
            self::assertStringContainsString('PHP-FPM が起動しない', $e->getMessage());
        }
        self::assertDirectoryDoesNotExist($dir);
    }

    /**
     * FPM のプロセスごと止められたら、切断で終わる。
     */
    public function testKilledProcessLeavesNothing(): void
    {
        $connection = self::$fpm->send(<<<'PHP'
            $session = PhpLinux\Sandbox::open();
            file_put_contents(__DIR__ . '/worker', trim(file_get_contents('/proc/thread-self/children')));
            posix_kill(getmypid(), 9);
            PHP);
        self::assertSame('', stream_get_contents($connection));
        $worker = (int) file_get_contents(self::$dir . '/worker');
        self::assertGreaterThan(0, $worker);
        VmTestCase::assertProcessEnds($worker, 'SIGKILL');
    }

    private static function request(string $code, string $body = ''): string
    {
        return self::$fpm->response(self::$fpm->send($code, $body));
    }
}
