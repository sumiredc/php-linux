<?php

declare(strict_types=1);

namespace PhpLinux\Internal;

use PhpLinux\Exception\CommandStartException;
use PhpLinux\Exception\EngineException;
use PhpLinux\Exception\FileException;
use PhpLinux\Exception\InvalidArgumentException;
use PhpLinux\Exception\OutputLimitException;
use PhpLinux\Exception\SandboxException;
use PhpLinux\Exception\SessionClosedException;
use PhpLinux\Exception\TimeoutException;
use PhpLinux\Result;

/**
 * `.so` の呼び出し 1 回の結果。
 *
 * @internal
 */
final readonly class Outcome
{
    private function __construct(
        public Status $status,
        public bool $sessionAlive,
        public int $durationMs = 0,
        public ?int $exitCode = null,
        public ?int $signal = null,
        public string $errorCode = '',
        public string $errorMessage = '',
        public string $stdout = '',
        public string $stderr = '',
    ) {}

    /**
     * @param string $meta `sandbox_result_meta` の JSON
     */
    public static function parse(string $meta, string $stdout, string $stderr): self
    {
        $fields = json_decode($meta, true);
        if (is_array($fields)) {
            $status = $fields['status'] ?? null;
            $status = is_string($status) ? Status::tryFrom($status) : null;
            $alive = $fields['session_alive'] ?? null;
            $duration = $fields['duration_ms'] ?? null;
            $exitCode = $fields['exit_code'] ?? null;
            $signal = $fields['signal'] ?? null;
            $error = $fields['error'] ?? ['code' => '', 'message' => ''];
            if (
                $status !== null && is_bool($alive) && is_int($duration)
                && ($exitCode === null || is_int($exitCode)) && ($signal === null || is_int($signal))
                && is_array($error)
                && is_string($code = $error['code'] ?? null) && is_string($message = $error['message'] ?? null)
            ) {
                return new self($status, $alive, $duration, $exitCode, $signal, $code, $message, $stdout, $stderr);
            }
        }

        return self::failure(Status::EngineError, '.so の結果を読めない。PHP のコードと .so は、同じ版を使う');
    }

    /**
     * `.so` を呼ぶ前に分かった失敗。
     */
    public static function failure(Status $status, string $message, bool $sessionAlive = false): self
    {
        return new self($status, $sessionAlive, errorCode: $status->value, errorMessage: $message);
    }

    /**
     * コマンドの結果。終了していなければ例外を投げる。
     */
    public function result(): Result
    {
        return match ($this->status) {
            Status::Exited, Status::Signaled => new Result(
                $this->stdout,
                $this->stderr,
                $this->exitCode,
                $this->signal,
                $this->durationMs,
            ),
            default => throw $this->exception(),
        };
    }

    /**
     * ファイル操作の結果。読み込みなら、その内容。成功していなければ例外を投げる。
     */
    public function content(): string
    {
        return $this->status === Status::Ok ? $this->stdout : throw $this->exception();
    }

    public function exception(?\Throwable $previous = null): SandboxException
    {
        return match ($this->status) {
            Status::StartFailed => new CommandStartException($this, $previous),
            Status::FileError => new FileException($this, $previous),
            Status::Timeout => new TimeoutException($this, $previous),
            Status::OutputLimit => new OutputLimitException($this, $previous),
            Status::SessionClosed => new SessionClosedException($this, $previous),
            Status::InvalidRequest => new InvalidArgumentException($this, $previous),
            Status::EngineError => new EngineException($this, $previous),
            // 成功は、その操作で返るはずのない場所でだけ、ここに来る
            Status::Ok, Status::Exited, Status::Signaled => self::failure(
                Status::EngineError,
                ".so が、この操作では返らないはずの {$this->status->value} を返した",
            )->exception($previous),
        };
    }
}
