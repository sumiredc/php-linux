<?php

declare(strict_types=1);

namespace PhpLinux\Tests;

/**
 * 本物の PHP-FPM と、最小限の FastCGI クライアント。
 */
final class Fpm
{
    /** @var resource */
    private $process;

    /**
     * @param string $dir FPM の実行ユーザーも読み書きできるディレクトリ
     * @param array<string, string> $ini
     * @param array<string, string> $admin プール設定の `php_admin_value`
     */
    public function __construct(private readonly string $dir, array $ini, int $children, array $admin = [])
    {
        $pool = '';
        foreach ($admin as $name => $value) {
            $pool .= "php_admin_value[{$name}] = {$value}\n";
        }
        file_put_contents("{$dir}/fpm.conf", <<<INI
            [global]
            [www]
            user = www-data
            group = www-data
            listen = {$this->socket()}
            listen.mode = 0666
            pm = static
            pm.max_children = {$children}
            {$pool}
            INI);
        // イメージの php.ini (本番用の設定) に足す。Ubuntu では、実行ファイルの名前に版が付く
        $command = [getenv('SANDBOX_FPM') ?: 'php-fpm', '-F', '-O', '-y', "{$dir}/fpm.conf"];
        foreach ($ini as $name => $value) {
            array_push($command, '-d', "{$name}={$value}");
        }
        $log = fopen($this->log(), 'w');
        $process = $log === false ? false : proc_open($command, [1 => $log, 2 => $log], $pipes);
        if ($process === false) {
            throw new \RuntimeException('PHP-FPM を起動できない');
        }
        $this->process = $process;
        for ($i = 0; $i < 1000; $i++) {
            if (str_contains((string) file_get_contents($this->log()), 'ready to handle connections')) {
                return;
            }
            if (!proc_get_status($process)['running']) {
                break;
            }
            usleep(10_000);
        }
        $this->stop();
        throw new \RuntimeException('PHP-FPM が起動しない: ' . file_get_contents($this->log()));
    }

    public function stop(): void
    {
        proc_terminate($this->process);
        proc_close($this->process);
    }

    /**
     * FPM のプロセスが起動した、まだ残っているプロセス。
     *
     * @return list<int>
     */
    public function workers(): array
    {
        return array_merge(...array_map(self::children(...), $this->processes()));
    }

    /**
     * リクエストを処理するプロセスの RSS の合計。
     */
    public function rssKb(): int
    {
        return array_sum(array_map(static function (int $pid): int {
            $status = (string) file_get_contents("/proc/{$pid}/status");

            return preg_match('/^VmRSS:\s+(\d+) kB$/m', $status, $m) === 1 ? (int) $m[1] : 0;
        }, $this->processes()));
    }

    /**
     * @return list<int>
     */
    private function processes(): array
    {
        return self::children(proc_get_status($this->process)['pid']);
    }

    /**
     * リクエストを送り、応答を待たずに戻る。
     *
     * @return resource 応答は `response()` で受け取る
     */
    public function send(string $code, string $body = '')
    {
        $script = $this->dir . '/' . bin2hex(random_bytes(8)) . '.php';
        $autoload = var_export(ChildPhp::root() . '/vendor/autoload.php', true);
        file_put_contents($script, "<?php require {$autoload};\n{$code}");

        $params = '';
        foreach ([
            'SCRIPT_FILENAME' => $script,
            'REQUEST_METHOD' => 'POST',
            'CONTENT_TYPE' => 'application/octet-stream',
            'CONTENT_LENGTH' => (string) strlen($body),
        ] as $name => $value) {
            $params .= pack('NN', strlen($name) | 1 << 31, strlen($value) | 1 << 31) . $name . $value;
        }
        $request = self::record(1, pack('nCx5', 1, 0)) . self::record(4, $params) . self::record(4, '');
        foreach ($body === '' ? [] : str_split($body, 65535) as $chunk) {
            $request .= self::record(5, $chunk);
        }
        $request .= self::record(5, '');

        $connection = stream_socket_client("unix://{$this->socket()}");
        if ($connection === false || fwrite($connection, $request) !== strlen($request)) {
            throw new \RuntimeException('PHP-FPM に送れない');
        }
        stream_set_timeout($connection, 120);

        return $connection;
    }

    /**
     * 応答の本文。リクエストが終わるまで待ち、接続を閉じる。
     *
     * @param resource $connection
     */
    public function response($connection): string
    {
        $stdout = $stderr = '';
        do {
            $header = (string) stream_get_contents($connection, 8);
            $fields = strlen($header) === 8 ? unpack('Cversion/Ctype/nid/nlength/Cpadding', $header) : false;
            if ($fields === false) {
                throw new \RuntimeException('応答が途中で終わった: ' . $stdout . $stderr . file_get_contents($this->log()));
            }
            /** @var array{type: int, length: int, padding: int} $fields */
            $content = (string) stream_get_contents($connection, $fields['length']);
            stream_get_contents($connection, $fields['padding']);
            match ($fields['type']) {
                6 => $stdout .= $content,
                7 => $stderr .= $content,
                default => null,
            };
        } while ($fields['type'] !== 3);
        fclose($connection); // FPM のプロセスは、切断を待ってから次のリクエストを受ける

        return explode("\r\n\r\n", $stdout, 2)[1] ?? throw new \RuntimeException("応答を読めない: {$stdout}{$stderr}");
    }

    private static function record(int $type, string $content): string
    {
        return pack('CCnnCx', 1, $type, 1, strlen($content), 0) . $content;
    }

    /**
     * @return list<int>
     */
    private static function children(int $pid): array
    {
        $pids = trim((string) file_get_contents("/proc/{$pid}/task/{$pid}/children"));

        return $pids === '' ? [] : array_map(intval(...), explode(' ', $pids));
    }

    private function socket(): string
    {
        return "{$this->dir}/fpm.sock";
    }

    private function log(): string
    {
        return "{$this->dir}/fpm.log";
    }
}
