<?php

declare(strict_types=1);

namespace PhpLinux\Exception;

use PhpLinux\Internal\FromOutcome;

/**
 * 入力の誤り。fork した子プロセスから、親のセッションを使ったときも含む。
 */
final class InvalidArgumentException extends \InvalidArgumentException implements SandboxException
{
    use FromOutcome;
}
