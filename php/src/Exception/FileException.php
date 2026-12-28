<?php

declare(strict_types=1);

namespace PhpLinux\Exception;

use PhpLinux\Internal\FromOutcome;

/**
 * ファイル操作の失敗。種類は `getErrorCode()` で分かる。
 */
final class FileException extends \RuntimeException implements SandboxException
{
    use FromOutcome;
}
