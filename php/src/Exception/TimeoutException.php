<?php

declare(strict_types=1);

namespace PhpLinux\Exception;

use PhpLinux\Internal\FromOutcome;

/**
 * 期限を過ぎたため、VM を破棄した。`exec()` では、それまでの出力を持つ。
 */
final class TimeoutException extends \RuntimeException implements SandboxException
{
    use FromOutcome;
}
