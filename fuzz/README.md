# ファジング

[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) (libFuzzer と AddressSanitizer) を Docker の中で動かす。

```sh
ci/fuzz.sh request_frames 60              # 続きから 60 秒動かす
ci/fuzz.sh request_frames --total 86400   # 合計が 24 時間になるまで動かす
ci/fuzz.sh status                         # 対象ごとの合計
ci/fuzz.sh request_frames fuzz/out/request_frames/crashes/crash-...   # クラッシュの再現
```

| 対象 | 試す物 |
| --- | --- |
| `request_frames` | PHP → ワーカーのフレームの解読 |
| `reply_frames` | ワーカー → PHP のフレームの解読 |

## 止める、続ける

- Ctrl-C で止めると、そこまでを記録する。同じコマンドで続きから動く。電源が切れるなどで急に止まっても、失う記録は最大 10 分。
- PC がスリープすると止まる。長く動かすときは、macOS なら `caffeinate -i ci/fuzz.sh ...` とする。
- `--total` の合計には、前の commit で動かした分も入る。対象のコードを変えたら、`fuzz/out/<対象>/runs.tsv` を消して数え直す。
- 1 つの実行が、CPU を 1 つと、メモリを最大 2 GB 使う (コンテナの上限。libFuzzer は 1.5 GB で失敗にする)。並列に動かすには、別々の端末で起動する。対象が同じでもよく、見つけた入力は共有する。

## 結果

`fuzz/out/<対象>/` に置き、git には入れない。

| 場所 | 中身 |
| --- | --- |
| `corpus/` | 新しい経路を通った入力。続きはここから始まる |
| `crashes/` | 失敗した入力。1 つの入力に 10 秒を超えてかかった物と、メモリの上限を超えた物を含む |
| `runs.tsv` | 開始した時刻、秒数、実行回数、カバレッジ (通った辺の数)、結果、commit |

`heavy.yml` では、`crashes/` が artifact に残る。公開リポジトリのため、GitHub にログインした誰でも取得できる。

## 対象を足す

`fuzz/src/bin/<対象>.rs` を置く。一覧、`heavy.yml`、PR の検査には自動で入る。必要なら次も足す。

- crate への依存: `fuzz/Cargo.toml` に書く。`sandbox-worker` は `kernel/out` があるときだけカーネルとリンクする。
- libFuzzer の指定: 対象のファイルに `// libfuzzer: -max_len=4096` のように 1 行で書く。
- AddressSanitizer の指定: 対象のファイルに、C の関数 `__asan_default_options` を定義する。
- 種: `fuzz/seeds/<対象>/` に小さな物を置く。フレームの種は `UPDATE_SEEDS=1 cargo test --manifest-path fuzz/Cargo.toml --lib` で作り直す (`ci/local.sh run` の中で動かす)。
- カーネル: `heavy.yml` の `fuzz` ジョブに、`uses: ./.github/actions/kernel` を足す。

nightly の版は `rust-toolchain.toml`、cargo-fuzz の版は `ci/fuzz.Dockerfile` で固定する。

## ライセンス

対象は配布しない。libFuzzer と AddressSanitizer は Apache-2.0 WITH LLVM-exception で、例外の条項が GPLv2 のコードとのリンクを認めている。他の依存関係は MIT で使える。
