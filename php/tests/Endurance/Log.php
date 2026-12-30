<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Endurance;

/**
 * 1 つの場合の記録。1 回ごとに書き足すため、途中で止まっても、そこまでが残る。
 *
 * 1 行目が条件、2 行目が列の名前、最後の行が結果。結果がなければ、途中で止まっている。
 */
final class Log
{
    public const string DIRECTORY = __DIR__ . '/out';

    private const array COLUMNS = ['iteration', 'scenario', 'ms', 'anon_kb', 'shmem_kb', 'swap_kb', 'file_kb', 'fds', 'threads'];

    /** @var resource */
    private $file;

    public readonly string $path;

    public function __construct(string $case, int $count, string $commit)
    {
        is_dir(self::DIRECTORY) || mkdir(self::DIRECTORY);
        $this->path = self::DIRECTORY . '/' . gmdate('Ymd\THis\Z') . "-{$case}.tsv";
        $file = fopen($this->path, 'xe'); // e がないと、測られる側の PHP も開いたままになる
        if ($file === false) {
            throw new \RuntimeException("{$this->path} を作れない");
        }
        $this->file = $file;
        $this->write("# {$case} {$count} {$commit} " . self::library());
        $this->write(implode("\t", self::COLUMNS));
    }

    public function add(int $iteration, Scenario $scenario, int $ms, Memory $memory, int $fds): void
    {
        $this->write(implode("\t", [
            $iteration, $scenario->value, $ms,
            $memory->anon, $memory->shmem, $memory->swap, $memory->file, $fds, $memory->threads,
        ]));
    }

    /**
     * @param string $failure 空なら合格
     */
    public function finish(string $failure): void
    {
        $this->write('# ' . ($failure === '' ? '合格' : '不合格: ' . strtr($failure, "\r\n|", '   ')));
    }

    private function write(string $line): void
    {
        if (fwrite($this->file, "{$line}\n") !== strlen($line) + 1) {
            throw new \RuntimeException("{$this->path} に書けない");
        }
    }

    /**
     * 全ての記録の表。
     */
    public static function table(): string
    {
        $table = "| 開始 (UTC) | 場合 | 終わった回数 | 基準の量 (KiB) | 増加の最大 | 最後の増加 | 1 万回に直した増加 | 結果 | commit | lib/ |\n"
            . "| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- | --- |\n";
        foreach (glob(self::DIRECTORY . '/*.tsv') ?: [] as $path) {
            $table .= self::row($path);
        }

        return $table;
    }

    private static function row(string $path): string
    {
        $lines = file($path, FILE_IGNORE_NEW_LINES) ?: [];
        [, $case, $count, $commit, $library] = explode(' ', $lines[0] ?? '') + array_fill(0, 5, '?');
        $used = [];
        $result = '途中で止まったか、実行中';
        foreach (array_slice($lines, 2) as $line) {
            $fields = explode("\t", $line);
            if (str_starts_with($line, '# ')) {
                $result = substr($line, 2);
            } elseif (count($fields) === count(self::COLUMNS)) { // 書いている途中の行は数えない
                $used[] = (int) $fields[3] + (int) $fields[4] + (int) $fields[5];
            }
        }
        $growth = Growth::of($used, (int) $count);
        // 短い実行では、上限に届かない遅い漏れがある。本番の 1,000 回目からの 9,000 回に直した値も見る
        $span = count($used) - Scenario::CYCLE - Growth::base((int) $count);
        $projected = $growth === null || $span < 500 ? '-' : intdiv($growth->lastKb * 9000, $span); // 短いと、揺れの方が大きい

        return '| ' . implode(' | ', [
            explode('-', basename($path))[0], $case, count($used) . " / {$count}",
            $growth->baseKb ?? '-', $growth->maxKb ?? '-', $growth->lastKb ?? '-', $projected,
            $result, $commit, $library,
        ]) . " |\n";
    }

    /**
     * どのビルドを測ったかが後で分かるように、バイナリの SHA-256 の始めを残す。
     */
    private static function library(): string
    {
        $hashes = '';
        foreach (['libphp_linux_sandbox.so', 'php-linux-worker', 'alpine.erofs'] as $name) {
            $hashes .= hash_file('sha256', dirname(__DIR__, 3) . "/lib/{$name}");
        }

        return substr(hash('sha256', $hashes), 0, 8);
    }
}
