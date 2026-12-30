<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Endurance;

use PhpLinux\Tests\ChildPhp;
use PhpLinux\Tests\Fpm;

/**
 * 測られる側の PHP プロセス 1 つ。最後まで同じプロセスを使う。
 */
final class Target
{
    private const string SCRIPT = __DIR__ . '/serve.php';

    /** `Fpm` と同じ */
    private const int TIMEOUT_S = 120;

    public readonly int $pid;
    private readonly ?Fpm $fpm;

    /** @var ?resource */
    private $cli = null;

    /** @var array<int, resource> */
    private array $pipes = [];

    public function __construct(bool $fpm)
    {
        if ($fpm) {
            $root = ChildPhp::root();
            $dir = sys_get_temp_dir() . '/php-linux-endurance-' . bin2hex(random_bytes(8));
            mkdir($dir);
            chmod($dir, 0777); // www-data も書く
            // README の「PHP-FPM」の設定。どの子が受けるかで結果を変えないように、子は 1 つにする
            $this->fpm = new Fpm($dir, [
                'ffi.preload' => "{$root}/lib/php_linux_sandbox.ffi.h",
                'opcache.preload' => "{$root}/php/preload.php",
                'opcache.preload_user' => 'www-data',
                'display_errors' => '1',
                'html_errors' => '0',
                'log_errors' => '0',
            ], 1);
            $this->pid = $this->fpm->processes()[0] ?? throw new \RuntimeException('PHP-FPM の子プロセスがない');

            return;
        }
        $this->fpm = null;
        $process = proc_open([PHP_BINARY, self::SCRIPT], [['pipe', 'r'], ['pipe', 'w']], $this->pipes);
        if ($process === false) {
            throw new \RuntimeException('PHP を起動できない');
        }
        $this->cli = $process;
        $this->pid = proc_get_status($process)['pid'];
    }

    public function request(string $request): string
    {
        if ($this->fpm !== null) {
            return $this->fpm->response($this->fpm->sendTo(self::SCRIPT, $request));
        }
        fwrite($this->pipes[0], "{$request}\n");
        $read = [$this->pipes[1]];
        $write = $except = null;
        if (stream_select($read, $write, $except, self::TIMEOUT_S) !== 1) {
            if ($this->cli !== null) {
                proc_terminate($this->cli, 9); // stop() が、終わるのを待ち続けないように
            }
            throw new \RuntimeException('PHP のプロセスが ' . self::TIMEOUT_S . ' 秒たっても応答しない');
        }
        $response = json_decode((string) fgets($this->pipes[1]));

        return is_string($response) ? $response : throw new \RuntimeException('PHP のプロセスが途中で終わった。理由は標準エラーにある');
    }

    public function stop(): void
    {
        $this->fpm?->stop();
        if ($this->cli !== null) {
            array_map(fclose(...), $this->pipes);
            proc_close($this->cli);
        }
    }
}
