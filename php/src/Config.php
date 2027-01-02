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
     * @param bool $jit ゲストの計算に JIT を使う。普通のプログラムでは、結果は変わらない。繰り返しの多い計算は数倍以上速くなるが、起動が
     *     遅くなり、メモリも多く使うため、短い処理を 1 回だけ動かすなら、使わない方が速い。
     *     実行できるメモリを確保できない環境では、`Sandbox::open()` が失敗する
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
