<?php

declare(strict_types=1);

namespace PhpLinux\Internal;

/**
 * `.so` が返す `status` (PRD §5.1)。
 *
 * @internal
 */
enum Status: string
{
    case Ok = 'ok';
    case Exited = 'exited';
    case Signaled = 'signaled';
    case StartFailed = 'start_failed';
    case FileError = 'file_error';
    case Timeout = 'timeout';
    case OutputLimit = 'output_limit';
    case SessionClosed = 'session_closed';
    case InvalidRequest = 'invalid_request';
    case EngineError = 'engine_error';
}
