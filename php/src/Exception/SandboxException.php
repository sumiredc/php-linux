<?php

declare(strict_types=1);

namespace PhpLinux\Exception;

/**
 * このライブラリが投げる例外。
 *
 * `getMessage()` も信頼できない値として扱う。ゲストが作った文字列や改行を含むことがある。
 */
interface SandboxException extends \Throwable
{
    /**
     * 失敗の種類。それ以上の分類がなければ `status` と同じ値 (例: `start_failed`、`worker_died`)。
     */
    public function getErrorCode(): string;

    /**
     * 失敗するまでの stdout。バイト列で、信頼できない値として扱う。
     */
    public function getStdout(): string;

    /**
     * 失敗するまでの stderr。バイト列で、信頼できない値として扱う。
     */
    public function getStderr(): string;

    /**
     * セッションをまだ使えるか。false でも `Session::close()` は呼んでよい。
     */
    public function isSessionAlive(): bool;

    public function getDurationMs(): int;
}
