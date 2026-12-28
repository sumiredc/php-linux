<?php

declare(strict_types=1);

namespace PhpLinux\Tests\Vm;

use PhpLinux\Tests\ChildPhp;

final class LoadingTest extends VmTestCase
{
    private const string EXEC = 'echo PhpLinux\Sandbox::open()->exec(["echo", "ok"], cwd: "/", user: "root")->stdout;';

    public function testPreloadedScopeIsUsed(): void
    {
        // lib/ のない写しでも動くのは、スコープから読んだとき
        $header = ChildPhp::root() . '/lib/php_linux_sandbox.ffi.h';
        $result = ChildPhp::run(self::EXEC, ChildPhp::copyPackage(), ['-d', "ffi.preload={$header}"]);
        self::assertSame([0, "ok\n"], $result);
    }

    public function testDifferentAbiIsRefused(): void
    {
        $root = ChildPhp::copyPackage();
        symlink(ChildPhp::root() . '/lib', "{$root}/lib");
        self::assertSame([0, "ok\n"], ChildPhp::run(self::EXEC, $root));

        $vm = "{$root}/php/src/Internal/Vm.php";
        $code = str_replace('ABI_VERSION = 1;', 'ABI_VERSION = 2;', (string) file_get_contents($vm), $count);
        self::assertSame(1, $count);
        file_put_contents($vm, $code);
        [, $stdout] = ChildPhp::run(self::EXEC, $root);
        self::assertStringContainsString('EngineException: .so を使えない: ABI の版が違う (PHP は 2、.so は 1)', $stdout);
    }

    public function testReadmeExampleWorks(): void
    {
        $readme = (string) file_get_contents(ChildPhp::root() . '/README.md');
        $example = preg_match('/^```php\n(.*?)^```$/ms', $readme, $m) === 1 ? $m[1] : self::fail('例がない');
        [$status, $stdout] = ChildPhp::run($example);
        self::assertSame(0, $status, $stdout);
        self::assertStringStartsWith('Linux ', $stdout);
    }
}
