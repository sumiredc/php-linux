<?php

declare(strict_types=1);

namespace PhpLinux;

/**
 * `Sandbox::open()` の設定。値の範囲は `.so` が検査する。
 */
final readonly class Config
{
    /**
     * @param ?string $image イメージの登録名。null なら既定のイメージ
     * @param int $bootTimeoutMs `Sandbox::open()` の期限。1 から 86400000 (1 日)
     * @param int $sessionTimeoutMs まだ対応していない。既定値のままでも期限は働かず、変えると例外になる (#23)
     * @param int $idleTimeoutMs `$sessionTimeoutMs` と同じ
     * @param int $ioTimeoutMs `writeFile()` と `readFile()` 1 回の期限。1 から 86400000
     */
    public function __construct(
        public ?string $image = null,
        public int $memoryLimitMb = 128,
        public int $bootTimeoutMs = 5000,
        public int $sessionTimeoutMs = 600000,
        public int $idleTimeoutMs = 120000,
        public int $ioTimeoutMs = 5000,
        public bool $jit = false,
    ) {}
}
