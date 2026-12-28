<?php

declare(strict_types=1);

namespace PhpLinux;

use PhpLinux\Internal\Request;
use PhpLinux\Internal\Vm;

/**
 * 1 つの VM。`Sandbox::open()` で作る。
 *
 * 破棄すると VM も終了する。利用者やジョブの間で使い回さないよう、singleton や static 変数に入れない。
 */
final class Session
{
    /**
     * @internal `Sandbox::open()` を使う
     */
    public function __construct(private readonly Vm $vm) {}

    /**
     * 複製すると、1 つの VM の持ち主が 2 つになる。
     */
    public function __clone(): void
    {
        throw new \LogicException('Session は複製できない');
    }

    public function __serialize(): never
    {
        throw new \LogicException('Session は serialize できない');
    }

    /**
     * @param array<mixed> $data
     */
    public function __unserialize(array $data): never
    {
        throw new \LogicException('Session は unserialize できない');
    }

    /**
     * コマンドを実行し、終わるまで待つ。
     *
     * @param list<string> $command シェルは介さない
     * @param string $stdin バイト列
     * @param array<string, string> $env ホストの環境変数は引き継がない
     * @param int $timeoutMs まだ対応していない。既定値のままでも期限は働かず、変えると例外になる (#17)
     *
     * @throws Exception\SandboxException コマンドが終了しなかったとき。終了コードが 0 以外でも投げない
     */
    public function exec(
        array $command,
        #[\SensitiveParameter]
        string $stdin = '',
        #[\SensitiveParameter]
        array $env = [],
        string $cwd = '/work',
        string $user = 'user',
        int $timeoutMs = 5000,
        int $outputLimitBytes = 8388608,
    ): Result {
        return $this->vm->exec(
            static fn(): string => Request::exec($command, $env, $cwd, $user, $timeoutMs, $outputLimitBytes),
            $stdin,
        )->result();
    }

    /**
     * VM を破棄する。何度呼んでもよい。以後の操作は `SessionClosedException` になる。
     */
    public function close(): void
    {
        $this->vm->close();
    }
}
