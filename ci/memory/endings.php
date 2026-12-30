<?php

declare(strict_types=1);

/*
 * .so から受け取った物を持ったまま、PHP が途中で終わる場合。ci/memory/check.sh が、1 つずつ Valgrind の下で動かす。
 *   php ci/memory/endings.php <名前>
 */

use PhpLinux\Sandbox;

require __DIR__ . '/../../vendor/autoload.php';

final class Holder
{
    public static mixed $value = null;
}

/** `$seconds` 秒後に、このプロセスへシグナルを送る */
function signalAfter(int $seconds, string $signal): void
{
    Holder::$value = proc_open(['sh', '-c', "sleep {$seconds}; kill -{$signal} " . getmypid()], [], $pipes);
}

/** 必ずシグナルが届くまで続くコマンド */
const SLOW = ['sh', '-c', 'echo started; sleep 3'];

match ($argv[1]) {
    // static 変数に残した VM と、ローカル変数の VM
    'exit' => (static function (): never {
        Holder::$value = Sandbox::open();
        $session = Sandbox::open();
        echo $session->exec(['echo', 'ran'])->stdout;
        exit(3);
    })(),
    'exception' => (static function (): never {
        $session = Sandbox::open();
        echo $session->exec(['echo', 'ran'])->stdout;
        throw new Exception('途中の失敗');
    })(),
    // 結果を PHP の文字列に写す途中で起きる
    'memory-limit' => Sandbox::run(['head', '-c', '3000000', '/dev/zero'], timeoutMs: 60_000),
    // .so の呼び出し中に届くシグナルのハンドラーで終わる
    'exit-in-handler' => (static function (): void {
        pcntl_async_signals(true);
        pcntl_signal(SIGALRM, static function (): never {
            echo "handler\n";
            exit(3);
        });
        $session = Sandbox::open();
        signalAfter(1, 'ALRM');
        $session->exec(SLOW, timeoutMs: 60_000);
        echo "終わらなかった\n";
    })(),
    'time-limit' => (static function (): void {
        $session = Sandbox::open();
        set_time_limit(1);
        echo $session->exec(['echo', 'ran'])->stdout;
        while (true);
    })(),
    // 期限を止められない環境 (disable_functions) で、.so の呼び出し中に期限が来る。NTS の期限は SIGPROF で届く
    'time-limit-in-call' => (static function (): void {
        $session = Sandbox::open();
        signalAfter(1, 'PROF');
        $session->exec(SLOW, timeoutMs: 60_000);
        echo "終わらなかった\n";
    })(),
};
