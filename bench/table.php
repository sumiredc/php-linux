<?php

declare(strict_types=1);

// native.jsonl、vm.jsonl (JIT なし)、jit.jsonl (JIT あり) (1 行が 1 回分) を表にする。bench/run.sh が使う。引数: これらのあるディレクトリ
// 他の処理の影響は遅くなる向きにだけ働くため、比べるのは最も速い回にし、最も遅い回も示す。

/** @return list<array<mixed>> */
function rounds(string $path): array
{
    return array_map(
        static fn(string $line): array => json_decode($line, true, flags: JSON_THROW_ON_ERROR),
        file($path, FILE_IGNORE_NEW_LINES) ?: throw new RuntimeException("読めない: {$path}"),
    );
}

/**
 * 最も速い回と遅い回。桁数は、有効数字が 3 桁以上になるようにする。
 *
 * @param list<float> $seconds
 */
function range_of(array $seconds, float $unit): string
{
    $decimals = max(0, 2 - (int) floor(log10(min($seconds) / $unit)));

    return number_format(min($seconds) / $unit, $decimals) . '〜' . number_format(max($seconds) / $unit, $decimals);
}

$workloads = json_decode((string) file_get_contents(__DIR__ . '/workloads.json'), true, flags: JSON_THROW_ON_ERROR);
$native = rounds("{$argv[1]}/native.jsonl");
$vm = rounds("{$argv[1]}/vm.jsonl");
$jit = rounds("{$argv[1]}/jit.jsonl");

echo "| VM だけの項目 | JIT なし (ms) | JIT あり (ms) |\n| --- | ---: | ---: |\n";
foreach (array_keys($vm[0]['steps']) as $step) {
    $times = array_map(
        static fn(array $rounds): string => range_of(array_column(array_column($rounds, 'steps'), $step), 1e-3),
        [$vm, $jit],
    );
    printf("| %s | %s | %s |\n", $step, ...$times);
}
echo "\n「遅さ」はネイティブとの比 (JIT なし / あり)、「JIT の効果」は JIT なしの何倍速いか。\n\n";
echo "| 処理 | 単位 | ネイティブ (µs) | JIT なし (µs) | JIT あり (µs) | 遅さ | JIT の効果 |\n";
echo "| --- | --- | ---: | ---: | ---: | ---: | ---: |\n";
foreach ($workloads as $i => $workload) {
    $base = array_column($native, $i);
    $guest = array_column(array_column($vm, 'rates'), $i);
    $fast = array_column(array_column($jit, 'rates'), $i);
    printf(
        "| %s | 1 %s | %s | %s | %s | %.0f / %.0f 倍 | %.2f 倍 |\n",
        $workload['name'],
        $workload['unit'],
        range_of($base, 1e-6),
        range_of($guest, 1e-6),
        range_of($fast, 1e-6),
        min($guest) / min($base),
        min($fast) / min($base),
        min($guest) / min($fast),
    );
}
