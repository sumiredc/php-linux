<?php

declare(strict_types=1);

/**
 * `php/src` の全てのクラスを読み込む。`opcache.preload` に指定するか、アプリの preload から `require` する。
 *
 * FFI を使えるのは、`ffi.enable=preload` (既定値) では、preload したコードだけになる。
 *
 * ヘッダーは読み込まない。`opcache.preload_user` があると `FFI::load()` を使えないため、`ffi.preload` で指定する。
 */
(static function (): void {
    $src = __DIR__ . '/src';
    $autoload = static function (string $class) use ($src): void {
        if (str_starts_with($class, 'PhpLinux\\')) {
            $file = $src . '/' . str_replace('\\', '/', substr($class, strlen('PhpLinux\\'))) . '.php';
            if (is_file($file)) {
                require $file;
            }
        }
    };
    // 読み込む順番と、Composer などで先に読まれていたクラスは、PHP のオートロードに任せる
    spl_autoload_register($autoload);
    try {
        $files = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($src, FilesystemIterator::SKIP_DOTS));
        foreach ($files as $file) {
            assert($file instanceof SplFileInfo);
            if ($file->getExtension() !== 'php') {
                continue; // .DS_Store などで FPM の起動を止めない
            }
            $class = 'PhpLinux' . str_replace('/', '\\', substr($file->getPathname(), strlen($src), -strlen('.php')));
            if (!class_exists($class) && !interface_exists($class) && !trait_exists($class)) {
                throw new LogicException("{$file->getPathname()} に {$class} がない");
            }
        }
    } finally {
        spl_autoload_unregister($autoload);
    }
})();
