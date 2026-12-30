<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Endurance;

/**
 * 1 回の中身。半分は正常な使い方だけで、残りの半分は、それに続けて失敗や後始末の忘れを起こす。
 */
enum Scenario: string
{
    case Normal = 'normal';
    /** 終了コード、シグナル、起動の失敗、ファイルの失敗。VM は使い続ける */
    case Errors = 'errors';
    case Timeout = 'timeout';
    case OutputLimit = 'output-limit';
    case LargeOutput = 'large-output';
    /** 背景のプロセスを残し、close() を呼ばない */
    case Forgotten = 'forgotten';
    case OpenFails = 'open-fails';
    case IdleTimeout = 'idle-timeout';
    /** ワーカーが外から止められる */
    case Killed = 'killed';
    /** 閉じる前に例外で抜ける */
    case Thrown = 'thrown';
    /** ローカル変数の他からも参照されたまま終わる。FPM では static 変数と exit()、CLI では循環参照 */
    case Abandoned = 'abandoned';
    /** 結果を受け取る途中の致命的エラー。CLI はプロセスごと終わるため、正常な使い方だけにする */
    case MemoryLimit = 'memory-limit';

    /** この回数で全ての種類を 1 周する。正常な使い方は、他の種類と交互に入る */
    public const int CYCLE = 22;

    public static function at(int $iteration): self
    {
        $position = $iteration % self::CYCLE;

        return $position % 2 === 0 ? self::Normal : self::cases()[intdiv($position, 2) + 1];
    }

    /**
     * 応答がこの正規表現に合わなければ、その回は失敗。
     */
    public function expected(bool $fpm): string
    {
        return match (true) {
            $fpm && $this === self::Thrown => '/^ok.*Uncaught Exception: 途中の失敗/s',
            $fpm && $this === self::MemoryLimit => '/^ok.*Allowed memory size/s',
            default => '/^ok$/D',
        };
    }
}
