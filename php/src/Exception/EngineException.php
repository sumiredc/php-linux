<?php

declare(strict_types=1);

namespace PhpLinux\Exception;

use PhpLinux\Internal\FromOutcome;

/**
 * エンジンの失敗。ゲストの異常終了や、`.so` を使えないときなど。
 */
final class EngineException extends \RuntimeException implements SandboxException
{
    use FromOutcome;
}
