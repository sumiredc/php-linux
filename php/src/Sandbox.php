<?php

declare(strict_types=1);

namespace PhpLinux;

use PhpLinux\Internal\Request;
use PhpLinux\Internal\Vm;

/**
 * 使い捨ての Linux VM を起動する。
 */
final class Sandbox
{
    private function __construct() {}

    /**
     * 新しい VM を起動する。
     *
     * @throws Exception\SandboxException
     */
    public static function open(?Config $config = null): Session
    {
        return new Session(Vm::open(static fn(): string => Request::open($config ?? new Config())));
    }

    /**
     * 新しい VM でコマンドを 1 回だけ実行し、VM を破棄する。失敗したときも破棄する。
     *
     * @param list<string> $command シェルは介さない
     * @param string $stdin バイト列
     * @param array<string, string> $env ホストの環境変数は引き継がない
     * @param int $timeoutMs まだ対応していない。既定値のままでも期限は働かず、変えると例外になる (#17)
     *
     * @throws Exception\SandboxException
     */
    public static function run(
        array $command,
        #[\SensitiveParameter]
        string $stdin = '',
        ?Config $config = null,
        #[\SensitiveParameter]
        array $env = [],
        int $timeoutMs = 5000,
    ): Result {
        $session = self::open($config);
        try {
            return $session->exec($command, stdin: $stdin, env: $env, timeoutMs: $timeoutMs);
        } finally {
            $session->close();
        }
    }
}
