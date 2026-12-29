# イメージ

ゲストのルートにする erofs イメージ。

```sh
images/fetch.sh   # 基本イメージ (unkernel の Alpine、約 4 MB) を images/out/alpine.erofs に取得する
```

`install.sh` が、取得した基本イメージを `.so` の隣に写し、`alpine` という名前で登録する。他のイメージの登録は [README](../README.md#イメージ) を参照。

## Python 入りのイメージ

```sh
images/build-python.sh   # images/out/python.erofs (約 22 MB) を作る。Docker が要り、1〜2 分かかる
./install.sh lib         # cargo build --release の後に。macOS では代わりに ci/local.sh kernel を使う (lib/ まで作る)
cp images/python/php-linux-images.json lib/   # alpine と python を登録する。既にある設定は置き換わる
bench/run.sh check       # PRD のコード例を、このイメージで動かす
```

`new Config(image: 'python', memoryLimitMb: 256)` で使う。軽いスクリプトなら、`memoryLimitMb` は既定値 (128) でも動く。`lib/` 以外に置くときは、イメージを写し、設定ファイルのパスを直す。

- 中身は、基本イメージに、公式の Docker イメージ (`python:3.13`、Alpine 版) の Python と、足りない共有ライブラリを足した物。ゲストは aarch64 なので arm64 の物を使うが、ビルド中に arm64 のプログラムは動かさないため、x86_64 のホストでも作れる。
- 標準ライブラリの `.pyc` を入れてある。元のイメージにはなく、ゲストの `user` は標準ライブラリの隣に書けないため、ないと起動のたびにコンパイルする。`.pyc` は元の `.py` と照合しない。標準ライブラリを書き換えたイメージを作るときは、`.pyc` も作り直す。
- 材料が同じなら、同じ内容のイメージになる。ただし、erofs を作る `erofs-utils` は Debian trixie のパッケージで、版を固定していないため、更新されると変わりうる。
- できたイメージには、GPL の物 (BusyBox、readline、gdbm など) が入る。手元で使うだけなら問題ないが、イメージを配るときは、それぞれのライセンスに従う。

## 要件

- erofs で、ボリュームラベルは `kwroot`
- `/bin/sh`、`/sbin/init` と、セッションサービス (`kwbox tty serve`) を起動する設定がある
- uid 1000 の `user` がある
- 次のコマンド (BusyBox か coreutils) がある
  - `cat`、`id`、`install`: VM の起動時に、root で `/work` を作り、持ち主を `user` にするため
  - `cat`、`chmod`、`mkdir`、`mktemp`、`mv` (`-T` が使える物)、`rm`、`stat` (`-c` が使える物): ファイルの読み書きのため
- カーネルの initramfs が `/sys/fs/cgroup` に用意する cgroup v2 を、外したり、別の物で隠したりしない。プロセス数の上限に使う。使えなければ `open` は `engine_error` になる
- `/work` はなくてよい。あるなら、シンボリックリンクではない

満たさないイメージの `open` は `engine_error` になる。ただし、セッションサービスが起動しないイメージや、`cat` などが終わらないイメージでは、起動の期限 (`boot_timeout_ms`) まで待って `timeout` になる。イメージに `/work` があれば、中身はそのまま残り、持ち主と権限 (755) だけが変わる。

## 版

Python の版は `python/Dockerfile` でダイジェストを固定する。基本イメージと Alpine の版 (3.24 など) が違うと、ビルドは失敗する。

基本イメージの版と SHA-256 は `fetch.sh` で固定する。`kernel/pins.toml` の unkernel と一緒に上げる。`kernel/` の外に置くのは、イメージだけを変えたときに、カーネルをビルドし直さないため。`images/out/` はコミットしない。
