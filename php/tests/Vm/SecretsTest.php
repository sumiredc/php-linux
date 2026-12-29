<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Vm;

use PhpLinux\Tests\ChildPhp;
use PHPUnit\Framework\Attributes\DataProvider;

/**
 * 引数がトレースに残る設定でも、例外をログに出したときに、環境変数と stdin の中身が見えない。
 */
final class SecretsTest extends VmTestCase
{
    /**
     * @return iterable<string, array{string, string}> 例外を投げるコードと、通るはずの関数
     */
    public static function failures(): iterable
    {
        yield 'JSON にできない' => ['$exec(["TOKEN" => "SECRET", "BAD" => "\xff"]);', 'encode'];
        yield '閉じてある' => ['$session->close(); $exec(["TOKEN" => "SECRET"]);', 'exec'];
        yield 'ハンドラーの例外' => [
            'pcntl_async_signals(true);
            pcntl_signal(SIGALRM, fn() => throw new RuntimeException("alarm"));
            $killer = proc_open(["sh", "-c", "sleep 0.2; kill -ALRM " . getmypid()], [], $pipes);
            $exec(["TOKEN" => "SECRET"]);',
            'withoutSignalHandlers',
        ];
        yield 'writeFile の前に閉じてある' => ['$session->close(); $session->writeFile("/f", "SECRET");', 'writeFile'];
        yield 'writeFile 中のハンドラーの例外' => [
            // 書き込みを遅くし、負荷が高くても、シグナルが呼び出しの途中に届くようにする
            '$slow = "rm /bin/cat; printf \'#!/bin/sh\\nsleep 2; exec busybox cat\' >/bin/cat; chmod 755 /bin/cat";
            $session->exec(["sh", "-c", $slow], user: "root")->exitCode === 0 || exit(1);
            pcntl_async_signals(true);
            pcntl_signal(SIGALRM, fn() => throw new RuntimeException("alarm"));
            $killer = proc_open(["sh", "-c", "sleep 0.2; kill -ALRM " . getmypid()], [], $pipes);
            $session->writeFile("/work/f", "SECRET");',
            'call',
        ];
        yield 'open の失敗' => ['PhpLinux\Sandbox::open(new PhpLinux\Config(memoryLimitMb: 1));', 'open'];
    }

    #[DataProvider('failures')]
    public function testTraceHidesSecrets(string $code, string $function): void
    {
        [$status, $stdout] = ChildPhp::run(<<<PHP
            \$session = PhpLinux\Sandbox::open();
            \$exec = fn(#[SensitiveParameter] array \$env) => \$session->exec(
                ["sleep", "2"], stdin: "SECRET", env: \$env, cwd: "/", user: "root");
            try {
                {$code}
                echo "例外にならない";
            } catch (Exception \$e) {
                var_dump(\$e);
                print_r(\$e);
                print_r(\$e->getTrace());
                echo \$e;
                foreach (\$e->getTrace() as \$frame) {
                    if ((\$frame["class"] ?? "") === "PhpLinux\Internal\Vm") {
                        echo "\\n通った: {\$frame['function']};";
                        foreach (\$frame["args"] ?? [] as \$arg) {
                            echo \$arg instanceof Closure ? "クロージャが見える" : "";
                        }
                    }
                }
            }
            PHP, options: ['-d', 'zend.exception_ignore_args=0']);
        self::assertSame(0, $status, $stdout);
        self::assertStringContainsString("通った: {$function};", $stdout);
        self::assertStringContainsString('SensitiveParameterValue', $stdout);
        self::assertStringNotContainsString('SECRET', $stdout);
        self::assertStringNotContainsString('クロージャが見える', $stdout);
    }
}
