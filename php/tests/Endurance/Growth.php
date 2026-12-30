<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Endurance;

/**
 * 1 回ごとのメモリの量から、基準の回の後の増加を求める。
 *
 * 1 回ずつの値は、直前に受け取った結果の大きさで上下する。漏れた分は減らないため、1 周 (`Scenario::CYCLE`) ごとの
 * 中央値で比べる。
 */
final readonly class Growth
{
    /** PRD §7 の「RSS の増加が 5 MB 以内」 */
    public const int LIMIT_KB = 5 * 1024;

    /** PRD §7 の「1,000 回目以降」 */
    private const int BASE = 1000;

    /** これより少ないと、基準の回までに 1 周しない */
    public const int MINIMUM_COUNT = 5 * Scenario::CYCLE;

    /**
     * @param int $baseKb 基準の回からの 1 周の量
     * @param int $maxKb 基準からの増加の最大
     * @param int $lastKb 最後の 1 周での増加
     */
    private function __construct(
        public int $baseKb,
        public int $maxKb,
        public int $lastKb,
    ) {}

    /**
     * 増加を数え始める回。全体が短いときは、その 5 分の 1 を過ぎてからにする。
     */
    public static function base(int $count): int
    {
        return min(self::BASE, intdiv($count, 5));
    }

    /**
     * @param list<int> $usedKb 終わった回の量
     * @param int $count 予定の回数
     * @return ?self 基準の後に、比べられる 1 周がまだなければ null
     */
    public static function of(array $usedKb, int $count): ?self
    {
        $base = self::base($count);
        $last = count($usedKb) - Scenario::CYCLE;
        if ($last < $base + Scenario::CYCLE) {
            return null;
        }
        $baseKb = self::median($usedKb, $base);
        $lastKb = self::median($usedKb, $last) - $baseKb;
        $maxKb = $lastKb;
        for ($from = $base + Scenario::CYCLE; $from < $last; $from += Scenario::CYCLE) {
            $maxKb = max($maxKb, self::median($usedKb, $from) - $baseKb);
        }

        return new self($baseKb, $maxKb, $lastKb);
    }

    /**
     * @param list<int> $values
     */
    private static function median(array $values, int $from): int
    {
        $window = array_slice($values, $from, Scenario::CYCLE);
        sort($window);

        return $window[intdiv(count($window), 2)];
    }
}
