<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Vm;

use PhpLinux\Tests\ChildPhp;
use PhpLinux\Tests\Fpm;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\Attributes\Group;

/**
 * `.so` の呼び出し中に、`max_execution_time` が過ぎないこと。
 */
final class TimeLimitTest extends VmTestCase
{
    /**
     * NTS は CPU 時間で数え、過ぎると SIGPROF が届く。すぐに過ぎるように、残りを直接縮める。ZTS は実時間で数える。
     */
    private const string LIMIT = <<<'PHP'
        const TIMEOUT_MS = PHP_ZTS ? 1500 : 500;
        final class Limit
        {
            private static FFI $libc;
            private static FFI\CData $timer;
            /** 1 秒にし、NTS では、残りを CPU 時間の `$us` マイクロ秒にする */
            static function start(int $us): void
            {
                self::$libc ??= FFI::cdef('struct itimerval { long v[4]; }; int setitimer(int, struct itimerval *, void *); int getitimer(int, struct itimerval *);');
                self::$timer ??= self::$libc->new('struct itimerval');
                set_time_limit(1);
                if (!PHP_ZTS) {
                    self::$timer->v[2] = 0;
                    self::$timer->v[3] = $us;
                    self::$libc->setitimer(2, FFI::addr(self::$timer), null) === 0 || throw new Exception('setitimer');
                }
            }
            /** NTS で、始めから数え直しているか */
            static function isReset(): bool
            {
                self::$libc->getitimer(2, FFI::addr(self::$timer));
                return self::$timer->v[2] * 1_000_000 + self::$timer->v[3] > 800_000;
            }
        }

        PHP;

    public function testLimitDoesNotExpireDuringExec(): void
    {
        // 空の出力を受け取り続けて、CPU 時間も使う
        $root = self::packageWithWorker('opened(); put("\x85\0\0\0\0" x 10000) while 1;');
        [$status, $stdout] = ChildPhp::run(self::LIMIT . <<<'PHP'
            $session = PhpLinux\Sandbox::open(new PhpLinux\Config(bootTimeoutMs: 20_000));
            Limit::start(50_000);
            $cpu = getrusage();
            try {
                // 混んだマシンでも、CPU 時間を使い切れる長さにする
                $session->exec(['a'], timeoutMs: 1500);
            } catch (PhpLinux\Exception\TimeoutException $e) {
                echo "timeout\n";
            }
            $us = static fn(array $r): int => ($r['ru_utime.tv_sec'] + $r['ru_stime.tv_sec']) * 1_000_000 + $r['ru_utime.tv_usec'] + $r['ru_stime.tv_usec'];
            echo $us(getrusage()) - $us($cpu) > 50_000 ? "used\n" : "CPU 時間が足りず、確かめられていない\n";
            // 戻した制限は働く
            for ($end = hrtime(true) + 20e9; hrtime(true) < $end;);
            PHP, $root);
        self::assertStringStartsWith("timeout\nused\n", $stdout);
        self::assertStringContainsString('Maximum execution time of 1 second exceeded', $stdout);
        self::assertSame(255, $status);
    }

    /**
     * 待ちうる呼び出しの全て。ZTS では、制限より長く待たせる。NTS では、数え直していることを確かめる。
     */
    public function testEveryCallStopsTheLimit(): void
    {
        // open の要求にだけ応えて、黙る
        $root = self::packageWithWorker('opened();');
        $silent = self::packageWithWorker('');
        $script = self::LIMIT . <<<'PHP'
            function check(string $name, Closure $call): void
            {
                Limit::start(600_000);
                try {
                    $call();
                    echo $name;
                } catch (PhpLinux\Exception\TimeoutException) {
                    echo "{$name}: timeout";
                }
                echo ' ', ini_get('max_execution_time'), PHP_ZTS || Limit::isReset() ? " ok\n" : " 数え直していない\n";
            }

            PHP;
        self::assertSame([0, "open: timeout 1 ok\n"], ChildPhp::run($script . <<<'PHP'
            check('open', fn() => PhpLinux\Sandbox::open(new PhpLinux\Config(bootTimeoutMs: TIMEOUT_MS)));
            PHP, $silent));
        self::assertSame([0, "exec: timeout 1 ok\nwrite: timeout 1 ok\nread: timeout 1 ok\nclose 1 ok\n"], ChildPhp::run($script . <<<'PHP'
            $open = fn() => PhpLinux\Sandbox::open(new PhpLinux\Config(bootTimeoutMs: 20_000, ioTimeoutMs: TIMEOUT_MS));
            set_time_limit(0);
            $session = $open();
            check('exec', fn() => $session->exec(['a'], timeoutMs: TIMEOUT_MS));
            set_time_limit(0);
            $session = $open();
            check('write', fn() => $session->writeFile('/f', ''));
            set_time_limit(0);
            $session = $open();
            check('read', fn() => $session->readFile('/f'));
            set_time_limit(0);
            $session = $open();
            check('close', fn() => $session->close());
            set_time_limit(0);
            PHP, $root));
    }

    /**
     * @return iterable<string, array{array<string, string>}>
     */
    public static function fixedLimits(): iterable
    {
        yield 'php_admin_value で固定' => [['max_execution_time' => '40']];
        // preload した後に消える
        yield 'set_time_limit を使えない' => [['disable_functions' => 'set_time_limit']];
    }

    /**
     * 止められなくても、今までどおり動く。
     *
     * @param array<string, string> $admin
     */
    #[DataProvider('fixedLimits')]
    #[Group('fpm')]
    public function testFpmPoolCanFixTheLimit(array $admin): void
    {
        self::assertSame('no 40 ok 40', self::fpm(['max_execution_time' => '40'], $admin, <<<'PHP'
            echo function_exists('set_time_limit') && set_time_limit(50) ? 'yes ' : 'no ', ini_get('max_execution_time'), ' ';
            echo trim(PhpLinux\Sandbox::run(['echo', 'ok'], timeoutMs: 60_000)->stdout), ' ', ini_get('max_execution_time');
            PHP));
    }

    /**
     * README の「止められない環境」の避け方。実時間で数える ZTS では過ぎるが、PHP ごと落ちずに VM も閉じる。
     */
    #[Group('fpm')]
    public function testFixedLimitExpiresAsAnOrdinaryFatalError(): void
    {
        $response = self::fpm(['fatal_error_backtraces' => '0'], ['max_execution_time' => '2'], <<<'PHP'
            echo PhpLinux\Sandbox::open()->exec(['sh', '-c', 'sleep 4; echo ok'], timeoutMs: 60_000)->stdout;
            PHP);
        if (PHP_ZTS) {
            self::assertStringContainsString('Maximum execution time of 2 seconds exceeded', $response);
        } else {
            self::assertSame("ok\n", $response);
        }
    }

    /**
     * プロセスが 1 つの FPM で動かし、ワーカーが残らないことを確かめる。
     *
     * @param array<string, string> $ini
     * @param array<string, string> $admin
     */
    private static function fpm(array $ini, array $admin, string $code): string
    {
        $dir = sys_get_temp_dir() . '/php-linux-limit-' . bin2hex(random_bytes(8));
        mkdir($dir);
        chmod($dir, 0o777); // www-data も書く
        $root = ChildPhp::root();
        $fpm = new Fpm($dir, [
            'ffi.preload' => "{$root}/lib/php_linux_sandbox.ffi.h",
            'opcache.preload' => "{$root}/php/preload.php",
            'opcache.preload_user' => 'www-data',
            'display_errors' => '1',
            ...$ini,
        ], 1, $admin);
        try {
            $response = $fpm->response($fpm->send($code));
            self::assertSame([], $fpm->workers());

            return $response;
        } finally {
            $fpm->stop();
            foreach (glob("{$dir}/*") ?: [] as $file) {
                unlink($file);
            }
            rmdir($dir);
        }
    }
}
