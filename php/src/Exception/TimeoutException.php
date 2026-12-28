<?php

declare(strict_types=1);

namespace PhpLinux\Exception;

use PhpLinux\Internal\FromOutcome;

/**
 * 期限を超えたため、VM を破棄した。
 */
final class TimeoutException extends \RuntimeException implements SandboxException
{
    use FromOutcome;
}
