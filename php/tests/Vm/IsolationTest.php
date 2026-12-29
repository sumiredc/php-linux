<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Vm;

use PhpLinux\Tests\ChildPhp;

/**
 * ワーカーのプロセスが、PHP の持つ物を引き継がない。
 */
final class IsolationTest extends VmTestCase
{
    public function testWorkerInheritsNeitherEnvironmentNorDescriptors(): void
    {
        [$status, $stdout] = ChildPhp::run(<<<'PHP'
            putenv('DB_PASSWORD=secret');
            // DB 接続の代わり
            $server = stream_socket_server('tcp://127.0.0.1:0');
            $client = stream_socket_client('tcp://' . stream_socket_get_name($server, false));
            $file = fopen('composer.json', 'r');
            // 普通に起動したプロセスには渡る
            passthru('echo "$DB_PASSWORD"; readlink /proc/self/fd/* | grep -c -e "^socket:" -e "/composer.json$"');

            $session = PhpLinux\Sandbox::open();
            $worker = trim(file_get_contents('/proc/thread-self/children'));
            passthru(getenv('SANDBOX_PRIVILEGED_PERL') . " ci/inspect-process.pl {$worker} | sort -V", $status);
            echo $session->exec(['echo', 'ok'])->stdout;
            exit($status);
            PHP);
        self::assertSame(0, $status, $stdout);
        $image = preg_quote(ChildPhp::root(), '~') . '/lib/alpine\.erofs';
        self::assertMatchesRegularExpression(
            "~^secret\n3\ncwd=/\nenviron=\nfd/0=/dev/null\nfd/1=/dev/null\nfd/2=/dev/null\n"
                . "fd/3=socket:\[\d+\]\nfd/4={$image}\n(fd/\d+=anon_inode:\[eventfd\]\n)+ok\n$~D",
            $stdout,
        );
    }

    public function testCtrlCReachesOnlyPhp(): void
    {
        [$status, $stdout] = ChildPhp::run(<<<'PHP'
            posix_setpgid(0, 0);
            pcntl_async_signals(true);
            pcntl_signal(SIGINT, function () { echo "SIGINT\n"; });
            $session = PhpLinux\Sandbox::open();
            // 端末と同じく、プロセスグループの全員に送る
            posix_kill(0, SIGINT);
            usleep(100_000);
            echo $session->exec(['echo', 'ok'])->stdout;

            // PHP が終われば、ワーカーも終わる
            pcntl_signal(SIGINT, SIG_DFL);
            echo trim(file_get_contents('/proc/thread-self/children')), "\n";
            posix_kill(0, SIGINT);
            PHP);
        self::assertSame(SIGINT, $status, $stdout);
        self::assertStringStartsWith("SIGINT\nok\n", $stdout);
        $worker = (int) substr($stdout, strlen("SIGINT\nok\n"));
        self::assertGreaterThan(0, $worker, $stdout);
        self::assertProcessEnds($worker, 'Ctrl-C');
    }
}
