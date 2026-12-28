<?php

declare(strict_types=1);

namespace PhpLinux\Internal;

/**
 * `SandboxException` の実装。
 *
 * @internal
 */
trait FromOutcome
{
    /**
     * @internal
     */
    public function __construct(private readonly Outcome $outcome, ?\Throwable $previous = null)
    {
        parent::__construct($outcome->errorMessage, 0, $previous);
    }

    public function getErrorCode(): string
    {
        return $this->outcome->errorCode;
    }

    public function getStdout(): string
    {
        return $this->outcome->stdout;
    }

    public function getStderr(): string
    {
        return $this->outcome->stderr;
    }

    public function isSessionAlive(): bool
    {
        return $this->outcome->sessionAlive;
    }

    public function getDurationMs(): int
    {
        return $this->outcome->durationMs;
    }
}
