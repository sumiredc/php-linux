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
     * ゲストの `user` として、ファイルを書く。あれば置き換え、親ディレクトリがなければ作る。
     *
     * 全てを書いてから置き換えるため、失敗したら元のファイルのまま残る。新しいファイルの権限は 644 で、
     * 置き換えるときは元の権限を引き継ぐ。
     *
     * @param string $path ファイルを指す絶対パス。UTF-8 で、4095 バイトまで
     * @param string $data バイト列
     *
     * @throws Exception\FileException 書けないとき。種類は `getErrorCode()` で分かり、`not_found` (パスの途中が
     *     ディレクトリでない)、`permission_denied`、`not_regular_file` (ディレクトリやシンボリックリンク)、
     *     `no_space` (空き容量、メモリ、プロセス数の不足) のどれか。セッションは使い続けられる
     * @throws Exception\SandboxException
     */
    public function writeFile(
        string $path,
        #[\SensitiveParameter]
        string $data,
    ): void {
        $this->vm->writeFile($path, $data)->content();
    }

    /**
     * ゲストの `user` として、ファイルを読む。シンボリックリンクは、指す先を読む。
     *
     * 内容は、ゲストが自由に作れる。信頼できない値として扱う。
     *
     * @param string $path ファイルを指す絶対パス。UTF-8 で、4095 バイトまで
     * @param int $maxBytes これより大きければ、途中までの内容は返さず、`too_large` にする。その 2 倍ほどの
     *     メモリを使うため、受け取れる量にする
     * @return string バイト列
     *
     * @throws Exception\FileException 読めないとき。種類は `getErrorCode()` で分かり、`not_found`、
     *     `permission_denied`、`not_regular_file` (ディレクトリや FIFO)、`too_large`、`no_space` (メモリかプロセス数の
     *     不足) のどれか。セッションは使い続けられる
     * @throws Exception\SandboxException
     */
    public function readFile(string $path, int $maxBytes = 8388608): string
    {
        return $this->vm->readFile($path, $maxBytes)->content();
    }

    /**
     * VM を破棄する。何度呼んでもよい。以後の操作は `SessionClosedException` になる。
     */
    public function close(): void
    {
        $this->vm->close();
    }
}
