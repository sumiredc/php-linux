# イメージ

ゲストのルートにする erofs イメージ。

```sh
images/fetch.sh   # 基本イメージ (unkernel の Alpine、約 4 MB) を images/out/alpine.erofs に取得する
```

`install.sh` が、取得した基本イメージを `.so` の隣に写し、`alpine` という名前で登録する。他のイメージの登録は [README](../README.md#イメージ) を参照。

## 要件

- erofs で、ボリュームラベルは `kwroot`
- `/bin/sh`、`/sbin/init` と、セッションサービス (`kwbox tty serve`) を起動する設定がある
- uid 1000 の `user` がある
- 次のコマンド (BusyBox か coreutils) がある
  - `cat`、`id`、`install`: VM の起動時に、root で `/work` を作り、持ち主を `user` にするため
  - `cat`、`chmod`、`mkdir`、`mktemp`、`mv` (`-T` が使える物)、`rm`、`stat` (`-c` が使える物): ファイルの読み書きのため
- `/work` はなくてよい。あるなら、シンボリックリンクではない

満たさないイメージの `open` は `engine_error` になる。ただし、セッションサービスが起動しないイメージや、`cat` などが終わらないイメージでは、起動の期限 (`boot_timeout_ms`) まで待って `timeout` になる。イメージに `/work` があれば、中身はそのまま残り、持ち主と権限 (755) だけが変わる。

## 版

版と SHA-256 は `fetch.sh` で固定する。`kernel/pins.toml` の unkernel と一緒に上げる。`kernel/` の外に置くのは、イメージだけを変えたときに、カーネルをビルドし直さないため。`images/out/` はコミットしない。
