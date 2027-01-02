# php-linux

PHP から FFI で使う、Linux サンドボックスのエンジン。使い捨ての Linux VM の中で、コマンドの実行とファイルの読み書きをする。KVM、root、常駐するデーモンは要らない。

最初の版は v0.1.0 ([変更履歴](CHANGELOG.md))。v0.x の間は、API が変わることがある。信頼できないコードに使う前に、[残る制約](#信頼できないコードを動かす前に)を読む。脆弱性の報告は [SECURITY.md](SECURITY.md)、仕様は [PRD.md](PRD.md) を参照。

## 始め方

ビルド済みのバイナリは配っていないため、使う PC でビルドする。

| 要る物 | 条件 |
| --- | --- |
| OS と CPU | Linux 5.4 以上、glibc 2.34 以上 (Ubuntu 22.04、Debian 12 など。Alpine は使えない)。x86_64 か aarch64 で、動かす PC と同じ CPU |
| PHP | 8.3 以上 (NTS / ZTS) と ffi 拡張。8.3〜8.6 でテストしている。OS の標準の PHP が古ければ、別に入れる |
| ビルドの道具 | Docker (カーネルのビルドだけで使い、動かすときは要らない)、Rust、C コンパイラー、git、curl、Composer |
| 時間と容量 | 4 CPU の PC で 5〜10 分、約 3 GB (x86_64 での測定。Docker のイメージと Rust を含む) |

次の手順は Ubuntu 24.04 の例で、x86_64 と aarch64 で同じ。

**1. 道具を入れる。** 既にある物は除く。公式の Docker を使っているなら `docker.io` と `docker-buildx` は入れない。

```sh
sudo apt-get update
sudo apt-get install -y build-essential curl git docker.io docker-buildx php-cli composer
sudo usermod -aG docker "$USER"   # sudo なしで Docker を使えるようにする。root と同じ権限になる
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
```

終わったら、ログインし直す (Docker のグループと、Rust のパスを反映するため)。

**2. ビルドする。** 取得する unkernel、wabt、基本イメージは、SHA-256 で確かめる。

```sh
git clone https://github.com/sumiredc/php-linux.git
cd php-linux
rustup toolchain install          # 版は rust-toolchain.toml で決まる
kernel/build.sh                   # カーネルを C に変換し、静的ライブラリにする。並列数は JOBS (既定 4)
images/fetch.sh                   # 基本イメージ (Alpine) を取得する
cargo build --release --locked
./install.sh lib                  # .so、ワーカー、基本イメージ、FFI 用ヘッダーを、このパッケージの lib/ に置く
```

リリースした版を使うには、`git clone` に `--branch <タグ>` を付ける。

**3. アプリから使う。** Packagist には登録していないため、`composer.json` にリポジトリを書く。`path` は、ビルドしたディレクトリへのシンボリックリンクを `vendor/` に作る。

```sh
mkdir ../my-app
cd ../my-app
composer init --no-interaction --name example/my-app
composer config repositories.php-linux path ../php-linux
composer require sumiredc/php-linux:@dev
```

次を `app.php` に保存する。

```php
<?php

require 'vendor/autoload.php';

use PhpLinux\Config;
use PhpLinux\Exception\CommandStartException;
use PhpLinux\Exception\FileException;
use PhpLinux\Exception\TimeoutException;
use PhpLinux\Sandbox;

$session = Sandbox::open(new Config(memoryLimitMb: 256));
try {
    $result = $session->exec(['uname', '-a']);         // 既定では、一般ユーザーの user が /work で動かす
    echo $result->stdout;            // バイト列
    echo $result->exitCode, "\n";    // 0 以外でも例外にはならない。シグナルで終わると null

    $result = $session->exec(['sh', '-c', 'cat; echo "$NAME"'], stdin: "a\0b\n", env: ['NAME' => 'x']);

    $session->writeFile('/work/in/data.bin', "a\0b");   // 親ディレクトリも作る。あれば置き換える
    $session->exec(['sh', '-c', 'wc -c <in/data.bin >report.txt']);
    echo $session->readFile('/work/report.txt', maxBytes: 1024);   // 超えると too_large。省略すると 8 MiB

    try {
        $session->readFile('/work/missing');
    } catch (FileException $e) {
        echo $e->getErrorCode(), "\n";   // not_found。セッションは使い続けられる
    }

    try {
        $session->exec(['no-such-command']);
    } catch (CommandStartException $e) {
        echo $e->getMessage(), "\n";
    }

    $session->exec(['sh', '-c', 'echo start; sleep 1000'], timeoutMs: 1000);
} catch (TimeoutException $e) {
    echo $e->getStdout();                // それまでの出力。VM は破棄済みで、使い続けるには開き直す
} finally {
    $session->close();
}

// 1 回だけ使う場合の近道。実行後に VM を破棄する
echo Sandbox::run(['id'])->stdout;
```

```sh
php app.php
```

### 別の場所に置く

GitHub から直接 `vendor/` に入れるときや、本番の環境に置くときは、`lib/` ではなく、`vendor/` の外に置く。Composer がパッケージを更新すると、`vendor/` の中の `lib/` は消えるため。

```sh
# ビルドしたリポジトリで。PHP の実行ユーザーが書き込めない場所に置く
sudo ./install.sh /srv/php-linux
# アプリで。ビルドした物と同じ版にする (タグなら :0.1.0 のように書く)
composer config repositories.php-linux vcs https://github.com/sumiredc/php-linux
composer require sumiredc/php-linux:dev-main
php -d ffi.preload=/srv/php-linux/php_linux_sandbox.ffi.h app.php
```

`ffi.preload` は、普通は `php.ini` に書く。詳しくは[ライブラリの場所](#ライブラリの場所)と [PHP-FPM](#php-fpm) を参照。

## 使い方

ファイルは、絶対パスの通常のファイルだけを、`user` の権限で読み書きする。書き込みは、全てを書き終えてから置き換えるため、失敗しても元のファイルが残る。`FileException` の `getErrorCode()` は `not_found`、`permission_denied`、`not_regular_file`、`no_space`、`too_large` のどれか。詳しい条件は [PRD.md](PRD.md) の §5.1 を参照。

### 期限、出力、プロセス数、メモリの上限

| 指定 | 既定値 | 範囲 | 超えたとき |
| --- | --- | --- | --- |
| `Config` の `bootTimeoutMs` (`open()`) | 5000 | 1〜86400000 | `TimeoutException` |
| `Config` の `ioTimeoutMs` (`writeFile()` と `readFile()` 1 回) | 5000 | 1〜86400000 | `TimeoutException` |
| `exec()` の `timeoutMs` | 5000 | 1〜86400000 | `TimeoutException` |
| `Config` の `sessionTimeoutMs` (`open()` の始まりから、セッション全体) | 600000 | 1〜86400000 | 呼び出し中なら `TimeoutException`、その後は `SessionClosedException` |
| `Config` の `idleTimeoutMs` (呼び出しが終わってから、次の呼び出しまで) | 120000 | 1〜86400000 | 次の呼び出しが `SessionClosedException` |
| `exec()` の `outputLimitBytes` (stdout と stderr の合計) | 8 MiB | 1〜1 GiB | `OutputLimitException` |

- 0 (無制限) は指定できない。範囲外は `InvalidArgumentException` になる。
- 超えると VM ごと破棄する。`exec()` の例外は、上限に収まる分の、それまでの出力を持つ。VM を残したいときは、ゲストの `timeout` コマンドで、内側に短い期限を付ける。
- 呼び出しの期限は、指定した値と、`sessionTimeoutMs` の残りの短い方になる。`getErrorCode()` は、前者で切れたら `timeout`、後者なら `session_timeout`。
- `SessionClosedException` の `getErrorCode()` で、VM がない理由が分かる。`idle_timeout`、`session_timeout`、`worker_died` (それ以外で終わった)、`session_closed` (`close()` した後) のどれか。
- 期限は実時間で数える。過ぎてから戻るまでは、普通は数十ミリ秒、最も長くて約 2 秒 (ワーカーの終了を待つ時間の上限)。
- 止まらない出力も、上限に達する前に期限が来れば `TimeoutException` になる。JIT のないゲストでは、`yes` が 8 MiB を書くのに 5 秒を超えることがある。
- 出力は `.so` から PHP の文字列に写すため、最大で `outputLimitBytes` の 2 倍ほどのメモリを使う。その半分は PHP の `memory_limit` に数えられる。

- プロセスとスレッドは、合わせて `memoryLimitMb` × 2 個、最大で 512 個まで (既定の 128 MB で 256 個)。うち 5 個は VM 自身が使う。超えると VM ごと破棄し、`EngineException` になる。コマンドが終わった後に背景のプロセスが超えた場合は、次の呼び出しが `SessionClosedException` になる。
- ゲストのメモリが尽きると、ゲストのカーネルが大きなプロセスを SIGKILL で止める。コマンド自体なら `signal` が 9 の結果になり、VM は使い続けられる。止めても空かなければ `EngineException` になる。止まるまでに数秒かかることがあり、先に期限が来れば `TimeoutException` になる。

例外は全て `PhpLinux\Exception\SandboxException` で、途中までの出力 (`getStdout()`、`getStderr()`)、種類 (`getErrorCode()`)、VM がまだ使えるか (`isSessionAlive()`) を持つ。

### 信頼できないコードを動かす前に

**安全を保証する物ではない。** 第三者の監査は受けていない。開発中の検査では、JIT の検証器の抜けや、乗っ取られた VM がメモリの上限を超える経路などが見つかり、直した。その後の、対象ごとに 24 時間のファジングと 1 万回の連続実行では、新しい欠陥は見つからなかったが、原因を特定できていない時間切れが 1 件ある。この長時間の検査は x86_64 だけで、aarch64 の実機では短い検査だけをしている (結果は [PRD.md](PRD.md) の §7「Phase 4」)。時間差の情報漏れ (Spectre など) は対象の外で、ホストのカーネルの欠陥は防げない。どの境界を何で確かめ、何が残るかは、PRD の §4「境界の一覧」にある。

使うなら、PHP ごと、メモリの上限を付けたコンテナなどの中で動かす。

- VM のプロセスを乗っ取られても、使えるメモリはその上限で止まる。ただし、届くと PHP も止められることがある。
- 同時に開く VM の数は、上限から PHP の分を引き、`memoryLimitMb` + 64 MB (JIT ありでは + 160 MB) で割った数までを目安にする。これは正常に動く VM の量で決めた値で、乗っ取られた VM は 1 つで大きく超えて使えるため (128 MB の設定で約 1 GiB)、守っても上限に届くことはある。

### VM の後始末

使い終わったら、`finally` で `close()` する。忘れても、次のどれかで VM は終わる。

1. `Session` への参照がなくなったとき。例外と `exit()` を含む。
2. PHP のリクエストの終わり。メモリ不足や `max_execution_time` などの致命的エラーでも、残っている VM を全て閉じる。自分の shutdown 関数では `Session` を使わない。ここで閉じた後かもしれず、途中で失敗すると残る (下記)。
3. PHP のプロセスの終わり。SIGKILL でも、VM は切断に気付いて終わる。
4. `idleTimeoutMs` と `sessionTimeoutMs`。PHP の状態に関わらず、VM のプロセスが自分で終わる。

3 と 4 は、VM のプロセスが自分で行う。ゲストが VM のプロセスまで乗っ取った場合は働かず、`sessionTimeoutMs` の約 60 秒後にカーネルが止めるまで残ることがある。

次の場合は 2 が動かないことがあり、1 が働かなければ 4 まで残る。`close()` を必ず呼び、`idleTimeoutMs` を短くする。

- **1 つの PHP のプロセスが、続けてリクエストやジョブを処理する環境** (Octane、Swoole、RoadRunner、キューのワーカー)。リクエストごとには動かない。
- **FrankenPHP の worker モード**。スクリプトが続けてリクエストを処理するため、リクエストごとには動かない。詳しくは [FrankenPHP](#frankenphp) を参照。
- **shutdown 関数かデストラクターが、致命的エラー、例外、`exit()` で終わったとき**。PHP が、残りの shutdown 関数やデストラクターを呼ばずに終わることがある。リクエストが正常に終わった後でも起きる。
- **終わらない再帰による `memory_limit` の超過**。古い PHP (8.3.14 で確認) は、shutdown 関数を呼ぶメモリも使い切る。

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
- イメージと設定ファイルは、PHP の実行ユーザーが読めればよい。改ざんは検出しないため、`.so`、`php-linux-worker`、FFI のヘッダー、置いたディレクトリ (`lib/` など) も含めて、PHP の実行ユーザーが書き込めないようにしておく。使っているイメージは中身を書き換えず、別のファイルを作って `mv` で入れ替える。
- `install.sh` は、設定ファイルがなければ基本イメージだけを登録した物を作り、あれば変えない。基本イメージ (`alpine.erofs`) は毎回置き直す。

Python 入りのイメージは `images/build-python.sh` で作る。作り方と、イメージの要件は [images/README.md](images/README.md) を参照。

[JIT](#jit) は既定で無効なため、ゲストの計算はネイティブより大幅に遅い。手元の測定では、JIT なしで Python の整数計算が約 74 倍、起動が約 28 倍 (約 0.4 秒) で、2,000 行の CSV を集計するスクリプトに 2〜3 秒かかる (PC が混んでいると、その 2 倍近く)。`exec()` の `timeoutMs` の既定値 (5 秒) では足りないことがあるため、Python を動かすときは、まず `timeoutMs: 30000` ほどに延ばし、実際のスクリプトを測って、その 2 倍以上を残す (過ぎると VM ごと破棄される)。PHP-FPM では、`request_terminate_timeout` も合わせて延ばす。測定の条件と結果は [PRD.md](PRD.md) の §3 を参照。

### JIT

`new Config(jit: true)` で、ゲストの計算を速くできる。普通のプログラムでは、結果は変わらない (例外は [PRD.md](PRD.md) の §5.4「フラッシュせずに書き換えたコード」)。v0.1.0 では既定で無効にしている。x86_64 での長時間の検査は終えたが、攻撃されうる範囲が広がることなどを考えて決めた (理由は [PRD.md](PRD.md) の §5.4、検査の結果は §7 の Phase 4)。

- **有効にする目安**: 計算が多い (JIT なしで数秒以上かかる) とき、または 1 つの VM で Python を何度も起動するとき。VM を開いて短い処理を 1 回だけ動かすなら、JIT なしの方が速い。他にも遅くなる処理があるため、実際のスクリプトで両方を測って決める。
- **実行できるメモリを確保できない環境では、`Sandbox::open()` が失敗する。** JIT なしに切り替えて続けることはしない。
- メモリは、1 つの VM で 50〜70 MiB ほど多く使う (x86_64)。

JIT なしと比べた測定値:

| | x86_64 | aarch64 (GitHub のランナー) |
| --- | --- | --- |
| `sha256sum` | 約 10 倍速い | 約 15 倍速い |
| シェルのループ | 約 10 倍速い | 約 8 倍速い |
| Python の整数計算と小数計算 | 5〜6 倍速い | 約 6 倍速い |
| Python の起動 (2 回目以降) | 約 3 倍速い | 約 2.4 倍速い |
| Python の起動 (1 回目) | 約 0.1 秒遅い | 約 0.1 秒遅い |
| `Sandbox::open()` | 約 0.2 秒遅い | 約 0.15 秒遅い |

### PHP-FPM

`ffi.enable` の既定値 `preload` では、FPM で FFI を使えるのは、preload したコードだけになる。`ffi.enable` は変えず、次を設定する。

```ini
; php.ini か conf.d/*.ini。プール設定の php_admin_value では効かない
opcache.enable=1
opcache.preload=/srv/app/vendor/sumiredc/php-linux/php/preload.php
opcache.preload_user=www-data                       ; FPM を root で起動するなら必須
ffi.preload=/srv/php-linux/php_linux_sandbox.ffi.h  ; install.sh で置いたヘッダー
```

- **アプリに preload があるとき** (Symfony など): `opcache.preload` は 1 つしか指定できないため、アプリの preload の中で `require '/srv/app/vendor/sumiredc/php-linux/php/preload.php';` とする。Composer のオートローダーと一緒に使え、先に一部のクラスが読み込まれていてもよい。
- `opcache.preload` は PHP のクラス、`ffi.preload` は `.so` を読み込む。`opcache.preload_user` があると preload の中で `FFI::load()` を使えないため、分けている。
- `ffi.enable=true` は、全てのスクリプトに FFI を開放するため勧めない。`preload` も誤用を減らすための制限で、同じ FPM で動く信頼できない PHP コードを防ぐ境界ではない (リフレクションで、このライブラリの FFI に届く)。
- `EngineException` の `FFI API is restricted by "ffi.enable"` は、クラスが preload されていないことを示す。
- パッケージを更新したときと `install.sh` で置き直したときは、すぐに FPM を reload する。それまでは古いコードと `.so` が残るが、ワーカーは新しい物が起動するため、版が違うと `open()` が失敗する。
- CLI は FFI の制限を受けず、同じ `php.ini` のままで動く。

**権限。** FPM の実行ユーザーが、`install.sh` で置いたディレクトリの全てのファイルと、登録したイメージを読め、`php-linux-worker` を実行できるようにする。書き込みは許さない。`opcache.preload_user` は、パッケージの `php/` も読めるようにする。

**VM の数。** 1 つの `open()` が 1 つの VM になり、リクエストの間では共有しない。`Session` は、リクエストが終わると閉じる。singleton や static 変数には入れない。Octane や Swoole のようにプロセスが続く環境やキューのワーカーでは、別の利用者やジョブに VM が渡る。clone と serialize、fork した子プロセスからの使用は例外になる。

**メモリ。** VM 1 つで、起動した直後は約 40 MB、最大で `memoryLimitMb` + 約 20 MB を使う (x86_64 での実測。64〜2048 MB で、メモリを使い切り、プロセスを上限の近くまで増やしたとき)。PHP の `memory_limit` には数えられない。1 リクエストで 1 つを開くなら、`pm.max_children` × (`memoryLimitMb` + 20 MB) を、PHP 自身の分とは別に見込む。既定の 128 MB で 10 プロセスなら、約 1.5 GB。

JIT ありでは、20 MB の代わりに、設計上の上限の 160 MB で見込む (同じ条件で約 2.9 GB)。実測では、JIT なしより 50〜70 MiB ほど多かった (x86_64。[PRD.md](PRD.md) の §5.4)。

**期限。** 呼び出しの間、FPM のプロセスは塞がる。

| 設定 | VM を待つ時間 | 過ぎたとき |
| --- | --- | --- |
| `max_execution_time` | 数えない。呼び出しの間は止める (下記) | 致命的エラー |
| `request_terminate_timeout` | 数える (実時間) | FPM がプロセスを止める。VM も終わるが、例外は受け取れない |

`request_terminate_timeout` は、1 リクエストの `bootTimeoutMs`、`timeoutMs`、`ioTimeoutMs` の合計に数秒を足した値より長くする。Web サーバーの期限 (nginx の `fastcgi_read_timeout` など) も同じ。利用者が接続を切っても、実行中のコマンドは終わるか期限が来るまで続く。

`max_execution_time` は、VM を呼ぶ間だけ `set_time_limit(0)` で止め、終わったら元の値に戻す。

- **戻すたびに、始めから数え直す。** 上限が 30 秒なら、最後の呼び出しから 30 秒になる。全体の時間は `request_terminate_timeout` や、呼び出しごとの `timeoutMs` で制限する。
- **止められない環境がある。** `disable_functions` に `set_time_limit` か `ini_get` があるときと、プール設定の `php_admin_value[max_execution_time]` で固定したとき。そのまま呼ぶため、途中で過ぎることがある。過ぎると、VM は閉じるが、受け取る前の出力のメモリ (最大で `outputLimitBytes` ほど) はプロセスが終わるまで残る。PHP 8.5 以上では、PHP のプロセスごと SIGSEGV で落ちる。
  - PHP 8.5 以上で止められないときは、`php.ini` に `fatal_error_backtraces=0` を書く。落ちずに、普通の致命的エラーになる。
  - NTS (多くの PHP-FPM) は CPU 時間だけを数えるため、VM を待つ時間は入らず、過ぎることは少ない。
  - ZTS (FrankenPHP など) は実時間で数えるため、過ぎやすい。止められるようにするか、`max_execution_time` を、1 リクエストの呼び出しの期限の合計より長くする。
  - PHP の作りは `php -i | grep 'Thread Safety'` で分かる (`enabled` なら ZTS)。公式の Docker イメージは、PHP 8.6 では `8.6-cli` と `8.6-fpm` も ZTS で、NTS は `8.6-nts`。
- **出力を受け取る途中で `memory_limit` を超えると、戻らない。** 残りの shutdown 関数には制限がかからないため、FPM では `request_terminate_timeout` を設定する。

### FrankenPHP

FrankenPHP 1.14.3 (PHP 8.3.38 と 8.6.1) の worker モードで、複数のスレッドから別々のセッションを同時に使えることを確かめている。1 つのプロセスのスレッドの間でも、VM は `open()` ごとに分かれる。

```ini
; php.ini か conf.d/*.ini
opcache.enable=1
opcache.preload=/srv/app/vendor/sumiredc/php-linux/php/preload.php
opcache.preload_user=www-data  ; FrankenPHP を root で起動するなら必須 (公式の Docker イメージの既定)
fatal_error_backtraces=0       ; PHP 8.5 以上で、プロセスごと落ちるのを防ぐ (下記)
```

- **`.so` は、パッケージの `lib/` に置く** (`./install.sh lib`)。`ffi.preload` で読み込んだヘッダーは、リクエストを処理するスレッドからは見えない。`lib/` のヘッダーを、preload したクラスが読む。別の場所に置くときは、`lib` をそこへのシンボリックリンクにする。Composer がパッケージを更新したら、作り直す。
- `opcache.preload` は PHP-FPM と同じ。`ffi.enable` も変えない。

**VM の後始末。** worker モードでは、次のようになる。

| 起きたこと | リクエストの終わりに参照がなくなる `Session` | static 変数、グローバル変数、登録した shutdown 関数や例外ハンドラーなどに残した `Session` |
| --- | --- | --- |
| リクエストの正常な終わり、捕まえていない例外 (`TypeError` などの `Error` と、`eval` の構文エラーを含む) | 閉じる | **残る** |
| `exit()`、`memory_limit`、`max_execution_time`、その他の致命的エラー | 閉じる | 閉じる |
| ワーカーのスクリプトの終わり、管理 API などによる始め直し、FrankenPHP の終了 (SIGKILL を含む) | 閉じる | 閉じる |

- **必ず `finally` で `close()` する。`register_shutdown_function` で `close()` しない。** PHP-FPM ではリクエストの終わりに動くが、worker モードではスクリプトが終わるまで動かない。登録した関数が `Session` を持ち続けるため、正常に終わるリクエストのたびに、VM が 1 つずつ増える。
- 循環参照の中にある `Session` (自分を参照するオブジェクトや、`$this` を使うクロージャをプロパティに持つオブジェクトが持つ物) は、リクエストが終わっても、PHP の GC が動くまで残る。これも `finally` の `close()` で防ぐ。
- **static 変数やグローバル変数に残した VM は、同じスレッドの次のリクエストから使える。** 別の利用者に渡るため、`Session` は static 変数、singleton、アプリのコンテナに入れない。
- 残った VM は、`idleTimeoutMs` (既定で 2 分) か `sessionTimeoutMs` (既定で 10 分) で終わる。他のリクエストを受けていても延びない。メモリは空くが、終わったプロセスは、その `Session` を次に使うか手放すまで、ゾンビとして残る。
- worker モードでなければ、PHP-FPM と同じく、リクエストごとに全て閉じる。

**期限。** `max_execution_time` は実時間で数える。VM を呼ぶ間は、そのスレッドの分だけ止める。止められない環境は、PHP-FPM の「期限」と同じ。

**始め直しと終了。** 管理 API やファイルの監視 (`watch`) でワーカーを始め直すとき、FrankenPHP は、動いているリクエストを 6 秒だけ待ち、過ぎると PHP の時間切れとして止める。これは `set_time_limit(0)` では防げず、VM を呼んでいる途中なら、結果を受け取れずに `Maximum execution time` の致命的エラーになる。PHP 8.5 以上では、`fatal_error_backtraces=0` がないと、FrankenPHP のプロセスごと SIGSEGV で落ちる。SIGTERM で終了するときは、リクエストが終わるまで待つ (Caddy の `grace_period` を設定していないとき)。

**VM の数。** リクエストごとに 1 つを開き、必ず `close()` するなら、最大でスレッドの数だけ動く。閉じずに残した物は、期限で終わるまでこれに加わり、上限はない。メモリは PHP-FPM と同じように見込む。

### ライブラリの場所

ヘッダーは次の順で探す。環境変数や設定用の API はない。

1. preload されたスコープ (`FFI::scope()`)。`lib/` 以外に置くときは、`./install.sh <ディレクトリ>` で置き、`php.ini` の `ffi.preload` にヘッダー (`php_linux_sandbox.ffi.h`) の絶対パスを書く。PHP-FPM では、`lib/` に置くときも指定する。FrankenPHP では使えない (上記)。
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
ci/php-docker.sh --php 8.6-zts   # PHP の版 (8.3〜8.6) と nts / zts を選んで動かす。lib/ は上と同じ
ci/php-docker.sh --frankenphp 8.6   # FrankenPHP (PHP 8.3 か 8.6) の worker モードのテストを動かす。lib/ は上と同じ
bench/run.sh             # Python 入りのイメージで、速度を JIT なし、JIT あり、ネイティブで比べる (PR ごとの CI では動かさない)
bench/run.sh kw-run      # 実行時間のうち、JIT が速くできる部分の割合を測る
gh workflow run bench.yml   # 上の 2 つを、GitHub の aarch64 のランナーで動かす
ci/fuzz.sh request_frames 60   # ファジングを 60 秒動かす。対象は ci/fuzz.sh list、結果は ci/fuzz.sh status
ci/memory.sh             # .so のメモリ検査 (AddressSanitizer と Valgrind)
ci/readme.sh             # 「始め方」を、何もない Ubuntu の中で、書いてあるとおりに動かす (特権付きのコンテナを使う)
ci/endurance.sh 1000     # 1 つの PHP プロセスで VM を使い続け、プロセス、fd、メモリ、ファイルが残らないことを確かめる
gh workflow run heavy.yml   # 時間のかかる検査を GitHub で動かす。週 1 回、自動でも動く

cargo run -p sandbox-headers   # .so の C ABI を変えたときに、crates/sandbox-ffi/include/ のヘッダーを作り直す

ci/php-docker.sh vendor/bin/pint php   # PHP の整形
ci/php-docker.sh composer update       # PHP の開発用パッケージの更新
```

カーネルのビルドの詳細は [kernel/README.md](kernel/README.md)、イメージは [images/README.md](images/README.md)、ファジングは [fuzz/README.md](fuzz/README.md)、連続実行の検査は [php/tests/Endurance/README.md](php/tests/Endurance/README.md)、メモリ検査は [ci/memory/README.md](ci/memory/README.md) を参照。

Rust の版は `rust-toolchain.toml` で固定している。PR ごとの CI では、PHP は対応する最も低い版 (8.3) で検査する。8.3〜8.6 の NTS と ZTS、8.5 (NTS) と 8.6 (ZTS) の PHP-FPM は、`heavy.yml` の `php` で検査する。版とイメージは `ci/php-versions.Dockerfile` に置く。FrankenPHP は `heavy.yml` の `frankenphp` で検査し、イメージは `ci/frankenphp.Dockerfile` に置く。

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

crate ごとのライセンスは、それぞれの `Cargo.toml` の `license` に書く。移植元の著作権表示、ビルドで取得する物とリンクする物、**ビルドした物を再配布するときに要る事**は [THIRD-PARTY.md](THIRD-PARTY.md) にまとめる。
