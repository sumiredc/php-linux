<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Vm;

use PhpLinux\Config;
use PhpLinux\Exception\FileException;
use PhpLinux\Exception\InvalidArgumentException;
use PhpLinux\Exception\SessionClosedException;
use PhpLinux\Sandbox;

final class FileTest extends VmTestCase
{
    public function testContentSurvives(): void
    {
        $session = Sandbox::open();
        foreach (['', "\0", "a\0\xff\r\n", random_bytes(3_000_000)] as $data) {
            $session->writeFile('/work/new/f', $data);
            self::assertTrue($session->readFile('/work/new/f') === $data, strlen($data) . ' バイト');
            self::assertTrue(self::exec($session, ['cat', 'new/f'])->stdout === $data);
        }
        self::sh($session, 'cat >made', "from exec\0");
        self::assertSame("from exec\0", $session->readFile('/work/made'));

        // コマンドとして解釈されない
        $path = "/work/-a 'b' \"c\"\n\$(touch x)`touch x`;touch x\\/日本\n";
        $session->writeFile($path, 'kept');
        self::assertSame('kept', $session->readFile($path));
        self::assertSame(1, self::exec($session, ['test', '-e', 'x'])->exitCode);
    }

    public function testFailuresKeepTheSession(): void
    {
        // 100 MiB を送るため、Valgrind の下では既定の期限を超えることがある
        $session = Sandbox::open(new Config(ioTimeoutMs: 60_000));
        $session->writeFile('/work/f', '12345');
        foreach ([
            'not_found' => fn() => $session->readFile('/work/missing'),
            'permission_denied' => fn() => $session->writeFile('/etc/f', ''),
            'not_regular_file' => fn() => $session->readFile('/work'),
            'no_space' => fn() => $session->writeFile('/work/f', str_repeat("\0", 100 << 20)),
            'too_large' => fn() => $session->readFile('/work/f', maxBytes: 4),
        ] as $code => $call) {
            $e = self::assertThrows(FileException::class, $call);
            self::assertSame($code, $e->getErrorCode(), $e->getMessage());
            self::assertSame('', $e->getStdout());
            self::assertTrue($e->isSessionAlive());
        }
        self::assertSame('12345', $session->readFile('/work/f', maxBytes: 5));
        self::assertSame('12345', $session->readFile('/work/f', maxBytes: PHP_INT_MAX));
        self::assertSame("12345", self::exec($session, ['cat', 'f'])->stdout);
    }

    public function testInvalidArguments(): void
    {
        $session = Sandbox::open();
        foreach (['', 'relative', "/a\0", "/\xff", '/work/', '/' . str_repeat('a', 256)] as $path) {
            foreach ([fn() => $session->writeFile($path, 'x'), fn() => $session->readFile($path)] as $call) {
                $e = self::assertThrows(InvalidArgumentException::class, $call);
                self::assertTrue($e->isSessionAlive());
            }
        }
        $e = self::assertThrows(InvalidArgumentException::class, fn() => $session->readFile('/etc/passwd', -1));
        self::assertTrue($e->isSessionAlive());

        $session->close();
        self::assertThrows(SessionClosedException::class, fn() => $session->writeFile('/work/f', ''));
        self::assertThrows(SessionClosedException::class, fn() => $session->readFile('/work/f', -1));
    }
}
