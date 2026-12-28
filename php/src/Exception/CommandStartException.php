<?php

declare(strict_types=1);

namespace PhpLinux\Exception;

use PhpLinux\Internal\FromOutcome;

/**
 * コマンドを開始できない。コマンドやユーザーがないときなど。
 */
final class CommandStartException extends \RuntimeException implements SandboxException
{
    use FromOutcome;
}
