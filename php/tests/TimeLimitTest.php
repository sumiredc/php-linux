<?php

declare(strict_types=1);

namespace PhpLinux\Tests;

use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * `Vm::uninterrupted()` が止めて戻す値。`.so` の呼び出しで働くことは、`Vm\TimeLimitTest` で確かめる。
 */
final class TimeLimitTest extends TestCase
{
    private const string HELPERS = <<<'PHP'
        use PhpLinux\Internal\Vm;
        function limit(): void { echo ini_get('max_execution_time'), ' '; }

        PHP;

    /**
     * @return iterable<string, array{string, string, 2?: list<string>}> コード、出力、php の引数
     */
    public static function calls(): iterable
    {
        yield '戻り値と値' => ['set_time_limit(30); echo Vm::uninterrupted(function () { limit(); return "a "; }); limit();', '0 a 30 '];
        yield '例外' => [
            'set_time_limit(30); try { Vm::uninterrupted(fn() => throw new Exception("e ")); } catch (Exception $e) { echo $e->getMessage(); } limit();',
            'e 30 ',
        ];
        yield '入れ子' => [
            'set_time_limit(30); Vm::uninterrupted(function () { Vm::uninterrupted(limit(...)); limit(); }); limit();',
            '0 0 30 ',
        ];
        yield 'CLI の既定 (0)' => ['Vm::uninterrupted(limit(...)); limit();', '0 0 '];
        yield '負の数' => ['Vm::uninterrupted(limit(...)); limit();', '-1 -1 ', ['-d', 'max_execution_time=-1']];
        yield '何度も変えたら、最後の値' => ['set_time_limit(30); set_time_limit(20); Vm::uninterrupted(limit(...)); limit();', '0 20 '];
        yield 'shutdown 関数' => ['set_time_limit(30); register_shutdown_function(function () { Vm::uninterrupted(limit(...)); limit(); });', '0 30 '];
        yield 'デストラクター' => [
            'class D { function __destruct() { Vm::uninterrupted(limit(...)); limit(); } } set_time_limit(30); $d = new D();',
            '0 30 ',
        ];
        yield 'set_time_limit が使えない' => [
            'ini_set("max_execution_time", "30"); Vm::uninterrupted(limit(...)); limit();',
            '30 30 ',
            ['-d', 'disable_functions=set_time_limit'],
        ];
        yield 'ini_get が使えない' => [
            'set_time_limit(30); echo Vm::uninterrupted(fn() => "a"), ini_get_all("core")["max_execution_time"]["local_value"];',
            'a30',
            ['-d', 'disable_functions=ini_get'],
        ];
    }

    /**
     * @param list<string> $options
     */
    #[DataProvider('calls')]
    public function testLimitIsStoppedAndRestored(string $code, string $expected, array $options = []): void
    {
        self::assertSame([0, $expected], ChildPhp::run(self::HELPERS . $code, options: $options));
    }

    /**
     * 時間切れの後の shutdown 関数には、PHP は制限をかけない。その中で `.so` を呼んでも、かけない。
     */
    public function testLimitIsNotRestoredAfterItExpired(): void
    {
        [$status, $stdout] = ChildPhp::run(self::HELPERS . <<<'PHP'
            register_shutdown_function(function () {
                Vm::uninterrupted(limit(...));
                limit();
                for ($end = hrtime(true) + 1.5e9; hrtime(true) < $end;);
                echo 'done';
            });
            set_time_limit(1);
            while (true);
            PHP);
        self::assertSame(255, $status);
        self::assertStringContainsString('Maximum execution time of 1 second exceeded', $stdout);
        self::assertStringEndsWith('0 0 done', $stdout);
    }
}
