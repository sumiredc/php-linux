<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Vm;

use PhpLinux\Exception\SandboxException;
use PhpLinux\Result;
use PhpLinux\Session;
use PhpLinux\Tests\ChildPhp;
use PHPUnit\Framework\TestCase;

/**
 * 本物の VM を動かすテスト。終わったときに、ワーカーが残っていないことも確かめる。
 */
abstract class VmTestCase extends TestCase
{
    /** 偽のワーカーの始めの部分。`$s` は通信路。切断されても終わらないため、SIGKILL で止めるしかない */
    private const string FAKE_WORKER = <<<'PERL'
        #!/usr/bin/perl
        $SIG{PIPE} = 'IGNORE';
        open(my $s, '+<&=', 3) or die;
        sub put { syswrite($s, $_[0]) }
        sub frame { put(pack('CV', $_[0], length $_[1]) . $_[1]) }
        sub opened { sysread($s, my $head, 13); sysread($s, my $open, unpack('x9 V', $head)); put("phpl\4\0\0\0"); frame(0x81, ''); sysread($s, my $exec, 10) }

        PERL;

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

    /**
     * 本物の `.so` と、偽のワーカーを持つパッケージを作る。
     *
     * @param string $script ワーカーの続き。Perl
     * @return string パッケージのルート
     */
    protected static function packageWithWorker(string $script): string
    {
        $root = ChildPhp::copyPackage();
        $lib = "{$root}/lib";
        mkdir($lib);
        $real = ChildPhp::root() . '/lib';
        copy("{$real}/libphp_linux_sandbox.so", "{$lib}/libphp_linux_sandbox.so");
        $header = (string) file_get_contents("{$real}/php_linux_sandbox.ffi.h");
        file_put_contents("{$lib}/php_linux_sandbox.ffi.h", str_replace($real, $lib, $header));
        file_put_contents("{$lib}/image", '');
        file_put_contents("{$lib}/php-linux-images.json", '{"default": "a", "images": {"a": "image"}}');
        file_put_contents("{$lib}/php-linux-worker", self::FAKE_WORKER . $script . ' sleep 60;');
        chmod("{$lib}/php-linux-worker", 0o755);

        return $root;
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
     *
     * @phpstan-impure
     */
    public static function isRunning(int $worker): bool
    {
        return count((array) scandir("/proc/{$worker}/task")) > 3
            || !str_contains((string) file_get_contents("/proc/{$worker}/stat"), ') Z ');
    }
}
