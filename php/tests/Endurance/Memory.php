<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Endurance;

/**
 * 1 つのプロセスのメモリ (KiB) と、スレッドの数。
 */
final readonly class Memory
{
    private function __construct(
        public int $anon,
        public int $shmem,
        public int $file,
        public int $swap,
        public int $virtual,
        public int $threads,
    ) {}

    public static function of(int $pid): self
    {
        $status = (string) @file_get_contents("/proc/{$pid}/status");
        $value = static fn(string $name): int => preg_match("/^{$name}:\s+(\d+)/m", $status, $m) === 1
            ? (int) $m[1]
            : throw new \RuntimeException("PHP のプロセス {$pid} が終わっている");

        return new self($value('RssAnon'), $value('RssShmem'), $value('RssFile'), $value('VmSwap'), $value('VmSize'), $value('Threads'));
    }

    /**
     * 漏れの判定に使う量。ファイルの写しの漏れはここに出ないため、`$virtual` と合わせて見る。理由は README.md にある。
     */
    public function usedKb(): int
    {
        return $this->anon + $this->shmem + $this->swap;
    }
}
