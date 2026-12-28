# php-linux

PHP から FFI で使う、Linux サンドボックスのエンジン。開発中で、まだ使えない。仕様は [PRD.md](PRD.md) を参照。

## 開発

```sh
ci/local.sh              # 軽量 CI と同じ検査を Docker の中で動かす
ci/php-docker.sh         # PHP の検査だけを動かす
kernel/build.sh          # カーネルを取得し、静的ライブラリにする (初回は数分かかる)
images/fetch.sh          # 基本イメージを取得する。ワーカーのテストで使う
ci/local.sh kernel       # カーネル CI と同じ検査 (ワーカーのテストを含む) を Docker の中で動かす

cargo run -p sandbox-headers   # .so の C ABI を変えたときに、crates/sandbox-ffi/include/ のヘッダーを作り直す

ci/php-docker.sh vendor/bin/pint php   # PHP の整形
ci/php-docker.sh composer update       # PHP の開発用パッケージの更新
```

カーネルのビルドの詳細は [kernel/README.md](kernel/README.md)、イメージは [images/README.md](images/README.md) を参照。

Rust の版は `rust-toolchain.toml` で固定している。PHP は対応する最も低い版 (8.3) で検査する。

`.so` とワーカーは Linux 5.4 以上で動く。`cargo build --release` の後に `./install.sh <ディレクトリ>` を実行すると、`.so`、ワーカー、`.so` の絶対パスを埋め込んだ FFI 用ヘッダーを置く。PHP の FFI の制約により、置く場所のパスには、空白と `"` を除く、表示できる ASCII だけを使える。

`composer.json` は、Composer がこのリポジトリをそのままパッケージとして読めるように、ルートに置く (VCS リポジトリはルートの `composer.json` しか読まない)。`composer.lock` は開発と CI で使うツールの版を揃えるためのもので、利用側には影響しない。

CI は変更箇所に応じて必要なジョブだけを動かす。領域ごとの対象パスは `ci/areas/` に置く。必須チェックは `gate` だけにする。

## ライセンス

| 対象 | ライセンス |
| --- | --- |
| `.so` (`sandbox-ffi`)、`sandbox-proto`、`sandbox-headers`、JIT (`sandbox-jit`)、PHP パッケージ | [MIT](LICENSE-MIT) |
| ワーカー (`sandbox-worker`)。組み込むカーネルと、その変換後のコードを含む | [GPL-2.0-only](LICENSE-GPL-2.0) |

上の表には、これから追加するものも含む。crate ごとのライセンスは、それぞれの `Cargo.toml` の `license` に書く。
