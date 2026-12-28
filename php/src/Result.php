<?php

declare(strict_types=1);

namespace PhpLinux;

/**
 * コマンドの実行結果。`exitCode` が 0 以外でも、コマンドが終了していれば結果として返る。
 */
final readonly class Result
{
    /**
     * @param string $stdout バイト列。UTF-8 とは限らない
     * @param string $stderr バイト列。UTF-8 とは限らない
     * @param ?int $exitCode シグナルで終了したときは null
     * @param ?int $signal 終了させたシグナルの番号。通常の終了では null
     */
    public function __construct(
        public string $stdout,
        public string $stderr,
        public ?int $exitCode,
        public ?int $signal,
        public int $durationMs,
    ) {}
}
