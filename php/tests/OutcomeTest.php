<?php

declare(strict_types=1);

namespace PhpLinux\Tests;

use PhpLinux\Exception\CommandStartException;
use PhpLinux\Exception\EngineException;
use PhpLinux\Exception\FileException;
use PhpLinux\Exception\InvalidArgumentException;
use PhpLinux\Exception\OutputLimitException;
use PhpLinux\Exception\SandboxException;
use PhpLinux\Exception\SessionClosedException;
use PhpLinux\Exception\TimeoutException;
use PhpLinux\Internal\Outcome;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

final class OutcomeTest extends TestCase
{
    public function testFinishedCommandBecomesResult(): void
    {
        $meta = '{"status":"exited","exit_code":3,"signal":null,"duration_ms":180,"session_alive":true,"error":null}';
        self::assertSame(
            ['stdout' => "\x00\xff", 'stderr' => '', 'exitCode' => 3, 'signal' => null, 'durationMs' => 180],
            get_object_vars(Outcome::parse($meta, "\x00\xff", '')->result()),
        );

        $meta = '{"status":"signaled","exit_code":null,"signal":9,"duration_ms":1,"session_alive":true,"error":null}';
        $result = Outcome::parse($meta, '', 'e')->result();
        self::assertNull($result->exitCode);
        self::assertSame(9, $result->signal);
        self::assertSame('e', $result->stderr);
    }

    public function testContentOfAFile(): void
    {
        $ok = '{"status":"ok","duration_ms":0,"session_alive":true,"error":null}';
        self::assertSame("\x00\xff", Outcome::parse($ok, "\x00\xff", '')->content());
        $exited = '{"status":"exited","exit_code":0,"duration_ms":0,"session_alive":true,"error":null}';
        $this->expectException(EngineException::class);
        Outcome::parse($exited, '', '')->content();
    }

    /**
     * PRD §5.1 の表。
     *
     * @return iterable<string, array{string, class-string<SandboxException>}>
     */
    public static function failures(): iterable
    {
        yield 'start_failed' => ['start_failed', CommandStartException::class];
        yield 'file_error' => ['file_error', FileException::class];
        yield 'timeout' => ['timeout', TimeoutException::class];
        yield 'output_limit' => ['output_limit', OutputLimitException::class];
        yield 'session_closed' => ['session_closed', SessionClosedException::class];
        yield 'invalid_request' => ['invalid_request', InvalidArgumentException::class];
        yield 'engine_error' => ['engine_error', EngineException::class];
    }

    /**
     * @param class-string<SandboxException> $class
     */
    #[DataProvider('failures')]
    public function testFailureBecomesException(string $status, string $class): void
    {
        $meta = '{"status":"' . $status . '","exit_code":null,"signal":null,"duration_ms":7,"session_alive":true,'
            . '"error":{"code":"detail","message":"理由"}}';
        try {
            Outcome::parse($meta, "\xff", 'err')->result();
            self::fail('例外にならない');
        } catch (SandboxException $e) {
            self::assertInstanceOf($class, $e);
            self::assertSame('理由', $e->getMessage());
            self::assertSame('detail', $e->getErrorCode());
            self::assertSame("\xff", $e->getStdout());
            self::assertSame('err', $e->getStderr());
            self::assertSame(7, $e->getDurationMs());
            self::assertTrue($e->isSessionAlive());
        }
    }

    /**
     * @return iterable<string, array{string}>
     */
    public static function unreadable(): iterable
    {
        yield 'JSON ではない' => ['{'];
        yield 'オブジェクトではない' => ['1'];
        yield '項目がない' => ['{"status":"exited"}'];
        yield '未知の status' => ['{"status":"new","duration_ms":0,"session_alive":true}'];
        yield '型が違う' => ['{"status":"exited","exit_code":"0","duration_ms":0,"session_alive":true}'];
        yield 'error の形が違う' => ['{"status":"timeout","duration_ms":0,"session_alive":false,"error":{"code":1}}'];
        yield 'exec では返らない' => ['{"status":"ok","duration_ms":0,"session_alive":true}'];
    }

    #[DataProvider('unreadable')]
    public function testUnreadableMetadataIsAnEngineError(string $meta): void
    {
        $this->expectException(EngineException::class);
        Outcome::parse($meta, '', '')->result();
    }
}
