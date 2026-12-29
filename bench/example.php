<?php

declare(strict_types=1);

// PRD.md §5.2 の最初のコード例を、書いてあるとおりに動かす。bench/run.sh check が使う。
// 引数: 入力のディレクトリ

require __DIR__ . '/../vendor/autoload.php';

$prd = (string) file_get_contents(__DIR__ . '/../PRD.md');
if (preg_match('/^### 5\.2 .*?^```php\n(.*?)^```$/ms', $prd, $match) !== 1) {
    throw new RuntimeException('PRD.md にコード例がない');
}
$code = (string) file_get_contents("{$argv[1]}/report.py");
$bytes = (string) file_get_contents("{$argv[1]}/sales.csv");
eval('use PhpLinux\{Config, Sandbox};' . $match[1]);

// $result は、例の最後の Sandbox::run() の物に変わっている
$report = json_decode($report, true, flags: JSON_THROW_ON_ERROR);
$count = array_sum(array_column($report['rows'], 'count'));
if ($count !== 1990 || $report['skipped'] !== 10 || !str_starts_with($result->stdout, 'Linux ')) {
    throw new RuntimeException("結果が違う: {$count} 行, {$result->stdout}");
}

// 共有ライブラリが足りないと、読み込んだときに失敗する
$modules = 'bz2, ctypes, curses, dbm.gnu, decimal, hashlib, lzma, readline, sqlite3, ssl, uuid, zlib, zoneinfo';
$session = PhpLinux\Sandbox::open(new PhpLinux\Config(image: 'python', memoryLimitMb: 256));
$result = $session->exec(['python3', '-c', "import {$modules}\nprint(zoneinfo.ZoneInfo('Asia/Tokyo'))"], timeoutMs: 60_000);
$session->close();
if ($result->exitCode !== 0 || $result->stdout !== "Asia/Tokyo\n") {
    throw new RuntimeException($result->stderr);
}
echo "PRD のコード例: OK\n";
