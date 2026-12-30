<?php

declare(strict_types=1);

namespace PhpLinux\Tests;

/**
 * 本物の FrankenPHP。`/worker.php` は worker モードで動かし、`/classic.php` はリクエストごとにスクリプトを動かす。
 *
 * 他と重ならないように、TCP ではなく、`$dir` の中の Unix ソケットで受ける。
 */
final class FrankenPhp
{
    // pcntl は使わない
    public const int SIGKILL = 9;
    public const int SIGTERM = 15;

    /**
     * 渡されたコードを、関数の中で動かす。`Kept` は、リクエストの後も残る置き場所。
     */
    private const string WORKER = <<<'PHP'
        final class Kept
        {
            public static ?PhpLinux\Session $session = null;
            /** true にすると、このリクエストの後にスクリプトを終える */
            public static bool $stop = false;
            /** このスクリプトの起動ごとに違う値 */
            public static string $script;
        }
        Kept::$script = bin2hex(random_bytes(8));
        $handler = static function (): void {
            require __DIR__ . "/{$_GET['code']}.php";
        };
        do {
            $more = frankenphp_handle_request($handler);
        } while ($more && !Kept::$stop);
        PHP;

    private const string CLASSIC = <<<'PHP'
        final class Kept
        {
            public static ?PhpLinux\Session $session = null;
        }
        (static function (): void {
            require __DIR__ . "/{$_GET['code']}.php";
        })();
        PHP;

    private readonly string $dir;

    /** @var resource */
    private $process;

    private readonly int $pid;

    /** @var array{int, int}|null 終了コードと、止めたシグナル。PHP は、シグナルで終わった事を 1 度しか返さない */
    private ?array $ended = null;

    /**
     * @param array<string, string> $ini
     * @param int $threads `/worker.php` を動かすスレッドの数
     */
    public function __construct(array $ini, int $threads)
    {
        $this->dir = $dir = sys_get_temp_dir() . '/php-linux-frankenphp-' . bin2hex(random_bytes(8));
        mkdir($dir);
        $autoload = '<?php require ' . var_export(ChildPhp::root() . '/vendor/autoload.php', true) . ";\n";
        file_put_contents("{$dir}/worker.php", $autoload . self::WORKER);
        file_put_contents("{$dir}/classic.php", $autoload . self::CLASSIC);
        $directives = '';
        foreach ($ini as $name => $value) {
            $directives .= "php_ini {$name} \"{$value}\"\n";
        }
        file_put_contents("{$dir}/Caddyfile", <<<CADDY
            {
                admin unix/{$dir}/admin.sock
                auto_https off
                persist_config off
                frankenphp {
                    num_threads 1
                    worker {
                        file {$dir}/worker.php
                        num {$threads}
                    }
                    {$directives}
                }
            }
            http:// {
                bind unix/{$dir}/http.sock
                root {$dir}
                php_server
            }
            CADDY);
        $log = fopen($this->path('log'), 'w');
        $process = $log === false ? false : proc_open(
            ['frankenphp', 'run', '--config', "{$dir}/Caddyfile"],
            [1 => $log, 2 => $log],
            $pipes,
            env_vars: ['XDG_DATA_HOME' => $dir, 'XDG_CONFIG_HOME' => $dir] + getenv(),
        );
        if ($process === false) {
            $this->removeDirectory();
            throw new \RuntimeException('FrankenPHP を起動できない');
        }
        $this->process = $process;
        $this->pid = proc_get_status($process)['pid'];
        // ワーカーのスクリプトが全て始まってから、ソケットができる
        for ($i = 0; $i < 2000 && $this->isRunning(); $i++) {
            $connection = @stream_socket_client("unix://{$dir}/http.sock");
            if ($connection !== false) {
                fclose($connection);

                return;
            }
            usleep(10_000);
        }
        $log = $this->log();
        $this->stop();
        throw new \RuntimeException("FrankenPHP が起動しない: {$log}");
    }

    /**
     * まだ動いていれば SIGKILL で止め、残した物を消す。
     */
    public function stop(): void
    {
        $this->signal(self::SIGKILL);
        $this->wait();
        $this->removeDirectory();
    }

    /**
     * @phpstan-impure
     */
    public function isRunning(): bool
    {
        if ($this->ended === null) {
            $status = proc_get_status($this->process);
            $this->ended = $status['running'] ? null : [$status['exitcode'], $status['termsig']];
        }

        return $this->ended === null;
    }

    public function signal(int $signal): void
    {
        proc_terminate($this->process, $signal);
    }

    /**
     * 終わるまで待つ。
     *
     * @return array{int, int} 終了コード (シグナルで終わったら -1) と、止めたシグナル (なければ 0)
     */
    public function wait(int $limitMs = 60_000): array
    {
        for ($i = 0; $i < $limitMs / 10; $i++) {
            if (!$this->isRunning() && $this->ended !== null) {
                return $this->ended;
            }
            usleep(10_000);
        }
        throw new \RuntimeException("FrankenPHP が終わらない: {$this->log()}");
    }

    public function log(): string
    {
        return (string) file_get_contents($this->path('log'));
    }

    public function path(string $name): string
    {
        return "{$this->dir}/{$name}";
    }

    /**
     * FrankenPHP のプロセスが起動した、まだ回収していないプロセス。どのスレッドが起動した物も含む。
     *
     * @phpstan-impure
     * @return list<int>
     */
    public function workers(): array
    {
        $pids = '';
        foreach ((array) glob("/proc/{$this->pid}/task/*/children") as $file) {
            $pids .= @file_get_contents((string) $file); // 終わったばかりのスレッドは読めない
        }

        return array_map(intval(...), preg_split('/ /', $pids, flags: PREG_SPLIT_NO_EMPTY) ?: []);
    }

    /**
     * 全てのワーカーのスクリプトを始め直す。終わるまで待つ。
     */
    public function restartWorkers(): void
    {
        $response = self::read(self::post($this->path('admin.sock'), '/frankenphp/workers/restart', ''));
        if (!str_contains($response, 'restarted')) {
            throw new \RuntimeException("始め直せない: {$response}");
        }
    }

    /**
     * リクエストを送り、応答を待たずに戻る。
     *
     * @return resource 応答は `response()` で受け取る
     */
    public function send(string $code, string $body = '', string $script = 'worker')
    {
        $name = bin2hex(random_bytes(8));
        file_put_contents($this->path("{$name}.php"), "<?php\n{$code}");

        return self::post($this->path('http.sock'), "/{$script}.php?code={$name}", $body);
    }

    /**
     * 応答の本文。リクエストが終わるまで待つ。
     *
     * @param resource $connection
     */
    public function response($connection): string
    {
        $response = self::read($connection);

        return explode("\r\n\r\n", $response, 2)[1]
            ?? throw new \RuntimeException("応答を読めない: {$response}{$this->log()}");
    }

    public function request(string $code, string $body = '', string $script = 'worker'): string
    {
        return $this->response($this->send($code, $body, $script));
    }

    /**
     * HTTP/1.0 で送る。応答は分割されず、終わると切断される。
     *
     * @return resource
     */
    private static function post(string $socket, string $uri, string $body)
    {
        $request = "POST {$uri} HTTP/1.0\r\nHost: localhost\r\nContent-Type: application/octet-stream\r\n"
            . 'Content-Length: ' . strlen($body) . "\r\n\r\n{$body}";
        $connection = stream_socket_client("unix://{$socket}");
        if ($connection === false || fwrite($connection, $request) !== strlen($request)) {
            throw new \RuntimeException('FrankenPHP に送れない');
        }
        stream_set_timeout($connection, 120);

        return $connection;
    }

    /**
     * @param resource $connection
     */
    private static function read($connection): string
    {
        $response = (string) stream_get_contents($connection);
        if (stream_get_meta_data($connection)['timed_out']) {
            throw new \RuntimeException("応答が終わらない: {$response}");
        }
        fclose($connection);

        return $response;
    }

    private function removeDirectory(): void
    {
        $files = new \RecursiveIteratorIterator(
            new \RecursiveDirectoryIterator($this->dir, \FilesystemIterator::SKIP_DOTS | \FilesystemIterator::CURRENT_AS_PATHNAME),
            \RecursiveIteratorIterator::CHILD_FIRST,
        );
        foreach ($files as $file) {
            assert(is_string($file));
            is_dir($file) ? rmdir($file) : unlink($file);
        }
        rmdir($this->dir);
    }
}
