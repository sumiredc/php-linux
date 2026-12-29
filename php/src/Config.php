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
     * @param int $sessionTimeoutMs セッション全体の期限。`Sandbox::open()` の始まりから数え、過ぎると VM は、
     *     コマンドの実行中でも終了する。1 から 86400000
     * @param int $idleTimeoutMs 最後の呼び出しが終わってから、次の呼び出しまでの期限。過ぎると VM は終了する。
     *     1 から 86400000
     * @param int $ioTimeoutMs `writeFile()` と `readFile()` 1 回の期限。1 から 86400000
     * @param bool $jit ゲストの計算に JIT を使う。まだ変換する命令がなく、速さは変わらない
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
