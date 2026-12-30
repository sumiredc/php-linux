# ファジング

[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) (libFuzzer と AddressSanitizer) を Docker の中で動かす。

```sh
ci/fuzz.sh request_frames 60              # 続きから 60 秒動かす
ci/fuzz.sh request_frames --total 86400   # 今のコードで使った CPU 時間の合計が 24 時間になるまで動かす
ci/fuzz.sh status                         # 対象とバイナリごとの合計
ci/fuzz.sh request_frames fuzz/out/request_frames/crashes/crash-...   # クラッシュの再現
```

| 対象 | 試す物 |
| --- | --- |
| `request_frames` | PHP → ワーカーのフレームの解読 |
| `reply_frames` | ワーカー → PHP のフレームの解読 |
| `jit_translate_x86_64`、`jit_translate_aarch64` | ゲストの任意の命令 → 解読 → その CPU の機械語への変換 → 検証器。機械語は動かさないため、どちらの CPU でも両方を試せる |

## 止める、続ける

- Ctrl-C で止めると、そこまでを記録する。同じコマンドで続きから動く。電源が切れるなどで急に止まっても、失う記録は最大 10 分。
- `<秒>` は実時間、`--total` は対象が使った CPU 時間 (user + sys) で数える。スリープや、他の処理に CPU を取られた時間は、`--total` に入らない。
- `--total` は、今のバイナリと同じ SHA-256 の記録のうち、失敗しなかった回だけを数える。対象か、その依存関係を変えると、自動で 0 から数え直す。無関係な commit では変わらない。パスがバイナリに入るため、別の場所の worktree では、同じコードでも数え直しになる。
- CPU 時間がほとんど進まない (5% 未満の) 区切りが 3 回続いたら、止まっているとみなして失敗で終わる。
- スリープの間は進まない。長く動かすときは、macOS なら `caffeinate -i ci/fuzz.sh ...` とする。
- 1 つの実行が、CPU を 1 つと、メモリを最大 3 GB 使う。1.5 GB を超えたら入力を残して失敗にし、3 GB はコンテナの上限。並列に動かすには、別々の端末で起動する。対象が同じでもよく、見つけた入力は共有する。

## 結果

`fuzz/out/<対象>/` に置き、git には入れない。

| 場所 | 中身 |
| --- | --- |
| `corpus/` | 新しい経路を通った入力。続きはここから始まる |
| `crashes/` | 失敗した入力。1 つの入力に 10 秒を超えてかかった物と、メモリの上限を超えた物を含む。`slow-unit-` で始まる物は、遅かっただけで、失敗ではない |
| `runs.tsv` | 開始した時刻、CPU 時間、実時間、実行回数、カバレッジ (通った辺の数)、結果、失敗の入力、commit、バイナリの SHA-256 |

`status` の「失敗」は、失敗で終わった回数。強制終了や、対象が途中で `_exit` したときは入力が残らず、「入力なし」と出る。原因は、実行したときの出力から調べる。

`heavy.yml` では、`crashes/` が artifact に残る。公開リポジトリのため、GitHub にログインした誰でも取得できる。

## 対象を足す

`fuzz/src/bin/<対象>.rs` を置く。一覧、`heavy.yml`、PR の検査には自動で入る。必要なら次も足す。

- crate への依存: `fuzz/Cargo.toml` に書く。`sandbox-worker` は `kernel/out` があるときだけカーネルとリンクする。
- cargo-fuzz の指定: 対象のファイルに `// cargo-fuzz: --sanitizer none` のように 1 行で書く。AddressSanitizer を外すのは、`unsafe` なコードを通らない対象だけにする。メモリの上限は、1 秒ごとにしか調べなくなる。
- libFuzzer の指定: 対象のファイルに `// libfuzzer: -max_len=4096` のように 1 行で書く。
- AddressSanitizer の指定: 対象のファイルに、C の関数 `__asan_default_options` を定義する。
- 種: `fuzz/seeds/<対象>/` に小さな物を置く。種は、次で作り直す (このコンテナには C++ のコンパイラーがないため、libFuzzer を空の物で代える)。

  ```sh
  ci/local.sh run 'ar rcs /tmp/libfuzzer.a; CUSTOM_LIBFUZZER_PATH=/tmp/libfuzzer.a UPDATE_SEEDS=1 cargo test --manifest-path fuzz/Cargo.toml --lib'
  ```
- カーネル: `heavy.yml` の `fuzz` ジョブに、`uses: ./.github/actions/kernel` を足す。

## JIT の対象

入力の形は `fuzz/src/jit.rs` にある。内部は、`sandbox-jit` の feature `fuzzing` を有効にしたときだけ見える (`crates/sandbox-jit/src/fuzzing.rs`)。製品では有効にしない。

任意の 32 ビットの多くは変換できないため、変異が、変換できる命令の形の表 (`crates/sandbox-jit/src/words.rs`) から語を作る。種は、機械語が一番長くなるブロックだけを置く。解読か表を変えたときは、全ての種類の命令を作れることと、解読器が決まったビットを読み飛ばさないことを、次で確かめる (それぞれ約 2 分と 20 分)。

```sh
in_fuzz='ar rcs /tmp/libfuzzer.a; CUSTOM_LIBFUZZER_PATH=/tmp/libfuzzer.a cargo test --release --manifest-path fuzz/Cargo.toml --lib'
ci/local.sh run "$in_fuzz -- --ignored --nocapture every_kind"
ci/local.sh run "export ALL_WORDS=1; $in_fuzz no_bit"
```

nightly の版は `rust-toolchain.toml`、cargo-fuzz の版は `ci/fuzz.Dockerfile` で固定する。

## ライセンス

対象は配布しない。libFuzzer と AddressSanitizer は Apache-2.0 WITH LLVM-exception で、例外の条項が GPLv2 のコードとのリンクを認めている。他の依存関係は MIT で使える。
