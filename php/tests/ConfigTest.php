<?php

declare(strict_types=1);

namespace PhpLinux\Tests;

use PhpLinux\Config;
use PHPUnit\Framework\TestCase;

final class ConfigTest extends TestCase
{
    public function testDefaultsMatchSpecification(): void
    {
        // PRD §5.1 の表。項目の過不足も検出する
        self::assertSame([
            'image' => null,
            'memoryLimitMb' => 128,
            'bootTimeoutMs' => 5000,
            'sessionTimeoutMs' => 600000,
            'idleTimeoutMs' => 120000,
            'ioTimeoutMs' => 5000,
            'jit' => false,
        ], get_object_vars(new Config()));
    }

    public function testNamedArgumentsOverrideDefaults(): void
    {
        $config = new Config(image: 'python', memoryLimitMb: 256);

        self::assertSame('python', $config->image);
        self::assertSame(256, $config->memoryLimitMb);
        self::assertSame(5000, $config->bootTimeoutMs);
    }
}
