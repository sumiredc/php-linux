<?php

declare(strict_types=1);

// ci/endurance.sh が、コンテナの中で動かす。
//   run.php status
//   run.php <commit> <回数> [場合...]

use PhpLinux\Tests\Endurance\Endurance;
use PhpLinux\Tests\Endurance\Growth;
use PhpLinux\Tests\Endurance\Log;

require dirname(__DIR__, 3) . '/vendor/autoload.php';

$arguments = array_slice($argv, 1);
if ($arguments === ['status']) {
    echo Log::table();
    exit;
}
[$commit, $count] = $arguments + ['', ''];
$cases = array_slice($arguments, 2) ?: Endurance::CASES;
if (!ctype_digit($count) || (int) $count < Growth::MINIMUM_COUNT || array_diff($cases, Endurance::CASES) !== []) {
    fwrite(STDERR, '回数は ' . Growth::MINIMUM_COUNT . ' 以上、場合は ' . implode('、', Endurance::CASES) . " から選ぶ\n");
    exit(2);
}
$failed = false;
foreach ($cases as $case) {
    // 1 つが不合格でも、残りの結果まで出す
    $failed = Endurance::run($case, (int) $count, $commit) !== '' || $failed;
}
exit($failed ? 1 : 0);
