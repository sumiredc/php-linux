<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Endurance;

use PhpLinux\Config;
use PhpLinux\Exception\CommandStartException;
use PhpLinux\Exception\EngineException;
use PhpLinux\Exception\FileException;
use PhpLinux\Exception\InvalidArgumentException;
use PhpLinux\Exception\OutputLimitException;
use PhpLinux\Exception\SandboxException;
use PhpLinux\Exception\SessionClosedException;
use PhpLinux\Exception\TimeoutException;
use PhpLinux\Sandbox;
use PhpLinux\Session;

/**
 * 測られる側の PHP プロセスで動く、利用者のコード。
 */
final class App
{
    /** 混んだ PC でも、意図しない期限切れにしない */
    private const int LONG_MS = 60_000;

    /** 上限にも、PHP と glibc がまとめて返す大きさにも届く量 */
    private const int LARGE = 3_000_000;

    /** @phpstan-ignore property.onlyWritten (読まずに、リクエストの終わりまで持ち続ける) */
    private static ?Session $abandoned = null;

    /**
     * @param string $request `probe` か、`<何回目か> <jit なら 1>`
     */
    public static function handle(string $request): string
    {
        if ($request === 'probe') {
            return json_encode(self::fds(), JSON_THROW_ON_ERROR);
        }
        [$iteration, $jit] = explode(' ', $request);
        self::run((int) $iteration, $jit === '1');

        return 'ok';
    }

    /**
     * 開いている fd の数を、種類ごとに数える。他のユーザーからは読めないため、自分で調べる。
     *
     * @return array<string, int>
     */
    private static function fds(): array
    {
        $kinds = [];
        foreach (array_diff((array) scandir('/proc/self/fd'), ['.', '..']) as $fd) {
            // scandir() 自身の fd は、もう閉じている
            $target = @readlink("/proc/self/fd/{$fd}");
            if ($target !== false) {
                $kinds[] = (string) preg_replace('/\d+/', 'N', $target);
            }
        }
        $counts = array_count_values($kinds);
        ksort($counts);

        return $counts;
    }

    private static function run(int $iteration, bool $jit): void
    {
        $scenario = Scenario::at($iteration);
        $fpm = PHP_SAPI !== 'cli';
        if ($scenario === Scenario::OpenFails) {
            self::expect(InvalidArgumentException::class, static fn() => Sandbox::open(new Config(image: 'missing', jit: $jit)));
            self::expect(TimeoutException::class, static fn() => Sandbox::open(new Config(bootTimeoutMs: 1, jit: $jit)));
            self::spawnFails($jit);
        }
        if ($scenario === Scenario::IdleTimeout) {
            self::idle($jit);
        }

        $session = Sandbox::open(new Config(bootTimeoutMs: self::LONG_MS, ioTimeoutMs: self::LONG_MS, jit: $jit));
        self::use($session, $iteration);

        switch ($scenario) {
            case Scenario::Errors:
                self::errors($session);
                break;
            case Scenario::Timeout:
                $e = self::expect(TimeoutException::class, static fn() => $session->exec(['sleep', '1000'], timeoutMs: 100));
                self::check(!$e->isSessionAlive(), '期限の後も VM が残っている');
                self::expect(SessionClosedException::class, static fn() => $session->exec(['true']));
                break;
            case Scenario::OutputLimit:
                $session->writeFile('/work/large', str_repeat("\0", self::LARGE));
                $e = self::expect(OutputLimitException::class, static fn() => $session->exec(
                    ['cat', 'large'],
                    timeoutMs: self::LONG_MS,
                    outputLimitBytes: 1_000_000,
                ));
                self::check(strlen($e->getStdout()) === 1_000_000, '上限までの出力がない');
                break;
            case Scenario::LargeOutput:
                $data = str_repeat("\0\xff{$iteration}\n", intdiv(self::LARGE, 10));
                $session->writeFile('/work/large', $data);
                $result = $session->exec(['sh', '-c', 'cat; cat large >&2'], stdin: $data, timeoutMs: self::LONG_MS);
                self::check($result->stdout === $data && $result->stderr === $data, '大きな出力が違う');
                self::check($session->readFile('/work/large') === $data, '大きなファイルが違う');
                break;
            case Scenario::Forgotten:
                $session->exec(['sh', '-c', 'sleep 1000 & sleep 1000 &'], timeoutMs: self::LONG_MS);

                return;
            case Scenario::Killed:
                posix_kill((int) file_get_contents('/proc/thread-self/children'), 9); // SIGKILL。定数は pcntl がないと使えない
                self::expect(SandboxException::class, static fn() => $session->exec(['true']));
                break;
            case Scenario::Thrown:
                if ($fpm) {
                    self::flush();
                    throw new \Exception('途中の失敗');
                }
                try {
                    (static function (Session $argument): never {
                        throw new \Exception('途中の失敗');
                    })($session);
                } catch (\Exception) {
                    return;
                }
            case Scenario::Abandoned:
                if ($fpm) {
                    self::$abandoned = $session;
                    self::flush();
                    exit(1);
                }
                $cycle = new \stdClass();
                $cycle->self = $cycle;
                $cycle->session = $session;
                unset($cycle, $session);
                gc_collect_cycles();

                return;
            case Scenario::MemoryLimit:
                if ($fpm) {
                    $session->writeFile('/work/large', str_repeat("\0", self::LARGE));
                    self::flush();
                    ini_set('memory_limit', '4M');
                    $session->exec(['cat', 'large'], timeoutMs: self::LONG_MS);
                    throw new \LogicException('memory_limit を超えない');
                }
                break;
            default:
        }
        $session->close();
    }

    /**
     * 正常な使い方。
     */
    private static function use(Session $session, int $iteration): void
    {
        $data = random_bytes(10_000);
        $session->writeFile('/work/in/data', $data);
        $script = 'cat; i=0; while [ $i -lt 100 ]; do i=$((i + 1)); done; echo "$i $N" >&2; cp in/data out';
        $result = $session->exec(['sh', '-c', $script], stdin: $data, env: ['N' => (string) $iteration], timeoutMs: self::LONG_MS);
        self::check($result->stdout === $data && $result->stderr === "100 {$iteration}\n" && $result->exitCode === 0, '結果が違う');
        self::check($session->readFile('/work/out') === $data, 'ファイルが違う');
    }

    private static function errors(Session $session): void
    {
        self::check($session->exec(['sh', '-c', 'exit 3'], timeoutMs: self::LONG_MS)->exitCode === 3, '終了コードが違う');
        self::check($session->exec(['sh', '-c', 'kill -9 $$'], timeoutMs: self::LONG_MS)->signal === 9, 'シグナルが違う');
        self::expect(CommandStartException::class, static fn() => $session->exec(['no-such-command'], timeoutMs: self::LONG_MS));
        self::expect(FileException::class, static fn() => $session->readFile('/work/missing'));
        self::expect(FileException::class, static fn() => $session->readFile('/work/out', maxBytes: 1));
        self::expect(FileException::class, static fn() => $session->writeFile('/etc/passwd', 'a'));
        self::expect(InvalidArgumentException::class, static fn() => $session->exec([]));
        self::check($session->exec(['echo', 'ok'], timeoutMs: self::LONG_MS)->stdout === "ok\n", '失敗の後に使えない');
    }

    /**
     * fd の上限を 1 つずつ上げながら開く。ワーカーの起動の、いくつかの段階で失敗する。
     */
    private static function spawnFails(bool $jit): void
    {
        class_exists(EngineException::class); // 上限を下げると、ファイルを読めない
        $limits = posix_getrlimit() ?: throw new \RuntimeException('fd の上限が分からない');
        for ($free = 0; is_link("/proc/self/fd/{$free}"); $free++);
        $failures = '';
        for ($limit = $free + 1; $limit < $free + 20; $limit++) {
            $config = new Config(bootTimeoutMs: self::LONG_MS, jit: $jit);
            posix_setrlimit(POSIX_RLIMIT_NOFILE, $limit, self::rlimit($limits['hard openfiles']));
            try {
                Sandbox::open($config)->close();
                break;
            } catch (EngineException $e) {
                $failures .= $e->getMessage();
            } finally {
                posix_setrlimit(POSIX_RLIMIT_NOFILE, self::rlimit($limits['soft openfiles']), self::rlimit($limits['hard openfiles']));
            }
        }
        // イメージの fd でも失敗するかは、PHP が開いている fd の番号による
        self::check(
            str_contains($failures, 'pidfd を使えない') && str_contains($failures, '通信路を作れない') && $limit < $free + 20,
            "fd の上限での失敗が違う: {$failures}",
        );
    }

    private static function rlimit(int|string $value): int
    {
        return $value === 'unlimited' ? POSIX_RLIMIT_INFINITY : (int) $value;
    }

    private static function idle(bool $jit): void
    {
        $session = Sandbox::open(new Config(bootTimeoutMs: self::LONG_MS, idleTimeoutMs: 50, jit: $jit));
        for ($i = 0; $i < 50; $i++) {
            usleep(100_000);
            try {
                $session->exec(['true'], timeoutMs: self::LONG_MS);
            } catch (SessionClosedException $e) {
                self::check($e->getErrorCode() === 'idle_timeout', "idle_timeout でない: {$e->getErrorCode()}");
                $session->close();

                return;
            }
        }
        throw new \RuntimeException('idleTimeoutMs で終わらない');
    }

    /**
     * 致命的エラーは、まだ送っていない出力を捨てる。
     */
    private static function flush(): void
    {
        echo 'ok';
        while (ob_get_level() > 0) {
            ob_end_flush();
        }
        flush();
    }

    /**
     * @template T of SandboxException
     * @param class-string<T> $class
     * @param \Closure(): mixed $call
     * @return T
     */
    private static function expect(string $class, \Closure $call): SandboxException
    {
        try {
            $call();
        } catch (SandboxException $e) {
            return $e instanceof $class ? $e : throw $e;
        }
        throw new \RuntimeException("{$class} が投げられない");
    }

    private static function check(bool $ok, string $message): void
    {
        $ok || throw new \RuntimeException($message);
    }
}
