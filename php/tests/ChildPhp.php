<?php

declare(strict_types=1);

namespace PhpLinux\Tests;

/**
 * 別の PHP プロセスでコードを動かす。
 */
final class ChildPhp
{
    private const string AUTOLOAD = <<<'PHP'
        spl_autoload_register(static function (string $class): void {
            require getcwd() . '/php/src/' . str_replace('\\', '/', substr($class, strlen('PhpLinux\\'))) . '.php';
        });

        PHP;

    /**
     * @param string $root パッケージのルート
     * @param list<string> $options php の引数
     * @return array{int, string} 終了コードと stdout。PHP のエラーも stdout に出る
     */
    public static function run(string $code, ?string $root = null, array $options = []): array
    {
        $command = [PHP_BINARY, '-d', 'display_errors=1', '-d', 'log_errors=0', ...$options, '-r', self::AUTOLOAD . $code];
        $process = proc_open($command, [1 => ['pipe', 'w']], $pipes, $root ?? self::root());
        if ($process === false) {
            throw new \RuntimeException('PHP を起動できない');
        }
        $stdout = (string) stream_get_contents($pipes[1]);

        return [proc_close($process), $stdout];
    }

    public static function root(): string
    {
        return dirname(__DIR__, 2);
    }

    /**
     * PHP のコードだけを写した、`lib/` のないパッケージを作る。
     */
    public static function copyPackage(): string
    {
        $root = sys_get_temp_dir() . '/php-linux-' . bin2hex(random_bytes(8));
        mkdir($root);
        $files = new \RecursiveIteratorIterator(new \RecursiveDirectoryIterator(
            self::root() . '/php/src',
            \FilesystemIterator::SKIP_DOTS | \FilesystemIterator::CURRENT_AS_PATHNAME,
        ));
        foreach ($files as $file) {
            assert(is_string($file));
            $copy = $root . substr($file, strlen(self::root()));
            is_dir(dirname($copy)) || mkdir(dirname($copy), recursive: true);
            copy($file, $copy);
        }

        return $root;
    }
}
