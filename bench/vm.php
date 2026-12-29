<?php

declare(strict_types=1);

// workloads.json を VM の中で動かし、かかった秒数を 1 行の JSON で出す。bench/run.sh が使う。
// 引数: 入力のディレクトリ、JIT を使うか (on か off)

require __DIR__ . '/../vendor/autoload.php';

use PhpLinux\Config;
use PhpLinux\Sandbox;

/** 直前の呼び出しからの秒数 */
function lap(): float
{
    static $last = 0;
    $now = hrtime(true);
    $seconds = ($now - $last) / 1e9;
    $last = $now;

    return $seconds;
}

$workloads = json_decode((string) file_get_contents(__DIR__ . '/workloads.json'), true, flags: JSON_THROW_ON_ERROR);

lap();
$jit = match ($argv[2]) {
    'on' => true,
    'off' => false,
};
$session = Sandbox::open(new Config(image: 'python', memoryLimitMb: 256, jit: $jit));
$steps = ['`Sandbox::open()`' => lap()];
$exec = static function (array $command) use ($session): string {
    $result = $session->exec($command, timeoutMs: 60_000);
    $result->exitCode === 0 || throw new RuntimeException($result->stderr);

    return $result->stdout;
};
$exec(['true']);
$steps['`exec([\'true\'])`'] = lap();
$exec(['python3', '-c', 'pass']); // イメージを読む時間を含む
$steps['Python の起動 (1 回目)'] = lap();
foreach (['report.py', 'sales.csv'] as $name) {
    $session->writeFile("/work/{$name}", (string) file_get_contents("{$argv[1]}/{$name}"));
}
lap();
$exec(['sh', '-c', 'python3 report.py <sales.csv']);
$steps['`report.py` (1 回目)'] = lap();

$rates = [];
foreach ($workloads as $workload) {
    lap();
    $stdout = $exec([...$workload['command'], (string) $workload['vm']]);
    $elapsed = lap();
    $rates[] = (($workload['self_timed'] ?? false) ? (float) $stdout : $elapsed) / $workload['vm'];
}
$session->close();

echo json_encode(['steps' => $steps, 'rates' => $rates], JSON_THROW_ON_ERROR), "\n";
