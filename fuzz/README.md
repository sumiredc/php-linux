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
| `jit_verify_x86_64`、`jit_verify_aarch64` | 変えた機械語か任意のバイト列 → 検証器 → 通った物だけを解釈器で動かし、決まりを破らないこと。機械語は動かさないため、どちらの CPU でも両方を試せる |
| `host_calls` | 乗っ取られたカーネルからの、全てのホスト関数の呼び出しの列。タスクの切り替えを含む |
| `vsock` | 同じカーネルと、ホスト側の利用者による、vsock の接続の操作の列。決まりから別に求めた姿と比べる |
| `host_jit` | 同じカーネルからの、JIT につなぐ 4 つの関数の呼び出しの列。ページテーブルとゲストのコードも壊す |

下の 3 つはカーネルとリンクするため、先に `kernel/build.sh` を実行する。中身は `crates/sandbox-worker/src/` の `hostile.rs` (共通)、`vm/hostile.rs`、`vsock/hostile.rs`、`jit/hostile.rs` にあり、カーネル CI の `cargo test` も、種と乱数で動かす。それぞれが何を欠陥とするかも、そこに書く。

ゲストのメモリは AddressSanitizer に見えない。外側は、手前の 1 MiB と、後ろの予約の終わりまでにアクセスできないため、はみ出すと「アクセス違反」と出て、入力が残る。内側は、引数で指定されていない所が変わっていないかを、呼び出しごとに比べる。

VM が止まる (trap など) のは、正しい拒否で、欠陥ではない。入力ごとに VM を作り直し、一部の入力は 2 回動かして、結果が同じことを確かめる。時計と乱数の値は、比べる前に消す。

次の物は、下の 3 つの対象では試していない。

- 競合: 1 つのスレッドだけで動く。`Handle` を別のスレッドから触る操作は、呼び出しの合間にだけ入る。
- JIT のコード領域が一杯になり、全て捨てて作り直す所: 1 つの入力では、そこまで変換が増えない。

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

仮想マシンの上の Docker では、仮想 CPU が数秒以上止まり、正しいコードでも 10 秒を超えることがある。`timeout-` の入力は、まず再現するかを確かめる。再現しなくても、止まった記録がなければ、それが原因とは決めない。

`status` の「失敗」は、失敗で終わった回数。強制終了や、対象が途中で `_exit` したときは入力が残らず、「入力なし」と出る。原因は、実行したときの出力から調べる。

`heavy.yml` では、`crashes/` が artifact に残る。公開リポジトリのため、GitHub にログインした誰でも取得できる。

## 対象を足す

`fuzz/src/bin/<対象>.rs` を置く。一覧、`heavy.yml`、PR の検査には自動で入る。必要なら次も足す。

- crate への依存: `fuzz/Cargo.toml` に書く。
- カーネル: `fuzz/Cargo.toml` に、`required-features = ["kernel"]` の付いた `[[bin]]` を書く。`heavy.yml` も、その対象だけでカーネルを用意する。カーネルなしではビルドが失敗する。
- cargo-fuzz の指定: 対象のファイルに `// cargo-fuzz: --sanitizer none` のように 1 行で書く。AddressSanitizer を外すのは、`unsafe` なコードを通らない対象だけにする。メモリの上限は、1 秒ごとにしか調べなくなる。
- libFuzzer の指定: 対象のファイルに `// libfuzzer: -max_len=4096` のように 1 行で書く。
- AddressSanitizer の指定: 対象のファイルに、C の関数 `__asan_default_options` を定義する。カーネルが要る対象は `kernel_asan_options!` を使う。
- 種: `fuzz/seeds/<対象>/` に小さな物を置く。カーネルが要らない対象の種は、次で作り直す (このコンテナには C++ のコンパイラーがないため、libFuzzer を空の物で代える)。

  ```sh
  ci/local.sh run 'ar rcs /tmp/libfuzzer.a; CUSTOM_LIBFUZZER_PATH=/tmp/libfuzzer.a UPDATE_SEEDS=1 cargo test --manifest-path fuzz/Cargo.toml --lib'
  ```
- 種 (カーネルが要る対象): 操作の読み方を変えたら、新しく集めた `corpus/` から、多くの辺を通る物を 12〜20 個選び直す。libFuzzer の `-set_cover_merge=1` と `-merge_control_file` で、入力ごとに通った所が分かる。

## JIT の対象

入力の形は `fuzz/src/jit.rs` にある。内部は、`sandbox-jit` の feature `fuzzing` を有効にしたときだけ見える (`crates/sandbox-jit/src/fuzzing.rs`)。製品では有効にしない。

任意の 32 ビットの多くは変換できないため、変異が、変換できる命令の形の表 (`crates/sandbox-jit/src/words.rs`) から語を作る。種は、機械語が一番長くなるブロックだけを置く。解読か表を変えたときは、全ての種類の命令を作れることと、解読器が決まったビットを読み飛ばさないことを、次で確かめる (それぞれ約 2 分と 20 分)。

```sh
in_fuzz='ar rcs /tmp/libfuzzer.a; CUSTOM_LIBFUZZER_PATH=/tmp/libfuzzer.a cargo test --release --manifest-path fuzz/Cargo.toml --lib'
ci/local.sh run "$in_fuzz -- --ignored --nocapture every_kind"
ci/local.sh run "export ALL_WORDS=1; $in_fuzz no_bit"
```

## 検証器の対象

変換器の作った短いブロックの、命令の削除、複製、入れ替え、他のブロックからの写し、分岐先 (命令の途中を含む)、レジスタ、即値、任意のビット、付随情報を変える。変異は、8 回まで試して検証器を通った物を選ぶ (4 回に 1 回は 1 度だけ)。終わりに、通った入力の割合を出す。x86_64 は約 4 割、aarch64 は約 3 割が通る。libFuzzer の元の変異による任意のバイト列は、ほとんど通らない。

通った物は `fuzz/src/verifier/` の解釈器で、初期状態を 4 通り作って動かす。どれも、ホストの値 (状態やページの番地、残っているレジスタ、残りの命令数) だけが違う 2 台で動かし、次を失敗にする。

- 許した欄と、TLB で照合したページの外の読み書き。番地には、ページの終わりをまたぐ値や、ホストの番地を言い当てた値を使う
- 条件分岐の予測が外れた側での、同じ範囲の外の読み書き
- 命令の先頭でない所への分岐、許していない飛び先、合わない引数での出口、課金の過不足、割り込みを見ない繰り返し
- ホストのスタックや、残すべきレジスタを変える命令
- 2 台の経路、触った場所、ゲストに見える結果の違い (ホストの値が漏れている)
- **解釈器の知らない命令**。検証器が通したのに解釈器が知らなければ、飛ばさずに失敗にする。正しい命令なら、解釈器に足す

解釈器は、検証器と誤りを共有しないよう、復号も意味も別に書いてある。

| | x86_64 | aarch64 |
| --- | --- | --- |
| 復号 | [iced-x86](https://github.com/icedland/iced) | Arm の説明書のビットの表から書いた、`a64.rs` の表 |
| 実際の CPU との比較 | PR の CI | aarch64 で `cargo test` を動かしたときだけ。CI では動かない |

実際の CPU との比較は、検証器が通したバイト列から分岐の他の命令を 1 つずつ動かし、レジスタ、フラグ、メモリを比べる。浮動小数点、ベクトル、暗号の命令は、解釈器が計算の中身を持たないため、「書かないとした所が変わらない」「読まないとした所を変えても結果が変わらない」ことだけを比べる。

確かめていない物:

- 共通コードと、実行ループ。解釈器は、出口に着いたときの約束だけを見る
- 間接分岐の予測が外れた先、処理時間の差など、PRD.md §5.4 で保証の外とした物
- 出口の約束や許す欄 (`world.rs`) そのものの誤り。検証器と同じ仕様から書いたため、仕様が間違っていれば両方が見逃す
- ゲストの命令としての計算の正しさ。差分テストで見る

検証器か解釈器の許す命令を変えたときは、レジスタの欄の他の形を広く試し、解釈器が全てを知っていることを確かめる (約 1 分)。普段のテストは、その一部と、逆に解釈器だけが知る命令が残っていないことを見る。

```sh
ci/local.sh run "$in_fuzz -- --ignored --nocapture verifier"
```

`VERIFY_ROUNDS=20` のように、`verifier` のテストの回数を増やせる。

nightly の版は `rust-toolchain.toml`、cargo-fuzz の版は `ci/fuzz.Dockerfile` で固定する。

## ライセンス

対象は配布しない。libFuzzer と AddressSanitizer は Apache-2.0 WITH LLVM-exception で、例外の条項が GPLv2 のコードとのリンクを認めている。ワーカーとカーネル (GPL-2.0-only) の他の依存関係は MIT で使える (iced-x86 は MIT)。
