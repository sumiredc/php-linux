<?php

declare(strict_types=1);

/*
 * Valgrind で動かすテストの数と、除くテストに一致する正規表現を、1 行ずつ出力する。
 *   phpunit --list-tests | php plan.php <除く物の一覧>
 *
 * 一覧の名前は、データセットまで完全に一致させる。テストやデータセットを足しても、書き足すまでは除かれない。
 */

preg_match_all('/^ - PhpLinux\\\\Tests\\\\Vm\\\\(.+)$/m', (string) stream_get_contents(STDIN), $matches);
$tests = $matches[1];
$excluded = array_values(array_filter(
    (array) file($argv[1], FILE_IGNORE_NEW_LINES),
    static fn($line) => $line !== '' && !str_starts_with($line, '#'),
));
foreach (array_count_values($excluded) as $name => $count) {
    if ($count !== 1 || !in_array($name, $tests, true)) {
        fwrite(STDERR, "{$argv[1]}: {$name} というテストがないか、2 度書いてある\n");
        exit(1);
    }
}
fprintf(STDERR, "%d 件のうち、%d 件を除く\n", count($tests), count($excluded));

// 一覧では テスト"データセット"、正規表現と比べるときは テスト with data set "データセット"
$patterns = array_map(
    static fn(string $name) => preg_quote((string) preg_replace('/"/', ' with data set "', $name, 1), '/'),
    $excluded,
);
echo count($tests) - count($excluded), "\n/\\\\(", implode('|', $patterns), ")$/\n";
