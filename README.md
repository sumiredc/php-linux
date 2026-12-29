# php-linux

PHP から FFI で使う、Linux サンドボックスのエンジン。開発中。仕様は [PRD.md](PRD.md) を参照。

## 使い方

Linux 5.4 以上 (x86_64 / aarch64、glibc 2.34 以上)、PHP 8.3 以上と ffi 拡張が要る。

```sh
kernel/build.sh && images/fetch.sh && cargo build --release
./install.sh lib   # .so、ワーカー、基本イメージ、FFI 用ヘッダーを、このパッケージの lib/ に置く
```

```php
require 'vendor/autoload.php';

use PhpLinux\Config;
use PhpLinux\Exception\CommandStartException;
use PhpLinux\Sandbox;

$session = Sandbox::open(new Config(memoryLimitMb: 256));
try {
    $result = $session->exec(['uname', '-a']);         // 既定では、一般ユーザーの user が /work で動かす
    echo $result->stdout;            // バイト列
    echo $result->exitCode, "\n";    // 0 以外でも例外にはならない。シグナルで終わると null

    $result = $session->exec(['sh', '-c', 'cat; echo "$NAME"'], stdin: "a\0b\n", env: ['NAME' => 'x']);

    $session->exec(['no-such-command']);
} catch (CommandStartException $e) {
    echo $e->getMessage(), "\n";
} finally {
    $session->close();
}

// 1 回だけ使う場合の近道。実行後に VM を破棄する
echo Sandbox::run(['id'])->stdout;
```

例外は全て `PhpLinux\Exception\SandboxException` で、途中までの出力 (`getStdout()`、`getStderr()`)、種類 (`getErrorCode()`)、VM がまだ使えるか (`isSessionAlive()`) を持つ。

まだできないこと:

- **信頼できないコードの実行。** 時間の期限がなく、終わらないコマンドは待ち続ける。タスク数の上限も、まだない。
- `writeFile()` と `readFile()`。
- `Config` の `jit`、各 `*TimeoutMs` と、`exec()` の `timeoutMs`、`outputLimitBytes`。既定値から変えると `InvalidArgumentException` になる。既定値のままでも、期限は働かない。出力の上限は 8 MiB で働く。
- PHP-FPM での利用。

### イメージ

ゲストのルートは、`.so` と同じディレクトリの `php-linux-images.json` に登録した erofs イメージから選ぶ。

```json
{
  "default": "alpine",
  "images": {
    "alpine": "alpine.erofs",
    "python": "/srv/images/python.erofs"
  }
}
```

- `new Config(image: 'python')` のように登録名で選ぶ。省略すると `default` の名前を使う。パスと、登録していない名前は `InvalidArgumentException` になる。
- 相対パスは、設定ファイルのあるディレクトリから数える。登録名は、英小文字、数字、`.`、`_`、`-` だけの 64 文字までで、先頭は英小文字か数字にする。
- イメージと設定ファイルは、PHP の実行ユーザーが読めればよい。書き込めないようにしておく。使っているイメージは中身を書き換えず、別のファイルを作って `mv` で入れ替える。
- `install.sh` は、設定ファイルがなければ基本イメージだけを登録した物を作り、あれば変えない。基本イメージ (`alpine.erofs`) は毎回置き直す。

イメージの要件は [images/README.md](images/README.md) を参照。

### ライブラリの場所

ヘッダーは次の順で探す。環境変数や設定用の API はない。

1. preload されたスコープ (`FFI::scope()`)。`lib/` 以外に置くときは、`./install.sh <ディレクトリ>` で置き、`php.ini` の `ffi.preload` にヘッダー (`php_linux_sandbox.ffi.h`) の絶対パスを書く。
2. このパッケージの `lib/php_linux_sandbox.ffi.h` (`FFI::load()`)。CLI では設定がいらない。

ヘッダーには `.so` の絶対パスが入るため、ディレクトリを移したら `install.sh` を実行し直す。Composer がパッケージを更新すると `lib/` は消えるため、`vendor/` の下で使うときは 1 を勧める。

## 開発

```sh
ci/local.sh              # 軽量 CI と同じ検査を Docker の中で動かす
ci/php-docker.sh         # PHP の検査だけを動かす (VM は使わない)
kernel/build.sh          # カーネルを取得し、静的ライブラリにする (初回は数分かかる)
images/fetch.sh          # 基本イメージを取得する。ワーカーのテストで使う
ci/local.sh kernel       # カーネル CI と同じ検査 (ワーカーと、PHP から VM を動かすテストを含む) を Docker の中で動かす
ci/php-docker.sh --vm    # PHP から VM を動かすテストだけを動かす。先に ci/local.sh kernel で lib/ を作っておく

cargo run -p sandbox-headers   # .so の C ABI を変えたときに、crates/sandbox-ffi/include/ のヘッダーを作り直す

ci/php-docker.sh vendor/bin/pint php   # PHP の整形
ci/php-docker.sh composer update       # PHP の開発用パッケージの更新
```

カーネルのビルドの詳細は [kernel/README.md](kernel/README.md)、イメージは [images/README.md](images/README.md) を参照。

Rust の版は `rust-toolchain.toml` で固定している。PHP は対応する最も低い版 (8.3) で検査する。

`.so` とワーカーは Linux 5.4 以上で動く。`images/fetch.sh` と `cargo build --release` の後に `./install.sh <ディレクトリ>` を実行すると、`.so`、ワーカー、基本イメージ、イメージの設定、`.so` の絶対パスを埋め込んだ FFI 用ヘッダーを置く。PHP の FFI の制約により、置く場所のパスには、空白と `"` を除く、表示できる ASCII だけを使える。

`composer.json` は、Composer がこのリポジトリをそのままパッケージとして読めるように、ルートに置く (VCS リポジトリはルートの `composer.json` しか読まない)。`composer.lock` は開発と CI で使うツールの版を揃えるためのもので、利用側には影響しない。

CI は変更箇所に応じて必要なジョブだけを動かす。領域ごとの対象パスは `ci/areas/` に置く。必須チェックは `gate` だけにする。

### 「ワーカーがシグナル 31 で終了した」とき

ワーカーが、seccomp で許可していないシステムコールを呼んだ (SIGSYS)。ゲストに乗っ取られたのでなければ、使っている glibc が、一覧にない物を呼んでいる。`strace` で、最後に呼んだ物が分かる。`-s0` を付けると、ゲストのデータは記録されない。

```sh
strace -f -s0 -o trace.txt php app.php
grep -B5 'killed by SIGSYS' trace.txt
```

audit が有効なホストでは、カーネルのログ (`dmesg`) にも、`type=1326` の行に番号 (`syscall=`) が残る。一覧は `crates/sandbox-worker/src/worker/seccomp.rs` にある。

「seccomp を適用できない」という `engine_error` は、カーネルかコンテナの設定が seccomp を禁止していることを表す。Docker と Podman の既定の設定では使える。

## ライセンス

| 対象 | ライセンス |
| --- | --- |
| `.so` (`sandbox-ffi`)、`sandbox-proto`、`sandbox-headers`、JIT (`sandbox-jit`)、PHP パッケージ | [MIT](LICENSE-MIT) |
| ワーカー (`sandbox-worker`)。組み込むカーネルと、その変換後のコードを含む | [GPL-2.0-only](LICENSE-GPL-2.0) |

上の表には、これから追加するものも含む。crate ごとのライセンスは、それぞれの `Cargo.toml` の `license` に書く。
