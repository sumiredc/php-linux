# php-linux

PHP から FFI で使う、Linux サンドボックスのエンジン。開発中で、まだ使えない。仕様は [PRD.md](PRD.md) を参照。

## 開発

```sh
ci/local.sh              # 軽量 CI と同じ検査を Docker の中で動かす
kernel/build.sh          # カーネルを取得し、静的ライブラリにする (初回は数分かかる)
kernel/build.sh check    # カーネル CI と同じ検査を Docker の中で動かす
```

カーネルのビルドの詳細は [kernel/README.md](kernel/README.md) を参照。

Rust の版は `rust-toolchain.toml` で固定している。

CI は変更箇所に応じて必要なジョブだけを動かす。領域ごとの対象パスは `ci/areas/` に置く。必須チェックは `gate` だけにする。

## ライセンス

| 対象 | ライセンス |
| --- | --- |
| `.so` (`sandbox-ffi`)、`sandbox-proto`、JIT (`sandbox-jit`)、PHP パッケージ | [MIT](LICENSE-MIT) |
| ワーカー (`sandbox-worker`)。組み込むカーネルと、その変換後のコードを含む | [GPL-2.0-only](LICENSE-GPL-2.0) |

上の表には、これから追加するものも含む。crate ごとのライセンスは、それぞれの `Cargo.toml` の `license` に書く。
