<?php

declare(strict_types=1);

namespace PhpLinux\Tests;

use PhpLinux\Result;
use PHPUnit\Framework\TestCase;

final class ResultTest extends TestCase
{
    public function testHoldsExitedCommand(): void
    {
        $result = new Result(stdout: "\x00\xff", stderr: "\xfe\n", exitCode: 1, signal: null, durationMs: 180);

        self::assertSame([
            'stdout' => "\x00\xff",
            'stderr' => "\xfe\n",
            'exitCode' => 1,
            'signal' => null,
            'durationMs' => 180,
        ], get_object_vars($result));
    }

    public function testHoldsSignaledCommand(): void
    {
        $result = new Result(stdout: '', stderr: '', exitCode: null, signal: 9, durationMs: 1);

        self::assertNull($result->exitCode);
        self::assertSame(9, $result->signal);
    }
}
