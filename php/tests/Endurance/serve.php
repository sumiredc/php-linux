<?php

declare(strict_types=1);

// 測られる側の入口。FPM ではリクエストごとに、CLI では 1 度だけ動く。

use PhpLinux\Tests\Endurance\App;

require dirname(__DIR__, 3) . '/vendor/autoload.php';

if (PHP_SAPI !== 'cli') {
    echo App::handle((string) file_get_contents('php://input'));

    return;
}
while (($line = fgets(STDIN)) !== false) {
    fwrite(STDOUT, json_encode(App::handle(rtrim($line, "\n")), JSON_THROW_ON_ERROR) . "\n");
}
