<?php

declare(strict_types=1);

namespace PhpLinux\Tests;

use PHPUnit\Framework\TestCase;

/**
 * `.so` を使えないときの例外。読み込めたときの動作は `Vm\LoadingTest` で確かめる。
 */
final class LoadingTest extends TestCase
{
    private string $root;

    protected function setUp(): void
    {
        $this->root = ChildPhp::copyPackage();
    }

    /**
     * @param list<string> $options
     */
    private function assertUnusable(string $expected, array $options = []): void
    {
        $code = 'try { PhpLinux\Sandbox::open(); } catch (PhpLinux\Exception\EngineException $e) {
            echo $e->getErrorCode(), " ", $e->getMessage(); }';
        [$status, $stdout] = ChildPhp::run($code, $this->root, $options);
        self::assertSame(0, $status, $stdout);
        self::assertStringStartsWith('engine_error .so を使えない', $stdout);
        self::assertStringContainsString($expected, $stdout);
    }

    private function writeHeader(string $content): void
    {
        mkdir("{$this->root}/lib");
        file_put_contents("{$this->root}/lib/php_linux_sandbox.ffi.h", $content);
    }

    public function testMissingHeader(): void
    {
        $this->assertUnusable("{$this->root}/lib/php_linux_sandbox.ffi.h もない");
    }

    public function testMissingLibrary(): void
    {
        $this->writeHeader("#define FFI_LIB \"{$this->root}/lib/no.so\"\nint f(void);\n");
        $this->assertUnusable("{$this->root}/lib/no.so");
    }

    public function testBrokenHeader(): void
    {
        $this->writeHeader('int f(');
        $this->assertUnusable('php_linux_sandbox.ffi.h を読み込めない');
    }

    public function testHeaderOfAnotherLibrary(): void
    {
        $this->writeHeader('int getpid(void);');
        $this->assertUnusable('ABI の版が分からない');
    }

    public function testDisabledFfi(): void
    {
        $this->writeHeader('');
        $this->assertUnusable('ffi.enable', ['-d', 'ffi.enable=0']);
    }

    public function testMissingExtension(): void
    {
        // CI の PHP では、ffi は php.ini で読み込む拡張になっている
        $this->assertUnusable('ffi 拡張がない', ['-n']);
    }
}
