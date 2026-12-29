<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Vm;

use PhpLinux\Tests\ChildPhp;
use PHPUnit\Framework\Attributes\DataProvider;

/**
 * 決まりに従わないワーカー。乗っ取られたワーカーが何を送っても、PHP は例外を受け取って動き続ける。
 */
final class BrokenWorkerTest extends VmTestCase
{
    /** `$s` は通信路。切断されても終わらないため、SIGKILL で止めるしかない */
    private const string WORKER = <<<'PERL'
        #!/usr/bin/perl
        $SIG{PIPE} = 'IGNORE';
        open(my $s, '+<&=', 3) or die;
        sub put { syswrite($s, $_[0]) }
        sub frame { put(pack('CV', $_[0], length $_[1]) . $_[1]) }
        sub opened { sysread($s, my $head, 13); sysread($s, my $open, unpack('x9 V', $head)); put("phpl\3\0\0\0"); frame(0x81, ''); sysread($s, my $exec, 10) }

        PERL;

    /**
     * @return iterable<string, array{string, string, string}>
     */
    public static function workers(): iterable
    {
        yield 'このプロトコルではない' => ['put("\xff" x 100000) while 1;', 'EngineException', 'このプロトコルを話していない'];
        yield '未知の種類' => ['opened(); frame(0xff, "x");', 'EngineException', 'unknown frame kind'];
        yield '長さの偽り' => ['opened(); put("\x84\xff\xff\xff\xff"); put("x" x 100000) while 1;', 'EngineException', 'too long'];
        yield '長い文言' => ['opened(); frame(0x83, qq({"engine":{"message":") . "x" x 500000 . qq("}}));', 'EngineException', 'too long'];
        yield '深い JSON' => ['opened(); frame(0x83, "[" x 60000);', 'EngineException', 'invalid JSON'];
        yield 'UTF-8 ではない文言' => ['opened(); frame(0x83, qq({"engine":{"message":"\xff"}}));', 'EngineException', 'invalid JSON'];
        yield '型の違い' => ['opened(); frame(0x82, qq({"code":"0"}));', 'EngineException', 'invalid JSON'];
        yield '順序の違い' => ['opened(); frame(0x81, "");', 'EngineException', 'フレームの順序'];
        yield '終わらない出力' => ['opened(); frame(0x84, "x" x 65536) while 1;', 'OutputLimitException', 'output_limit_bytes'];
        yield '終わらない空の出力' => ['opened(); put("\x85\0\0\0\0" x 10000) while 1;', 'TimeoutException', 'timeout_ms'];
    }

    #[DataProvider('workers')]
    public function testPhpSurvives(string $script, string $exception, string $reason): void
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
        file_put_contents("{$lib}/php-linux-worker", self::WORKER . $script . ' sleep 60;');
        chmod("{$lib}/php-linux-worker", 0o755);

        $code = <<<'PHP'
            $start = hrtime(true);
            try {
                $session = PhpLinux\Sandbox::open(new PhpLinux\Config(bootTimeoutMs: 20000));
                $session->exec(['a'], timeoutMs: 1000, outputLimitBytes: 1 << 20);
            } catch (PhpLinux\Exception\SandboxException $e) {
                echo (new ReflectionClass($e))->getShortName(), PHP_EOL;
                echo str_contains($e->getMessage(), REASON) ? 'expected' : $e->getMessage(), PHP_EOL;
                echo json_encode($e->isSessionAlive()), PHP_EOL;
                echo strlen($e->getStdout()) <= 1 << 20 && strlen($e->getMessage()) <= 1 << 16 ? 'bounded' : 'huge', PHP_EOL;
            }
            echo hrtime(true) - $start < 10e9 ? 'soon' : 'late', PHP_EOL;
            preg_match('/VmHWM:\s+(\d+)/', file_get_contents('/proc/self/status'), $m);
            echo $m[1] < 100_000 ? 'small' : "{$m[1]} KiB", PHP_EOL;
            echo 'children:', file_get_contents('/proc/thread-self/children'), PHP_EOL;
            PHP;
        $code = str_replace('REASON', var_export($reason, true), $code);
        [$status, $stdout] = ChildPhp::run($code, $root);
        self::assertSame("{$exception}\nexpected\nfalse\nbounded\nsoon\nsmall\nchildren:\n", $stdout);
        self::assertSame(0, $status);
    }
}
