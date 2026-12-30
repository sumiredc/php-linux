<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Endurance;

/**
 * 1 つの PHP プロセスで VM の使用を繰り返し、1 回ごとに、残った物とメモリを外から調べる。
 */
final class Endurance
{
    public const array CASES = ['cli', 'cli-jit', 'fpm', 'fpm-jit'];

    /**
     * @return string 失敗の理由。合格なら空
     */
    public static function run(string $case, int $count, string $commit): string
    {
        $log = new Log($case, $count, $commit);
        echo "{$case}: {$count} 回。記録は {$log->path}\n";
        $target = null;
        try {
            $target = new Target(str_starts_with($case, 'fpm'));
            self::repeat($target, $case, $count, $log);
            $log->assertSourcesUnchanged();
            $failure = '';
        } catch (\Throwable $e) {
            $failure = $e->getMessage();
        } finally {
            $target?->stop();
        }
        $log->finish($failure);
        echo "{$case}: ", $failure === '' ? '合格' : "不合格: {$failure}", "\n";

        return $failure;
    }

    private static function repeat(Target $target, string $case, int $count, Log $log): void
    {
        $fpm = str_starts_with($case, 'fpm');
        $jit = str_ends_with($case, '-jit') ? '1' : '0';
        $target->request('probe'); // OPcache が serve.php を写すまでの間だけ、その fd がある
        $fds = $target->request('probe');
        $threads = Memory::of($target->pid)->threads;
        $contents = Container::contents();
        $usedKb = $virtualKb = [];
        $started = hrtime(true);
        for ($i = 0; $i < $count; $i++) {
            $scenario = Scenario::at($i);
            $where = "{$i} 回目 ({$scenario->value})";
            $before = hrtime(true);
            $response = $target->request("{$i} {$jit}");
            $ms = intdiv(hrtime(true) - $before, 1_000_000);
            if (preg_match($scenario->expected($fpm), $response) !== 1) {
                throw new \RuntimeException("{$where} の応答が違う: " . substr($response, 0, 1000));
            }

            // FPM では、別のリクエストで調べる。前のリクエストの後始末が全て終わった後になる
            $probe = $target->request('probe');
            $memory = Memory::of($target->pid);
            $usedKb[] = $memory->usedKb();
            $virtualKb[] = $memory->virtual;
            $log->add($i, $scenario, $ms, $memory, (int) array_sum((array) json_decode($probe, true)));

            // PHP のプロセスが入れ替わったときも、ここで分かる
            $now = Container::contents();
            if ($now !== $contents) {
                throw new \RuntimeException("{$where} の後に残った物: " . self::list(array_diff($now, $contents))
                    . '。なくなった物: ' . self::list(array_diff($contents, $now)));
            }
            if ($probe !== $fds) {
                throw new \RuntimeException("{$where} の後に、PHP の fd (種類 => 数) が変わった: " . self::changes($fds, $probe));
            }
            if ($memory->threads !== $threads) {
                throw new \RuntimeException("{$where} の後に、PHP のスレッドが変わった: {$threads} → {$memory->threads}");
            }
            $done = $i + 1;
            if ($done % Scenario::CYCLE === 0 || $done === $count) {
                foreach (['メモリ' => $usedKb, 'アドレス空間 (VmSize)' => $virtualKb] as $name => $values) {
                    $growth = Growth::of($values, $count);
                    if ($growth !== null && $growth->maxKb > Growth::LIMIT_KB) {
                        throw new \RuntimeException("{$where} までに、PHP の{$name}が {$growth->maxKb} KiB 増えた (上限 " . Growth::LIMIT_KB . ' KiB)');
                    }
                }
            }
            if ($done % 100 === 0 || $done === $count) {
                printf(
                    "%s: %d / %d 回、%d 秒、メモリ %d KiB、VmSize %d KiB\n",
                    $case,
                    $done,
                    $count,
                    intdiv(hrtime(true) - $started, 1_000_000_000),
                    $memory->usedKb(),
                    $memory->virtual,
                );
            }
        }
    }

    private static function changes(string $beforeJson, string $afterJson): string
    {
        /** @var array<string, int> $before */
        $before = json_decode($beforeJson, true);
        /** @var array<string, int> $after */
        $after = json_decode($afterJson, true);
        $flags = JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE | JSON_THROW_ON_ERROR;

        return json_encode(array_diff_assoc($before, $after), $flags) . ' → ' . json_encode(array_diff_assoc($after, $before), $flags);
    }

    /**
     * @param array<string> $items
     */
    private static function list(array $items): string
    {
        return $items === [] ? 'なし' : implode('、', $items);
    }
}
