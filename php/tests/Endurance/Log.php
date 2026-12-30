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

    private const array COLUMNS = ['iteration', 'scenario', 'ms', 'anon_kb', 'shmem_kb', 'swap_kb', 'file_kb', 'virtual_kb', 'fds', 'threads'];

    /** @var resource */
    private $file;

    public readonly string $path;

    private readonly string $sources;

    public function __construct(string $case, int $count, string $commit)
    {
        is_dir(self::DIRECTORY) || mkdir(self::DIRECTORY);
        $this->path = self::DIRECTORY . '/' . gmdate('Ymd\THis\Z') . "-{$case}.tsv";
        $file = fopen($this->path, 'xe'); // e がないと、測られる側の PHP も開いたままになる
        if ($file === false) {
            throw new \RuntimeException("{$this->path} を作れない");
        }
        $this->file = $file;
        $this->sources = self::sources();
        $this->write("# {$case} {$count} {$commit} {$this->sources}");
        $this->write(implode("\t", self::COLUMNS));
    }

    public function add(int $iteration, Scenario $scenario, int $ms, Memory $memory, int $fds): void
    {
        $this->write(implode("\t", [
            $iteration, $scenario->value, $ms,
            $memory->anon, $memory->shmem, $memory->swap, $memory->file, $memory->virtual, $fds, $memory->threads,
        ]));
    }

    /**
     * 途中で作り直されると、どの版の結果か分からなくなる。
     */
    public function assertSourcesUnchanged(): void
    {
        $now = self::sources();
        if ($now !== $this->sources) {
            throw new \RuntimeException("動かしている間に、lib/ か PHP のコードが変わった: {$this->sources} → {$now}");
        }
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
        $table = "| 開始 (UTC) | 場合 | 終わった回数 | メモリの基準 (KiB) | 増加の最大 | 最後の増加 | VmSize の基準 (KiB) | 増加の最大 | 最後の増加 | 1 万回に直した増加 | 結果 | commit | 版 |\n"
            . "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- | --- |\n";
        foreach (glob(self::DIRECTORY . '/*.tsv') ?: [] as $path) {
            $table .= self::row($path);
        }

        return $table;
    }

    private static function row(string $path): string
    {
        $lines = file($path, FILE_IGNORE_NEW_LINES) ?: [];
        [, $case, $count, $commit, $sources] = explode(' ', $lines[0] ?? '') + array_fill(0, 5, '?');
        $used = $virtual = [];
        $result = '途中で止まったか、実行中';
        foreach (array_slice($lines, 2) as $line) {
            $fields = explode("\t", $line);
            if (str_starts_with($line, '# ')) {
                $result = substr($line, 2);
                if ($result === '合格') {
                    $result .= ' (' . number_format((int) $count) . ' 回' . ((int) $count < 10_000 ? '。本番の 1 万回ではない' : '') . ')';
                }
            } elseif (count($fields) === count(self::COLUMNS)) { // 書いている途中の行は数えない
                $used[] = (int) $fields[3] + (int) $fields[4] + (int) $fields[5];
                $virtual[] = (int) $fields[7];
            }
        }
        $growth = Growth::of($used, (int) $count);
        $mapped = Growth::of($virtual, (int) $count);
        // 短い実行では、上限に届かない遅い漏れがある。本番の 1,000 回目からの 9,000 回に直した値も見る
        $span = count($used) - Scenario::CYCLE - Growth::base((int) $count);
        $projected = $growth === null || $mapped === null || $span < 500 ? '-' : intdiv(max($growth->lastKb, $mapped->lastKb) * 9000, $span); // 短いと、揺れの方が大きい

        return '| ' . implode(' | ', [
            explode('-', basename($path))[0], $case, count($used) . " / {$count}",
            $growth->baseKb ?? '-', $growth->maxKb ?? '-', $growth->lastKb ?? '-',
            $mapped->baseKb ?? '-', $mapped->maxKb ?? '-', $mapped->lastKb ?? '-', $projected,
            $result, $commit, $sources,
        ]) . " |\n";
    }

    /**
     * どの版を測ったかが後で分かるように、バイナリと PHP のコードの SHA-256 の始めを残す。
     */
    private static function sources(): string
    {
        $root = dirname(__DIR__, 3);
        $files = [...glob("{$root}/lib/*") ?: [], "{$root}/php/preload.php", "{$root}/php/tests/Fpm.php", ...glob(__DIR__ . '/*.php') ?: []];
        $src = new \RecursiveIteratorIterator(new \RecursiveDirectoryIterator(
            "{$root}/php/src",
            \FilesystemIterator::SKIP_DOTS | \FilesystemIterator::CURRENT_AS_PATHNAME,
        ));
        foreach ($src as $file) {
            assert(is_string($file));
            $files[] = $file;
        }
        sort($files);
        $hashes = '';
        foreach ($files as $file) {
            $hashes .= substr($file, strlen($root)) . hash_file('sha256', $file);
        }

        return substr(hash('sha256', $hashes), 0, 8);
    }
}
