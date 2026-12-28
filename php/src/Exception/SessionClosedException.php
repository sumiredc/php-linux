<?php

declare(strict_types=1);

namespace PhpLinux\Exception;

use PhpLinux\Internal\FromOutcome;

/**
 * VM がもうない。`close()` した後の使用も含む。
 */
final class SessionClosedException extends \RuntimeException implements SandboxException
{
    use FromOutcome;
}
