<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Endurance;

/**
 * コンテナの中に残っている物。他に何も動いていないコンテナで使う。
 *
 * PHP の子だけでなく全てのプロセスを見る。親が先に終わると、残ったプロセスは PHP の子ではなくなるため。
 */
final class Container
{
    /** 一般ユーザーが書ける場所 */
    private const array DIRECTORIES = ['/tmp', '/var/tmp', '/dev/shm', '/run/lock'];

    /**
     * プロセス (回収を待つ物を含む)、ファイル、System V の共有メモリなど。
     *
     * @return list<string>
     */
    public static function contents(): array
    {
        return [...self::processes(), ...self::files(), ...self::ipc()];
    }

    /**
     * @return list<string>
     */
    private static function processes(): array
    {
        $processes = [];
        foreach ((array) glob('/proc/[0-9]*/stat') as $file) {
            // 一覧を作る間に終わった物は、残っていない
            $stat = (string) @file_get_contents((string) $file);
            if (preg_match('/^(\d+) \((.*)\) (.) (\d+) (?:\S+ ){17}(\d+) /s', $stat, $m) === 1) {
                // 番号は使い回されるため、起動した時刻も含める
                $processes[] = "プロセス {$m[1]} ({$m[2]}、親 {$m[4]}、開始 {$m[5]})" . ($m[3] === 'Z' ? ' ゾンビ' : '');
            }
        }

        return $processes;
    }

    /**
     * @return list<string>
     */
    private static function files(): array
    {
        $files = [];
        foreach (array_filter(self::DIRECTORIES, is_dir(...)) as $directory) {
            $iterator = new \RecursiveIteratorIterator(
                new \RecursiveDirectoryIterator($directory, \FilesystemIterator::SKIP_DOTS | \FilesystemIterator::CURRENT_AS_PATHNAME),
                \RecursiveIteratorIterator::SELF_FIRST,
                \RecursiveIteratorIterator::CATCH_GET_CHILD, // 読めないディレクトリは、それ自身だけを数える
            );
            foreach ($iterator as $file) {
                assert(is_string($file));
                $files[] = "ファイル {$file}";
            }
        }
        sort($files);

        return $files;
    }

    /**
     * @return list<string>
     */
    private static function ipc(): array
    {
        $items = [];
        foreach (['shm', 'sem', 'msg'] as $kind) {
            $lines = file("/proc/sysvipc/{$kind}", FILE_IGNORE_NEW_LINES) ?: [];
            foreach (array_slice($lines, 1) as $line) {
                // 始めの 2 つは、キーと番号
                $items[] = "IPC {$kind} " . implode(' ', array_slice((array) preg_split('/\s+/', trim($line)), 0, 2));
            }
        }

        return $items;
    }
}
