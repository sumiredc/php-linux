<?php

declare(strict_types=1);

namespace PhpLinux\Tests;

use PhpLinux\Tests\Endurance\Growth;
use PhpLinux\Tests\Endurance\Scenario;
use PHPUnit\Framework\TestCase;

/**
 * 連続実行の検査 (ci/endurance.sh) の判定。本体は VM を長く動かすため、ここでは動かさない。
 */
final class EnduranceTest extends TestCase
{
    public function testOneCycleHasEveryScenario(): void
    {
        $cycle = array_map(Scenario::at(...), range(0, Scenario::CYCLE - 1));
        self::assertEqualsCanonicalizing(Scenario::cases(), array_values(array_unique($cycle, SORT_REGULAR)));
        self::assertCount(Scenario::CYCLE / 2, array_keys($cycle, Scenario::Normal, true));
    }

    public function testGrowthIsCountedAfterTheBase(): void
    {
        self::assertSame([1000, 1000, 200], array_map(Growth::base(...), [10_000, 5000, 1000]));

        // 基準の回までの増加と、その後の一時的な増加は数えない
        $used = self::used(10_000, static fn(int $i): int => min($i, 1000) * 100 + ($i % Scenario::CYCLE === 7 ? 9000 : 0));
        self::assertEquals([100_000, 0, 0], self::growth($used, 10_000));

        // 1 回に 0.6 KiB ずつの漏れ
        $used = self::used(10_000, static fn(int $i): int => 9000 + intdiv($i * 6, 10));
        [, $max, $last] = self::growth($used, 10_000);
        self::assertGreaterThan(Growth::LIMIT_KB, $last);
        self::assertSame($last, $max);

        // 途中で増え、終わる前に減った
        $used = self::used(1000, static fn(int $i): int => $i >= 500 && $i < 600 ? 9000 : 1000);
        self::assertSame([1000, 8000, 0], self::growth($used, 1000));

        // 最後の 1 周だけで増えた
        $used = self::used(1000, static fn(int $i): int => $i >= 1000 - Scenario::CYCLE ? 9000 : 1000);
        self::assertSame([1000, 8000, 8000], self::growth($used, 1000));
    }

    public function testNothingIsComparedBeforeTheBase(): void
    {
        $used = self::used(10_000, static fn(int $i): int => $i);
        self::assertNull(Growth::of(array_slice($used, 0, 1000 + 2 * Scenario::CYCLE - 1), 10_000));
        self::assertNotNull(Growth::of(array_slice($used, 0, 1000 + 2 * Scenario::CYCLE), 10_000));
        self::assertNotNull(Growth::of(array_slice($used, 0, Growth::MINIMUM_COUNT), Growth::MINIMUM_COUNT));
    }

    /**
     * @param \Closure(int): int $kb
     * @return list<int>
     */
    private static function used(int $count, \Closure $kb): array
    {
        return array_map($kb, range(0, $count - 1));
    }

    /**
     * @param list<int> $used
     * @return array{int, int, int}
     */
    private static function growth(array $used, int $count): array
    {
        $growth = Growth::of($used, $count) ?? self::fail('比べられる回数がない');

        return [$growth->baseKb, $growth->maxKb, $growth->lastKb];
    }
}
