<?php

declare(strict_types=1);

namespace PhpLinux\Exception;

use PhpLinux\Internal\FromOutcome;

/**
 * 出力の上限を超えたため、VM を破棄した。上限までの出力を持つ。
 */
final class OutputLimitException extends \RuntimeException implements SandboxException
{
    use FromOutcome;
}
