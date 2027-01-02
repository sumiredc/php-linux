# PRD: PHP-FFI Rust Linux Sandbox Engine

最初のバージョンは **v0.1.0**。

## 目的

PHP アプリケーションから、隔離された使い捨ての Linux VM を起動し、信頼できないコードや OS 依存のコマンドを安全に実行できるようにする。

**ゴール**
- **安全性**: ゲスト内の処理が、ホスト OS と PHP プロセスに影響を与えない。
- **可搬性**: Docker デーモン、KVM、root に依存せず、PHP アプリケーションと同梱物だけで動く。
- **堅牢性**: 常駐プロセス（Swoole / RoadRunner / FrankenPHP）や PHP-FPM で繰り返し使っても、メモリリークやクラッシュを起こさない。

**用途**
1. 利用者が入力した Python やシェルスクリプトなどを実行し、結果だけを PHP に返す。
2. AI エージェントが使うコマンド実行とファイル操作の環境（v0.1.0）、エージェント本体の実行環境（v0.2.0）。
3. PDF 変換など、OS に依存する CLI ツールをイメージに同梱し、サーバーの環境差をなくして実行する（速度は §2.1 の制約を受ける）。

**スコープ外**
- PHP 自身による CPU エミュレータの実装。
- クラウド基盤としてのマルチテナント管理機能。

## 1. 結論

- **エンジン**: unkernel の Linux カーネル (`unkernel.wasm`) を wasm2c で C に変換し、ネイティブコードにして Rust から動かす。go-linux が Go で行っていること (wasm2go) の Rust 版にあたる。
- **不採用**: namespace + cgroups はホストカーネルを共有し、権限も要る。Firecracker 等の MicroVM は KVM が要る。どちらも「PHP + 同梱物だけで完結」に反する。
- **成立性**: 検証済み。JS エンジン・KVM・root なしで Linux が起動し、シェルが動いた（§3）。
- **最大の制約**: ゲストの CPU はエミュレーションで、JIT なしの計算はネイティブの数十倍〜100 倍以上遅い（処理による。§3）。v0.1.0 では独自の JIT を実装して緩和する（§5.4）。

## 2. 決定事項

### 2.1 独自の JIT で高速化し、KVM には依存しない

- ゲストの命令を基本ブロック単位でホストの機械語に変換する JIT を実装し、v0.1.0 に含める。go-linux の `BasicBlockJIT` を手本にする。
- KVM は動く環境を狭めるため使わない。
- go-linux の JIT を実測すると、ネイティブの 3〜14 倍遅い（§3）。本方式も同程度と見込む。
- User Mode Linux は計算がほぼネイティブの速度だが、ゲストのコードがホストの CPU で直接動き、隔離を目的とした製品でもないため採用しない。
- **AI エージェント**: v0.1.0 では、エージェント本体と LLM の呼び出しは VM の外に置き、コマンド実行とファイル操作だけを VM で行う。エージェントごと VM で動かすのは v0.2.0 とする。
- **v0.1.0 の対象**: 信頼できないスクリプトの実行、CLI ツール、小〜中規模の計算。
- **v0.1.0 の対象外**: 動画変換など、JIT があっても実用にならない重い処理。

### 2.2 カーネルは PHP プロセス内ではなく、同梱ワーカーで動かす

`.so` が VM ごとに同梱の実行ファイルを起動し、socketpair で通信する。常駐デーモンは使わない。

| 観点 | PHP プロセス内 | ワーカー（採用） |
| --- | --- | --- |
| エンジンの異常終了 | PHP ごと落ちる。`catch_unwind` は SIGSEGV・abort・スタック溢れを捕捉できない | ワーカーだけが落ち、エラーとして返る |
| タイムアウト | カーネル側の協調が必要 | SIGKILL で確実に止まる |
| 脱出された場合 | PHP のメモリ（DB 認証情報など）に届く | seccomp・rlimit で絞り、PHP の環境変数と fd を渡さないプロセスに留まる |
| メモリリーク | 常駐 PHP に蓄積する | プロセス終了で必ず回収される |
| シグナル・fork | wasm2c のガードページ用 SIGSEGV ハンドラが PHP と競合しうる | 分離される |
| コスト | なし | プロセス起動の分だけ遅い。`exec` が必要 |

配布物は「共有ライブラリ + 同梱バイナリ」になる。

### 2.3 依存関係

- **unkernel**: 依存する。カーネル、ゲスト CPU の模倣 (kwemu)、VM 内の基本環境を部品として組み込む。版は固定し、配布版を SHA-256 で検証して使う。fork は作らず、上流の公開リポジトリを参照し続ける。供給が止まる場合に備えて、固定した版をビルドする材料（unkernel、Linux、LLVM のソースと、道具一式）の写しを開発者の手元に残し、リポジトリには手順と SHA-256 の一覧だけを入れる（`unkernel/`）。写しだけを使い、ネットワークなしで 1 CPU 用のカーネルをビルドできることと、そのカーネルが x86_64 でカーネル CI と同じ検査に通ることを確認した（2026-12-30）。initrd だけは、材料の busybox が配布元から消えていたため、配布版から取り出して使う。
- **go-linux**: 依存しない。JIT や通信処理の移植元として参考にし、移植したコードには MIT の著作権表示を残す。

### 2.4 ライセンス

`unkernel.wasm` は Linux と BusyBox を含む GPL-2.0-only で、変換後のコードも同じ扱いになる。

- **ワーカー**: GPL-2.0-only。配布時は対応ソースの提供が必要。Apache-2.0 のみの crate は GPL-2.0 と両立しないため使わない（MIT とのデュアルは可）。wasm2c 付属のランタイム (`wasm-rt*`、ヘッダーを含む) も Apache-2.0 のため組み込まず、メモリ、テーブル、trap の処理は Rust で自作する。
- **`.so` と PHP パッケージ**: MIT。プロセスを分けることで GPL 部分との境界が明確になる。
- **公開方針（決定）**: 最初は public リポジトリでソースだけを公開し、ビルド済みバイナリは配らない。カーネルはビルド時に取得し、リポジトリに含めない。バイナリを配る場合は、事前に専門家の確認を取る（生成された C に残る wasm2c のテンプレート部分の扱いを含む）。

## 3. 技術検証の結果 (2026-12-28)

環境: Intel i7-1068NG7、OrbStack 上の x86_64 Linux コンテナ、unkernel 0.3.0-261211-8c60aa6、wabt 1.0.36。各 1〜2 回の測定で、目安として扱う。

| 項目 | 結果 |
| --- | --- |
| `/init` 到達 | 約 19 ms |
| 起動からシェル、電源断まで | 73〜152 ms |
| 最大 RSS（ゲストメモリ 128 MiB） | 34〜35 MB |
| 実行ファイル（strip 後、initramfs 1.6 MB は別） | 15 MB |

| 処理 | ネイティブ | 本方式 | V8 (JIT なし) | V8 (JIT あり) |
| --- | ---: | ---: | ---: | ---: |
| シェルのループ 2 万回 | 0.08 s | 3.1 s | 4.2 s | 2.4 s |
| 8 MiB の `sha256sum` | 0.05 s | 1.6〜1.8 s | 2.3 s | 0.7 s |

本方式と V8 の値は起動時間を含む（V8 の起動は約 0.75〜0.85 s）。

go-linux v0.4.0 とネイティブの比較（同じ PC の x86_64 コンテナ、`python:3.13-alpine`、起動時間を除く。JIT なしは小さい量で測り、換算した）:

| 処理 | JIT なし | JIT あり |
| --- | ---: | ---: |
| シェルのループ 100 万回 | 88 倍遅い | 10 倍遅い |
| `sha256sum` 256 MiB | 37 倍 | 3.4 倍 |
| Python の整数計算 500 万回 | 123 倍 | 14 倍 |
| Python の小数計算 500 万回 | 109 倍 | 12 倍 |
| Python の起動 | 32 倍 | 11 倍 |

### タスク切替の実現方法

カーネルはタスクごとに独立した wasm スタックを要求する。これが Rust で動かす際の最大の難所だった。

- **wasmtime**: 52.0.1 でカーネルのコンパイルは 2.5 s、AOT 済みの読み込みは 5 ms で通る。しかし stack-switching は Tier 3 で x86_64 Linux 限定のため、aarch64 要件を満たせない。
- **wasm2c（採用）**: 変換後は普通の C 関数なので、スタック切替を自前で持てる。検証では `ucontext` を使い、切替 370〜770 回、スタック最大 30 本で正常に動いた。

### 実装で確認できたこと

Rust に組み込んだカーネルで、x86_64 と aarch64 のカーネル CI（GitHub の標準ランナー）が次を確認する。

- 起動と電源断。シェルが出るまでの時間は、最適化したビルドで x86_64 が約 70 ms、aarch64 が約 35〜60 ms
- vsock 経由のコマンド実行: `uname -a`、stdout と stderr の分離、終了コードとシグナルの区別、1.5 MB のバイナリの往復、1 つの VM での連続実行
- ワーカーの実行ファイル: 起動、連続実行、終了。通信路が切れると、起動中、待機中、計算中、入出力が詰まっているときのどれでも、手元の測定では 40 ms 以内に終了する。大きさは strip 後で 17.6 MB（initramfs 1.6 MB を含む）、プロセスの起動から `open` の完了まで約 66 ms、最大 RSS は約 35 MB（基本シェル、x86_64、最適化ビルド、ゲストメモリ 128 MiB）
- erofs イメージからの起動: Alpine を `user` (uid 1000) で使え、変更はゲストの RAM だけに入る。`open` の完了までは、基本シェルの約 65 ms に対して約 120 ms、最大 RSS は約 38 MB（x86_64、最適化ビルド、ゲストメモリ 128 MiB）。うち約 10 ms は、起動したイメージの確認と `/work` の用意にかかる
- ファイルの読み書き: 8 MiB で書き込みが約 30〜70 ms、読み込みが約 20〜45 ms。1 バイトでも、ゲストでシェルを動かすため、書き込みに約 25 ms、読み込みに約 10 ms かかる（x86_64、最適化ビルド、ゲストメモリ 128 MiB）
- PHP-FPM: `ffi.enable=preload` のまま、バイナリの入出力とファイルが一致し、同時の 2 つのリクエストの VM は互いのファイルとプロセスが見えない。同じ FPM プロセスで 200 回続けても、PHP の RSS と fd は増えない（x86_64 の手元の測定）
- ワーカーの最大 RSS: ゲストの RAM を使い切ると、`memory_limit_mb` が 64、128、256 のときに 77、140、269 MB。さらにプロセスを上限の近くまで増やしても、64、128、256、512、2048 のときに 79、144、276、531、2064 MB で、RAM を超える分は 20 MB まで（x86_64）
- フォークボム: 9 種類の増やし方で、プロセス数の上限に 0.02〜3 秒で届き、VM ごと止まる。計算しながら増える物だけは、RAM 256 MiB 以上で 10 秒かけても届かず、期限で止まる（x86_64）
- メモリの枯渇: 1 つのプロセスが使い切ると、64、128 MiB の VM で 2〜5 秒後（使い切るまでの時間を含む）に、そのプロセスだけが SIGKILL される（x86_64）

### Python の速度 (Phase 1)

`bench/run.sh` の結果（2026-12-29）。Python 入りのイメージ（3.13.18、`images/build-python.sh`）、JIT なし、ゲストメモリ 256 MiB、最適化ビルド。Intel i7-1068NG7、OrbStack の x86_64 コンテナ（2 CPU まで）で、他の作業も動いている PC で測った。3 回の「最も速い回〜最も遅い回」で、遅さは最も速い回どうしの比。量は VM とネイティブで変え、1 単位に換算した。ネイティブは、イメージに入れた物と同じ版の公式イメージ（`python:3.13.18-alpine3.24`、amd64）を、同じ PC のコンテナで直接動かした。

go-linux の値のうち、Python の計算は、上の表とはループの形が違う（上の表は関数の外で、変数が全てグローバル）。そのため、この表と同じループを go-linux v0.4.0 で測り直した（2 回の速い方）。他は上の表の値。go-linux のゲストメモリは 512 MiB。

| 処理 | ネイティブ | VM | 遅さ | go-linux（JIT なし / あり） |
| --- | ---: | ---: | ---: | ---: |
| シェルのループ 1 回 | 1.94〜2.13 µs | 167〜272 µs | 86 倍 | 88 / 10 倍 |
| `sha256sum` 1 MiB | 5.7〜6.7 ms | 210〜366 ms | 37 倍 | 37 / 3.4 倍 |
| Python の整数計算 1 回 | 0.081〜0.103 µs | 6.0〜10.0 µs | 74 倍 | 84 / 11 倍 |
| Python の小数計算 1 回 | 0.039〜0.044 µs | 2.7〜3.7 µs | 70 倍 | 77 / 12 倍 |
| Python の起動 | 14〜18 ms | 0.40〜0.58 s | 28 倍 | 32 / 11 倍 |
| CSV 2,000 行の集計（起動と `import` を含む） | 48〜76 ms | 2.2〜4.1 s | 46 倍 | — |

`Sandbox::open()` は 0.15〜0.31 s、最初の Python の起動は 0.45〜0.81 s（イメージを読む分だけ遅い）。別に 1 回ずつ測った値では、CSV の集計のうち約 1.1 s は起動と `import` で、ワーカーの最大 RSS は約 95 MB だった。混んでいるときに測ると、VM の値が 2 倍近くになった。aarch64 ホストでは測っていない。

この結果からの判断:

- **JIT の目標値（§7）は変えない。** 目標に届くには、JIT なしに比べてシェルのループと `sha256sum` を約 6 倍、Python の整数計算を約 4 倍、起動を約 2 倍にすればよい。go-linux は同じ PC で、それぞれ約 9 倍、11 倍、7.5 倍、3 倍にしている。Python の計算の目標は、`bench/workloads.json` のループで判定する。x86_64 では、#61 の測定で全て満たした（§5.4）。
- **スナップショットは前倒しせず、時期未定のままとする。** 起動直後の VM を復元しても、減るのは `open` の約 0.15 s だけで、Python の起動と計算は速くならない。数秒かかるスクリプトには JIT の方が効く。Phase 3 の測定では、JIT を有効にすると 2 回目以降の Python の起動が約 3 倍速くなった（x86_64。§5.4）。VM を開いて 1 回目の起動は速くならないが、急ぐほどではないため、時期未定のままと決めた（2027-01-02、#102）。取り組むときは、Python を読み込んだ状態からの復元を含めて考える。
- JIT を使わないとき、軽いスクリプトなら使えるが、`exec` の期限の既定値（5 秒）には余裕がない。Python では `timeoutMs` を延ばすことを README に書く。

### ゲストの計算が占める割合 (Phase 3)

JIT が速くできるのは、カーネルがゲストを動かす `kw_run` の中だけになる。その割合を `bench/run.sh kw-run` で測った（2026-12-29、JIT なし、3 回の最小〜最大、他の条件は上の表と同じ PC と同じイメージ。命令の数だけは、統計のある JIT ありの VM で、全て kwemu で動かして数えた）。割合が 5 割以下なら 2 倍にも届かないため、続行を相談する条件にしていた。

| 処理 | 時間 | `kw_run` の割合（時計） | 同（標本） | `kw_run` の回数 | ゲストの命令 |
| --- | ---: | ---: | ---: | ---: | ---: |
| シェルのループ 2 万回 | 3.4〜4.7 s | 99.8% | 99.6〜99.9% | 約 2,000 | 3.45 億 |
| `sha256sum` 8 MiB | 1.65〜1.67 s | 99.5% | 99.4〜99.6% | 約 2,760 | 4.26 億 |
| Python の整数計算 10 万回（起動を含む） | 0.92〜1.01 s | 99.3〜99.4% | 99.4〜99.5% | 約 2,450 | 1.45 億 |
| Python の起動 2 回 | 0.76〜0.88 s | 98.5〜98.9% | 98.6〜98.9% | 約 3,890 | 0.92 億 |

- 割合は PC の混み具合で少し変わる。混んだ状態で測り直すと 97.3〜99.1% だった。
- **どの測定でも 97% 以上で、JIT を続ける。** カーネルやホスト側の処理は、速さの上限にならない。ただし `kw_run` には、ページテーブルの探索や、JIT が kwemu に任せる命令も含まれるため、この割合の全てが速くなるわけではない。
- 時計は `kw_run` の前後で読み、標本は 100 µs ごとに別のスレッドから中にいるかを見る。独立した 2 つの方法が一致し、測らないときとの時間の差も、回ごとのばらつきに収まった。時計を読むのは 1 回の処理で数千回だけで、負荷は 1 ms に満たない。

## 4. アーキテクチャ

```text
PHP アプリケーション
  └ PhpLinux\Sandbox (PHP ラッパー)
      └ FFI → libphp_linux_sandbox.so (Rust, MIT)
               入力検証 / ワーカー起動 / 期限監視 / 出力上限
                 │ posix_spawn + socketpair
                 ▼
             php-linux-worker (Rust + 変換済み C, GPL-2.0-only)
               rlimit・seccomp を自身に適用
               WASI / block / vsock ホスト、タスク切替
                 └ Linux カーネル (wasm2c) + kwemu
                     └ ゲストプロセス (aarch64)
```

### セキュリティ境界

ゲストカーネル自体は境界とみなさない（起動ログにも "does not have kernel memory protection" と出る）。境界は次の 4 層。

1. **線形メモリ境界**: 変換済みコードのメモリアクセスをガードページで閉じ込める。
2. **ホスト関数の引数検査**: ゲストから来るポインタと長さに加え、ブロック要求（セグメント数、位置、長さの整合）と vsock（ヘッダーの長さ、接続数、送信待ちの量）も検査する。ゲストから始まる vsock 接続は全て拒否する。カーネルのコンソール出力は末尾の一定量だけ残す。
3. **ワーカーの権限**:
   - 空の環境変数で起動し、標準入出力は `/dev/null` にして、通信路とイメージ以外の fd を全て閉じる（PHP や拡張が開いた DB 接続などを渡さない）。`.so` とワーカーの両方で行い、ワーカーは環境変数が渡されたら起動しない。
   - PHP とは別のセッションで動かし、作業ディレクトリは `/` にする。端末の Ctrl-C などプロセスグループ宛てのシグナルは PHP だけに届き、PHP が終われば、ワーカーは通信路の切断で終わる。
   - スレッドを作る前に `PR_SET_NO_NEW_PRIVS` と `PR_SET_DUMPABLE=0` を設定し、ケーパビリティを全て捨てる。
   - その後は「期限を監視するスレッドの開始 → ゲストのメモリと JIT のコード領域の確保 → rlimit → 全スレッドへの seccomp → カーネルの実行」の順にする。rlimit の後は、スレッドを増やせず、memfd の大きさも変えられない。seccomp の後は、実行可能メモリの新たな確保と、実行権限への変更を拒否する。タスクのスタックは実行中に増減するため、読み書き用のメモリの確保は、上限の中で許す。許可するシステムコールは「seccomp の許可リスト」にある。
   - どれかを適用できなければ、VM を動かさずに `engine_error` にする。
4. **ワーカーを信頼しない**: `.so` もフレーム長、出力の累計、JSON の大きさと型を検査し、違反があればワーカーを SIGKILL する。

ゲストが返す出力、終了コード、ファイルは、PHP 側では常に信頼できない値として扱う。

基本イメージの `user` (uid 1000) は、パスワードなしの `sudo` / `doas` で root になれる。ゲストの root は元から攻撃者とみなしているため隔離には影響しないが、uid 1000 はセキュリティ境界ではない。

wasm2c のメモリ検査を無効にするビルド設定は使わない。

### 境界の一覧

攻撃側が動ける所ごとに、守る処理と、それを確かめる物をまとめる（#100）。外側の行は、内側の行が破られた前提で読む。上の 3 つの層、JIT のコード領域、`.so`、PHP の主な守る処理は、1 つずつ外してテストが落ちることを見た（落ちなかった物は「残る制約」に書く）。供給網、時間差の情報漏れ、変換器と検証器の中身は、この試験に含まない。場所の `worker/` は `crates/sandbox-worker/src/`、`ffi/` は `crates/sandbox-ffi/src/`、`jit/` は `crates/sandbox-jit/src/` を指す。ファジングは [fuzz/README.md](fuzz/README.md) の対象の名前で書く。Phase 4 の条件（対象ごとに 24 時間）は x86_64 のホストで満たした（結果は §7「Phase 4」）。aarch64 の実機では短い実行だけで、第三者の監査は受けていない。

| 境界 | 攻撃側が決められる入力 | 守る処理（場所） | 確かめるテスト・ファジング | 結果と残る制約 |
| --- | --- | --- | --- | --- |
| ゲストのプログラム → ゲストのカーネル | 全ての命令とシステムコール、`sudo` での root | **守りに数えない。** 下の行は、カーネルが乗っ取られた前提で考える | なし | カーネルの欠陥は、VM の中の全てを奪われるのと同じ。1 つのセッションの中の利用者やコマンドは、互いに守られない |
| カーネル（wasm2c の C）→ 線形メモリの外 | 全ての番地と長さ、関数表の番号、再帰の深さ | 8 GiB の予約とガードページ、間接呼び出しの検査、タスクごとのスタックのガードページ（`worker/memory.rs`、`mapping.rs`、`table.rs`、`task.rs`、`trap.rs`） | `tests/runtime.rs`（予約の両端、一括の複写、表、スタックの使い切り） | 破れなかった。wasm2c と C コンパイラーが正しいことは前提で、変換後の C 自体は検証していない |
| カーネル → ホスト関数（WASI、block、vsock、タスク） | 任意の関数を、任意の順と引数で呼ぶ。引数が指すメモリの中身 | 番地は `Memory` の関数だけで検査して写す。要求の数、長さ、合計の検査。vsock の接続、受信、返事の上限。タスクの数の上限（`worker/memory.rs`、`wasi.rs`、`block.rs`、`vsock.rs`、`vm.rs`） | 各モジュールのテスト、全ての import を不正な値で呼ぶ `vm/hostile.rs`、ファジング `host_calls` と `vsock` | 破れなかった。ファジングは 1 つのスレッドで動くため、他のスレッドが `Handle` を触る競合は対象外。`vsock/tests.rs` の `other_threads_race_with_a_hostile_kernel` で、4 スレッドが 2,000 回接続する間だけを見る |
| カーネル → JIT の口（`kw_run` など 4 つ） | 引数、`kw_cpu`、`kw_regs`、ページテーブル、呼ぶ順 | 契約の照合と、読むたびの範囲の検査（`worker/jit.rs`、`jit/guest.rs`、`tlb.rs`、`engine.rs`） | `jit/hostile.rs`、`tests/jit.rs`、ファジング `host_jit` | 破れなかった。`host_jit` は、コード領域が一杯になって作り直す所に届かない。そこは、小さい上限を使う `engine/tests.rs` の `a_full_code_area_starts_over` と `many_addresses_fit_in_bounded_memory` で見る。壊れたページテーブルと作り直しが重なる場合は、試していない |
| ゲストのコード → JIT の機械語 → 検証器 | 任意の命令の列 | 変換器とは別の検証器が、動かす前に全て調べ、通らなければ kwemu に任せる（`jit/x86`、`jit/arm64`） | ファジング `jit_translate_*`（正しい機械語を断らない）と `jit_verify_*`（通した機械語を、別に書いた解釈器で動かし、許した範囲の外に触れない）、`crates/sandbox-jit` の検証器のテスト | 検証器をわざと緩めた 42 通りを全て見つけた。x86_64 の検証器が、残りの命令数の確認がない機械語を通す欠陥を 1 つ見つけ、直した（変換器は作らない形で、範囲外の読み書きにはつながらない）。検証器と解釈器が共に従う仕様の誤りは見つけられない。`IDC` / `DIC` が 0 の aarch64 の実機では確かめていない |
| コード領域の権限と書き換え | 上の行を破った機械語。ワーカーの中の任意の書き込み | 書き込み用と実行用に写し分け、fd は残さない。以後の実行権限の付与は seccomp が断る（`jit/code.rs`、`worker/seccomp.rs`） | `tests/worker.rs` の `only_the_jit_has_executable_memory`、`seccomp.rs` の `arguments_are_checked` | 書き込み用の写しは同じプロセスにある。JIT が有効なワーカーで任意の番地に書けると、任意の機械語を動かせる。その先は、ワーカーの権限（下の行）だけで守る。`IDC` か `DIC` が 0 の aarch64 の実機では、命令キャッシュの同期を確かめていない（§5.4） |
| ワーカー → `.so`（通信路） | フレームの種類、長さ、中身、順序、送る時期。黙る、読まない、止まる | 長さは本体を待つ前に検査。型、順序、出力の累計を検査し、違反と期限切れは SIGKILL（`crates/sandbox-proto`、`ffi/worker.rs`、`session.rs`） | 偽のワーカーを使う `tests/abi.rs`、`BrokenWorkerTest.php`、ファジング `reply_frames` | 破れなかった。通信路で fd は渡せない。乗っ取られたワーカーは、出力と終了コードを偽れるが、それらは元から信頼しない |
| `.so` → PHP（FFI） | ゲストの出力とエラーの文言。使う側の誤った引数 | 全ての公開関数の `catch_unwind`、不透明ポインタ、PHP の側で写してから解放（`ffi/lib.rs`、`php/src/Internal/`） | `fault.rs`（全ての公開関数で panic させる）、`ci/memory.sh`（AddressSanitizer と Valgrind） | 破れなかった。C ABI に、解放した後のポインタを渡すなどの誤用は防げない。同じ PHP で動く信頼できない PHP のコードは、防ぐ対象ではない |
| ワーカー → ホスト OS（システムコール、ファイル、ネットワーク） | 任意のシステムコールと引数（ワーカーを乗っ取った前提） | seccomp の許可リスト、`PR_SET_NO_NEW_PRIVS`、ケーパビリティの破棄（`worker/seccomp.rs`、`isolation.rs`） | `seccomp.rs` のテスト（600 番までの全てと、引数の境目）、`tests/worker.rs`、`tests/vm.rs` の `a_worker_that_breaks_out_is_killed_by_seccomp` | ファイルを開く、通信する、プロセスを作る、実行できるメモリを作ることはできなかった。許可した呼び出しの中の、ホストのカーネルの欠陥は防げない。x86_64 の 335 と 336（uretprobe と uprobe）は、カーネルの作りで seccomp を通らず、決まった場所の外から呼べば SIGILL になる。ケーパビリティは、root で動かす場合だけ意味があり、自動のテストは普通のユーザーで動くため、外しても落ちない。root で起動したワーカーで、全て 0 になることを手で確かめた |
| ワーカー → 引き継いだ物（fd、環境変数、`/proc`、共有メモリ） | 残っている fd と、自分のメモリの全て | `.so` とワーカーの両方で、環境変数を空にし、通信路とイメージ以外の fd を閉じる。`openat` は全て断る（`ffi/worker.rs`、`worker/isolation.rs`） | `tests/worker.rs` の `the_worker_keeps_only_what_it_needs`、`tests/abi.rs` の `the_worker_inherits_nothing_from_the_caller`、`IsolationTest.php` | PHP の秘密は残っていなかった。残るのは `/dev/null`、通信路、読み取り専用のイメージ、`eventfd` だけ。イメージの中身は全て読める。JIT のコード領域は、他のプロセスとは共有しない |
| ワーカー ↔ 同じ UID の他のプロセス | シグナル、`ptrace`、`/proc/<pid>/mem` | ワーカーからのシグナルは、自分宛てだけ。`PR_SET_DUMPABLE=0` で、他からの読み書きを断る | `seccomp.rs` の `arguments_are_checked`、`tests/worker.rs` の `the_worker_keeps_only_what_it_needs` | 同じ UID のプロセスは、ワーカーを止められ、`.so`、ワーカー、イメージに書ければ中身も変えられる。起動から `PR_SET_DUMPABLE` までの短い間は守らない。同じ UID で信頼できない物を動かさない |
| アプリが外から受け取る値 → `.so` とゲストのシェル | コマンドの引数、環境変数、作業ディレクトリ、ファイルのパス | JSON の型、長さ、NUL、パスの形を検査。引数は配列のまま渡し、シェルを通さない。ファイル操作のパスは、固定のスクリプトに引数で渡す（`ffi/request.rs`、`worker/files.rs`） | `request.rs`、`tests/abi.rs` の `invalid_paths_do_not_reach_the_worker`、`tests/worker.rs` の `files_are_written_and_read`、`ExecTest.php`、`FileTest.php` | ホストのコマンドやパスには使わない。アプリが `sh -c` の文字列に値を埋め込めば、ゲストの中では任意のコマンドになる。`..` とシンボリックリンクはゲストが解決し、ゲストの中のどこでも指せる |
| 秘密（`env`、stdin、`writeFile` の内容）→ 例外とログ | 失敗を起こす入力 | `#[\SensitiveParameter]` で、トレースの引数を隠す。`.so` のエラーの文言に値を入れない（`php/src/`、`ffi/request.rs`） | `SecretsTest.php` | トレースには出なかった。コマンドの引数は秘密として扱わない。ゲストに渡した秘密はゲストのコードが全て読め、出力やエラーの文言に書ける |
| fork した子プロセス → 親のセッション | 親の `Session` をそのまま使う、破棄する | 起動したプロセスの番号を覚え、子からの使用を断る。子での破棄は fd を閉じるだけ（`ffi/worker.rs`、`session.rs`） | `SessionTest.php` の `testForkedChildCannotTouchTheSession` | 破れなかった。子が通信路の fd を持ち続けると、親が終わっても切断が伝わらず、VM は期限まで残る |
| セッション同士 | 別の VM の中の全て | VM ごとに別のプロセスとメモリ。`.so` は、セッションの間で共有する状態を持たない | `tests/vm.rs` の `sessions_in_threads_are_separate`、`SessionTest.php`、`FpmTest.php` | 直接の経路は見つからなかった。CPU、メモリの帯域、イメージのページキャッシュは共有するため、混み具合は互いに見える |
| イメージと設定ファイル | 登録名（アプリが外から受け取る場合）。イメージの中身 | 登録名だけを受け付け、パスは断る。通常のファイルだけを、読み取り専用で開く。大きさと erofs の印を検査（`ffi/images.rs`、`worker/block.rs`） | `images.rs`、`tests/abi.rs` の `images_are_chosen_by_registered_names` と `a_broken_image_registry_is_an_engine_error`、`block/tests.rs` | 登録名から他のファイルには届かなかった。**改ざんは検出しない**: 署名やハッシュは見ず、所有者と権限も調べず、シンボリックリンクはたどる。動いている間に書き換えると、ゲストに見える。壊れたイメージはゲストのカーネルが読むだけで、外には影響しない。書き込み権限は、置く側が守る（README） |
| 資源: メモリ | ゲストの使い切り、フォークボム。乗っ取ったワーカーの `mmap` など | ゲストの RAM とタスクの数の上限。`RLIMIT_DATA`。それに数えられないメモリを増やせないように、メインスレッドのスタックの伸び（`RLIMIT_STACK` = 0）、`mremap`、`mprotect`、`mmap` の場所の指定と「読み書きの両方」以外の権限を断つ（`worker/isolation.rs`、`seccomp.rs`） | `tests/vm.rs`、`LimitTest.php`、`seccomp.rs` の `protection_does_not_hide_memory_from_the_limit`、`the_whole_reservation_does_not_become_writable`、`the_main_stack_does_not_grow`、`page_tables_do_not_grow_without_limit`、`isolation.rs` の `limits_take_effect` | #100 で、乗っ取ったワーカーが `RLIMIT_DATA` に数えられないメモリとページテーブルを増やせる欠陥を直した。カーネルが管理に使うメモリ（ページテーブル、ソケットのバッファなど）は、今も数えられない。**乗っ取られたワーカーは、ページテーブルだけで `RLIMIT_DATA` と同じくらいまで使え、合わせて約 2 倍になる**（既定の 128 MB の設定で、`RLIMIT_DATA` 584 MiB に対し、合わせて約 1 GiB を測定。`vm.max_map_count` が小さければ、ページテーブルは減る）。確実に抑えるには、PHP ごと、コンテナなどの cgroup のメモリの上限の中で動かす。VM の数も制限しない。同時に開く数は、使う側が抑える |
| 資源: CPU と時間 | 終わらない計算、終わらない待ち | `.so` の期限と SIGKILL、ワーカー自身の期限、切断での終了。乗っ取りに備えて、`session_timeout_ms` + 60 秒でカーネルが SIGKILL を送るタイマーと、予備の `RLIMIT_CPU`。他のワーカーのタイマーを妨げないように、`RLIMIT_SIGPENDING` = 0（`ffi/worker.rs`、`worker/deadline.rs`、`isolation.rs`） | `tests/worker.rs` の `disconnection_ends_the_worker_in_every_state` と `the_session_deadline_ends_the_worker_in_every_state`、`isolation.rs` の `a_sleeping_worker_is_killed` と `limits_take_effect`、`seccomp.rs` の `queued_signals_do_not_block_other_workers`、`LimitTest.php` | 呼び出しの間と `close()` では、必ず止まる。呼び出しがない間と PHP が終わった後は、ワーカーが自分で終わる。**乗っ取られたワーカーは、切断と `idle_timeout_ms` を無視でき、`session_timeout_ms` を約 60 秒過ぎるまで残りうる。** その間は、CPU とメモリを上限まで使える。#100 で、乗っ取られたワーカーが、同じユーザーの他のワーカーの起動を失敗させられる欠陥を直した。同じユーザーの、ワーカー以外のプロセスがシグナルを溜めた場合は、今も `open` が `engine_error` になりうる。`session_timeout_ms` を、要るだけの長さにする |
| 資源: 出力、プロセス、ディスク | 終わらない出力、fork、大きなファイル | `output_limit_bytes`、コンソールの末尾だけの保存、`pids.max` とタスクの数、`RLIMIT_NPROC`、`RLIMIT_FSIZE`、`RLIMIT_CORE`（`ffi/session.rs`、`worker/handle.rs`、`vm.rs`、`isolation.rs`） | `tests/abi.rs` の `endless_output_is_cut_off`、`tests/vm.rs`、`LimitTest.php`、`FpmTest.php` の `testNothingIsLeftOnTheDisk` | 破れなかった。ゲストの変更はゲストの RAM だけに残る。ゲストの root が `pids.max` を外せることは §5.3 |
| 時間差の情報漏れ（Spectre、キャッシュ、時計） | ゲストの計算と、ナノ秒の時計 | JIT の、条件分岐と、無条件の分岐の直後の投機実行だけ（§5.4） | 検証器のテスト | **対象外。** 間接分岐の投機実行、別のプロセスや VM へのキャッシュの測定、SMT、電力などは防がない。ホストの CPU、カーネル、マイクロコードの対策に頼る。ワーカーのメモリに PHP の秘密を置かないことで、影響を減らす。秘密を扱う他のサービスと、同じ物理コアを分け合わない |
| 供給網 | unkernel、wabt、crates、CI の Actions、イメージの配布元 | unkernel、wabt、基本イメージは SHA-256 で、crates は `Cargo.lock` で、Actions は commit で固定。CI の権限は読み取りだけで、秘密を使わない（`kernel/pins.toml`、`images/fetch.sh`、`.github/`） | カーネルの部品の照合は `kernel/test.sh`。`images/fetch.sh` の照合、`--locked`、Actions の固定には、自動のテストなし | 守る処理を外す試験はしていない。固定した版が安全なことは確かめていない。unkernel はビルド済みの wasm を使う。ソースからビルドした物も x86_64 で同じ検査に通り、配布版との違いは比べた範囲で説明が付いたが、initrd の中の 3 つの ELF とソースの一致は未確認（`unkernel/README.md`）。検査用のイメージのうち、digest で固定した元のイメージは `ci/Dockerfile` とカーネルのビルドの物で、apt のパッケージは固定していない。脆弱性の自動の通知もない |

**組み合わせ**

- **カーネルを乗っ取った場合**: 任意のホスト関数を任意の順に呼べても、得られるのは、イメージの中身、時刻、乱数、`.so` へ返す偽の結果、自分の VM の停止まで。`.so` とワーカーが使うメモリは、上限の中に収まる。
- **ワーカーも乗っ取った場合**: 加えて、イメージの全体、ワーカーのメモリ、上限までのメモリと 3 スレッド分の CPU を使え、切断と `idle_timeout_ms` を無視できる。`session_timeout_ms` の約 60 秒後には、カーネルが止める。PHP のメモリ、ファイル、ネットワーク、他のプロセスには届かない。その先へ進むには、許可リストの中のホストのカーネルの欠陥か、`.so` の解読の欠陥が要る。

### seccomp の許可リスト

下の物以外は、番号が何であっても、ワーカーのプロセス全体を終わらせる（`KILL_PROCESS`。`.so` は `engine_error` にする）。別の CPU の呼び出し（x86_64 の `int 0x80`）と x32 ABI も同じ。フィルターは、外部の crate を使わず、小さな BPF を自作する。

| 用途 | システムコール（引数の条件） |
| --- | --- |
| 待機、スレッド間 | `poll`（x86_64 だけ）、`ppoll`、`futex`（待つ、起こすだけ）、`sched_yield`、`restart_syscall`、`eventfd2`、`read`、`write`、`close` |
| 通信路 | `recvfrom`、`sendto`（fd 3 だけ、宛先なし、`MSG_DONTWAIT` と `MSG_NOSIGNAL` だけ） |
| イメージ | `pread64`（fd 4 だけ） |
| メモリ | `mmap`（非共有で、ファイルなし、場所の指定なし。権限は「読み書きの両方」だけ）、`munmap`、`madvise`（`DONTNEED`、`HUGEPAGE`）、`brk` |
| 時計、乱数 | `clock_gettime`（実時間と単調時計）、`getrandom` |
| trap、異常終了 | `rt_sigreturn`、`rt_sigaction`、`rt_sigprocmask`、`sigaltstack`、`getpid`、`gettid`、`tgkill`（自分だけ）、`writev`（stderr だけ）、`exit_group` |
| その他 | `fcntl`（`F_GETFD` だけ。最適化しないビルドの標準ライブラリが使う） |
| 断って続ける | `openat` は `EACCES` を返す。glibc の malloc が、無くてもよい設定を動作中に読みに行くため。`mremap` と `mprotect` は `ENOMEM` を返す。glibc は、大きな `realloc` を、新しい確保と複写で続ける。`mprotect` は、動作中には使わない（下記） |

- メモリの権限は、適用の前に全て決める。タスクのスタックは、上限の数（192〜576 個）だけガード付きで作っておき、使い回す。返すときに中身を捨てるため、前のタスクの中身は残らず、触れるまでメモリも使わない。ただし、ホストが `vm.overcommit_memory` = 2 なら、触れなくても全てのスタックの分（120〜360 MiB）が、確保できる量から引かれる。glibc の malloc は、スレッドごとの領域を `mprotect` で広げるため、起動の始めに `M_ARENA_MAX` = 1 にして、全てのスレッドで 1 つの領域を使う。このため、JIT なしの Python の整数計算が 5〜10% ほど遅くなった（x86_64。JIT ありでは、はっきりした差はない。詳しい理由は未確認）。
- 新しいスレッドは、適用の前に動き始めていること。適用の後は、スレッドを作ることも、1 つだけ終わらせることもできない。
- seccomp を使えない環境（カーネルやコンテナの設定で禁止されている場合）では、VM を動かさずに `engine_error` にする。無効にする設定は設けない。

### コマンド実行の流れ

1. ワーカーがカーネルを起動し、ゲストの vsock ポート 1022（unkernel のセッションサービス）に接続する。
2. 引数・環境変数・作業ディレクトリ・ユーザーを OPEN フレームで送り（ユーザーを省略すると root になるため、必ず送る）、stdin を流す。
3. stdout / stderr / 終了状態を別々のフレームで受け取る。背景のプロセスが stdout を開いたまま残っても、出力が 50 ms 途切れるか、終了後の出力が 1 MiB を超えると、終了状態が届く。ごく短い間隔で少しずつ書き続ける場合は届かないことがあり、`timeout_ms` で止まる。
4. VM はセッションを閉じるまで使い回す。複数の実行の間で、ファイルと残っているプロセスは引き継がれる。
5. ファイルの読み書きは、セッションプロトコルに専用の機能がないため、ゲスト内でシェルの定型手順を実行して行う（unkernel の `js/core/guest-files.ts` と同じ方式）。
6. PHP とワーカー間の通信は、逐次の入出力を流せるフレーム形式にする（v0.2.0 で API として公開する）。通信路には、後から別プロセスへ渡せる Unix ソケット (socketpair) を使う。

go-linux の `internal/session` と `internal/vsock`、`internal/kernel` が移植の手本になる（MIT）。

### ワーカーが用意するホスト機能

カーネルの import は全て用意しないと起動しない。

- 実装するもの: WASI（時計、乱数、コンソール、`poll_oneoff`、initrd）、`wasm_switch_to`、block、vsock、割り込み通知 (`wasm_host_irqs`)。
- それ以外のデバイスは、初期化関数が `-ENODEV` を返す。
- 待機中の `poll_oneoff` は、タイマー、割り込み、通信路のどれでも解除できるようにする。
- タスクごとのホスト側スタックにはガードページを付ける。
- ページサイズは実行時に取得し、4 KiB 以外の環境では起動時に明示的なエラーにする。

## 5. 仕様

### 5.1 C ABI

JSON だけではバイナリの stdin / stdout を表現できない（UTF-8 のみ）ため、**メタデータは JSON、バイト列は長さ付きバッファ**に分ける。

```c
typedef struct sandbox_session sandbox_session;  /* 不透明型。1 つが 1 VM */
typedef struct sandbox_result  sandbox_result;   /* 不透明型 */

const char* sandbox_version(void);               /* 静的領域。解放不要 */
uint32_t    sandbox_abi_version(void);

/* 以下の sandbox_result* は NULL を返さない。失敗も result として返す */
sandbox_result* sandbox_open(const char* config_json, size_t config_len,
                             sandbox_session** out);   /* 失敗時 *out = NULL */
sandbox_result* sandbox_exec(sandbox_session*,
                             const char* request_json, size_t request_len,
                             const char* stdin_data,   size_t stdin_len);
sandbox_result* sandbox_write_file(sandbox_session*,
                             const char* path, size_t path_len,
                             const char* data, size_t data_len);
/* 内容は sandbox_result_stdout で受け取る */
sandbox_result* sandbox_read_file(sandbox_session*,
                             const char* path, size_t path_len, size_t max_bytes);
void sandbox_close(sandbox_session*);            /* NULL 可。VM を破棄する */

/* 返るポインタは sandbox_result_free まで有効 */
const char* sandbox_result_meta(const sandbox_result*, size_t* len);  /* JSON */
const char* sandbox_result_stdout(const sandbox_result*, size_t* len);
const char* sandbox_result_stderr(const sandbox_result*, size_t* len);
void sandbox_result_free(sandbox_result*);       /* NULL 可 */
```

1 つのセッションを複数スレッドから同時に使うことはできない。

- バイト列も `char*` + 長さで受け渡す。PHP の FFI は、文字列を `uint8_t*` に直接渡せないため。長さ 0 のときも、返るポインタは NULL にしない。
- `sandbox_close` はワーカーを終了させ、回収まで待って戻る。`close` 後のポインタの使用は未定義で、PHP 側で防ぐ。`sandbox_exec` とファイル操作は、`session` が NULL なら `invalid_request` を返す。
- C ヘッダーは `cbindgen` で生成する。FFI はプリプロセッサに対応しないため、先頭の `FFI_SCOPE` と `FFI_LIB` 以外の指令を含まない FFI 用ヘッダーも別に生成し、両者の一致を CI で確認する。
- 公開関数は全て `catch_unwind` で包み、panic を `engine_error` に変換する。panic が PHP 側へ伝わらないようにするため、`panic = "abort"` は使わない。値を返せない関数は何も返さずに終わり、結果を読む関数は空のバイト列を返す。セッションを使う処理の途中なら、VM を破棄する。panic の内容と場所は、Rust の標準の処理が PHP の stderr に書く（FPM では、設定によってログに入る）。`.so` の欠陥を調べる手掛かりになるため、止めない。
- FFI 用ヘッダーでは、`sandbox_result_meta` / `stdout` / `stderr` の戻り値から `const` を外す。PHP の FFI は、戻り値の `const char*` を最初の NUL までの文字列に変えてしまい、バイト列を受け取れないため。
- `.so` が確保したメモリは、必ず `.so` の解放関数で解放する。

**`sandbox_open` の設定**

| フィールド | 既定値 | 内容 |
| --- | --- | --- |
| `image` | 基本イメージ（設定ファイルの `default`） | イメージの登録名。パスは受け付けない（§5.2） |
| `memory_limit_mb` | 128 | ゲストの RAM。カーネルとファイル変更分を含む。64〜2048 |
| `boot_timeout_ms` | 5000 | `sandbox_open` の期限。`/work` の用意までを含む |
| `session_timeout_ms` | 600000 | セッション全体の期限。超えたら VM を破棄する |
| `idle_timeout_ms` | 120000 | 最後の呼び出しの完了からこの時間が経ったら VM を破棄する。呼び出しの間は数えない |
| `io_timeout_ms` | 5000 | ファイル操作 1 回の期限 |
| `jit` | `false` | JIT を使う（§5.4） |

**`sandbox_exec` のリクエスト**

| フィールド | 既定値 | 内容 |
| --- | --- | --- |
| `command` | 必須 | 文字列の配列。シェルは介さない |
| `env` | `{}` | ホストの環境変数は一切引き継がない |
| `cwd` | `/work` | |
| `user` | `user` (uid 1000) | root は明示した場合だけ |
| `timeout_ms` | 5000 | この実行の期限（実時間） |
| `output_limit_bytes` | 8 MiB | stdout と stderr の合計 |

- 未知のフィールドと範囲外の値は `invalid_request` にする。期限に 0（無期限）は指定できない。期限はどれも 1 から 86400000（1 日）、`output_limit_bytes` は 1 から 1073741824（1 GiB）の整数とする。
- 期限は、呼び出しの始まりから単調に進む時計 (`CLOCK_MONOTONIC`) で数える。時刻の変更には影響されず、ホストのサスペンド中は進まない。フレームが届き続けている間も確かめる。過ぎた後は、ワーカーを SIGKILL して回収を待つだけにし、それも 2 秒で諦めて戻る（`close` も同じ）。
- 出力の合計が `output_limit_bytes` ちょうどなら成功とし、1 バイトでも超えたら `output_limit` にする。
- 引数、環境変数、`cwd` の合計は 64 KiB 未満（セッションプロトコルの上限）。項目ごとの見出し 3 バイトなども含めて数える。
- 実際の期限は、指定値とセッションの残り時間の短い方。どちらで切れたかを `error.code` に入れる（前者は `timeout`、後者は `session_timeout`）。`sandbox_open` も同じ。

**ファイル操作**

- 絶対パスだけを受け付け、通常ファイルだけを扱う。`user` は `exec` の既定と同じ。
- パスは UTF-8 で、全体は 4095 バイト、`/` で区切った名前は 255 バイトまで。相対パス、空、NUL を含む物、`/`、`/.`、`/..` で終わる物は `invalid_request` にする。パスはデータとして渡し、シェルに解釈させない。
- `write_file` は、親ディレクトリを作り (権限 755)、同じディレクトリの一時ファイルに書いてから置き換える。途中の内容は見えず、失敗したら元のファイルのまま残る。書けた量も確かめる。
  - 新しいファイルの権限は 644。置き換えるときは元の権限の下位 9 ビットを引き継ぐ。持ち主は `user` になり、ハードリンクの他の名前は元の内容のまま残る。
  - `user` が書けない既存のファイルは、ディレクトリに書けても置き換えない。
  - シンボリックリンクには書かず、`not_regular_file` にする。親ディレクトリまでのリンクは辿る。
  - 大きさの上限は設けない。ゲストの RAM に入らなければ `no_space` になる。
- `read_file` は、`max_bytes` を超えたら `file_error` (`too_large`) とし、途中までの内容は返さない。シンボリックリンクは指す先を読む。上限はゲストが伝える大きさに頼らず、ワーカーと `.so` がそれぞれ受け取った量で守る。
- `error.code` の決め方:

| `code` | 条件 |
| --- | --- |
| `not_found` | ファイルがない、リンク先がない、パスの途中がディレクトリでない |
| `permission_denied` | `user` に権限がない。読み取り専用の場所を含む |
| `not_regular_file` | ディレクトリ、FIFO、デバイスなど（開かずに断る）。書き込みではシンボリックリンクも含む。`/sys` の一部のように、通常のファイルに見えて読めない物と、マウント先になっていて置き換えられない物も含む |
| `no_space` | 空き容量が足りず、全てを書けなかった。ゲストのメモリが足りず、手順を動かせないときも含み、読み込みでも起きる |
| `too_large` | `max_bytes` より大きい |

- ゲストのシェルや `cat` が壊されている、手順の途中で止められたなど、上のどれでもない失敗は `engine_error` とし、VM を破棄する。
- `open` 時に、`user` が書き込める `/work` を用意する。できなければ `engine_error` にする。

**結果のメタデータ**

```json
{
  "status": "exited",
  "exit_code": 0,
  "signal": null,
  "duration_ms": 180,
  "session_alive": true,
  "error": null
}
```

失敗時の `error` は次の形にする。

```json
{ "code": "not_found", "message": "..." }
```

| `status` | 意味 | PHP での扱い |
| --- | --- | --- |
| `ok` | `open`、ファイル操作の成功 | 戻り値 |
| `exited` | コマンドが終了した。`exit_code` が 0 以外でもこれ | 戻り値 |
| `signaled` | ゲスト内でシグナルにより終了（OOM kill を含む） | 戻り値 |
| `start_failed` | コマンドがない、ユーザーがいないなどで開始できない | `CommandStartException` |
| `file_error` | ファイル操作の失敗。`not_found` / `permission_denied` / `not_regular_file` / `no_space` / `too_large` | `FileException` |
| `timeout` | 期限超過（`open` とファイル操作を含む）。それまでの出力は返す | `TimeoutException` |
| `output_limit` | 出力上限超過。上限までの出力は返す | `OutputLimitException` |
| `session_closed` | VM が既にない。`idle_timeout` / `session_timeout` / `worker_died` | `SessionClosedException` |
| `invalid_request` | 入力の誤り | `InvalidArgumentException` |
| `engine_error` | カーネルパニック、プロセス数の上限の超過、ゲストの電源断、ワーカーの異常終了など | `EngineException` |

- 例外からも、途中までの出力、`error`、`session_alive` を取得できるようにする。
- **`timeout`、`output_limit`、`engine_error` のときは、必ず VM ごと破棄し、`session_alive` を `false` にする。** 終了シグナルは直接の子プロセスにしか届かず、コマンドだけを確実に止められないため。VM を残したい場合は、ゲストの `timeout` コマンドで内側に短い期限を付ける。
- コマンドが正常に終了しても、背景で起動したプロセスは VM に残る。終了後の stdout と stderr への出力は捨てられ、書いたプロセスは SIGPIPE を受ける。

真偽値だけの結果は「コマンドの失敗」と「基盤の失敗」を区別できないため設けない。

### 5.2 PHP API

```php
$session = Sandbox::open(new Config(image: 'python', memoryLimitMb: 256));
try {
    $session->writeFile('/work/main.py', $code);
    $result = $session->exec(['python3', '/work/main.py'], stdin: $bytes, timeoutMs: 10000);
    $result->exitCode;
    $result->stdout;                       // バイナリセーフ
    $report = $session->readFile('/work/report.json');
} finally {
    $session->close();                     // __destruct でも閉じる
}

// 1 回だけ使う場合の近道。実行後に VM を破棄する
$result = Sandbox::run(['uname', '-a']);
```

主なシグネチャ:

```php
Sandbox::open(?Config $config = null): Session
Sandbox::run(array $command, string $stdin = '', ?Config $config = null, array $env = [], int $timeoutMs = 5000): Result
Session::exec(array $command, string $stdin = '', array $env = [], string $cwd = '/work', string $user = 'user', int $timeoutMs = 5000, int $outputLimitBytes = 8388608): Result
Session::writeFile(string $path, string $data): void
Session::readFile(string $path, int $maxBytes = 8388608): string
Session::close(): void   // 何度呼んでもよい。以後の操作は SessionClosedException
// Result: stdout, stderr, exitCode, signal, durationMs
```

- **ファイルの場所**: ワーカーと基本イメージは `.so` と同じディレクトリから探し、環境変数や PATH では探さない。`.so` の場所は、FFI 用ヘッダーの生成時に絶対パスで埋め込む。
- **ヘッダーの場所**: preload されたスコープ (`FFI::scope()`) を使い、なければパッケージの `lib/php_linux_sandbox.ffi.h` を `FFI::load()` で読む。`lib/` 以外に置くときは `ffi.preload` で指定する。独自の設定項目や環境変数は設けない。
- **イメージの登録**: 使えるイメージは、`.so` と同じディレクトリの設定ファイルに名前とパスで登録する。`.so` が照合し、未登録の名前は `invalid_request` にする。
  - 設定ファイルは `php-linux-images.json` で、`{"default": "alpine", "images": {"alpine": "alpine.erofs"}}` の形にする。相対パスは設定ファイルのあるディレクトリから数える。`image` を省略すると `default` の名前を使う (`install.sh` は基本イメージの `alpine` にする)。
  - 登録名は、英小文字、数字、`.`、`_`、`-` だけの 64 文字までで、先頭は英小文字か数字。パスや空の文字列は `invalid_request`、設定ファイルやイメージを読めないときは `engine_error` にする。
  - `.so` がイメージを読み取り専用で開き、fd でワーカーに渡す。ワーカーはファイルを開かない。中身の検査はワーカーが行う。
- **版の照合**: 起動時に ABI の版と、`.so`・ワーカー間のプロトコルの版を照合し、違えば `engine_error` にする。
- 結果は PHP の文字列へコピーし、`finally` で直ちに `sandbox_result_free` を呼ぶ。`CData` は利用者に渡さない。
- **FFI の有効化**: `ffi.enable` の既定値は `preload` で、SAPI が `cli` の場合を除き、FFI は preload したコードからしか使えない。
  - FFI を呼ぶ PHP クラスを全て preload の対象にし、束縛は `FFI::scope()` で取得する。クラスは `opcache.preload`、`.so` は `ffi.preload` で読み込み、両方を設定する。FrankenPHP では `ffi.preload` が効かない。読み込んだヘッダーの一覧はスレッドごとにあり、起動時のスレッドの分しか作られないため（1.14.3、PHP 8.3.38 と 8.6.1 で確認）。スレッドごとに、preload したクラスが `lib/` のヘッダーを `FFI::load()` で読む。FPM を root で起動すると `opcache.preload_user` が必須になり、その構成では preload の中で `FFI::load()` を使えないため。
  - `opcache.preload` は 1 ファイルしか指定できないため、アプリの preload からも `require` できる `php/preload.php` を同梱する。先に読み込まれていたクラスは、読み直さない。
  - どちらも `php.ini` で指定する。プール設定の `php_admin_value` は、preload の後に働くため効かない。
  - `ffi.enable=true` は全スクリプトに FFI を開放するため推奨しない。
- **セッションの分離**: `Sandbox::open()` は毎回、新しいワーカープロセスと VM を作る。VM の共有プールや、ID で既存の VM を探す機能は設けない。
  - `Session` の clone と serialize は禁止する。
  - `open()` した PHP プロセスの ID を記録し、fork した子プロセスから使われたら例外にする。子プロセスで破棄されたときは通信路の fd を閉じるだけにし、親の VM には触れない。
  - 利用者やジョブごとに `open()` し、singleton や static 変数に入れないことを文書に明記する（Octane、Swoole、キューのワーカー）。
- **長いセッション**: エージェントでの利用は数分以上続くため、CLI やキューのワーカーを基本とする。セッションはリクエストをまたげない。
- **呼び出し中の占有**: 呼び出しは同期で、実行中は PHP-FPM のワーカー、FrankenPHP のスレッド、Swoole のプロセス全体が塞がる。非同期 API は v0.1.0 に含めない。同時実行数の上限は、利用側の設定とキューで管理する。
- **PHP 側の期限**: `max_execution_time` は、Linux の NTS では CPU 時間、ZTS では実時間で数える。`.so` を呼ぶ間は `set_time_limit(0)` で止め、結果を受け取ってから元の値に戻す（始めから数え直しになる）。止めないと、`exec` の途中で過ぎたときに、結果のメモリが残るか、PHP 8.5 以上では PHP ごと SIGSEGV で落ちる（8.5.14 と 8.6.1 の NTS と ZTS で確認。FFI の呼び出し中の時間切れで起き、このライブラリがなくても再現する）。`disable_functions` や `php_admin_value` で止められないときは、そのまま呼ぶ。このとき、`fatal_error_backtraces=0`（PHP 8.5 で加わった設定）にすれば落ちず、普通の致命的エラーになる（8.6.1 の ZTS の FPM と `php_admin_value`、8.5.14 と 8.6.1 の NTS の CLI で、どちらも確認）。利用者の他のエラーの表示も変わるため、ライブラリからは変えず、README で案内する。時間切れの後の shutdown 関数には PHP が制限をかけないため、そこでは戻さない。結果を写す途中で `memory_limit` を超えたときも戻らず、残りの shutdown 関数には制限がかからない。FPM の `request_terminate_timeout` は VM の期限より長くする。`.so` は `EINTR` で再試行する。
- 対象は PHP 8.3 以上、NTS / ZTS 両対応。公式の Docker イメージで、8.3〜8.6 の NTS と ZTS の CLI、8.5（NTS）と 8.6（ZTS）の FPM を確かめる（`ci/php-docker.sh --php <版>`、`heavy.yml` の `php`）。aarch64 では 8.5（NTS）と 8.6（ZTS）だけにする。PR ごとの CI は 8.3（NTS）だけで動かす。FrankenPHP の worker モードは、公式イメージの 1.14.3（PHP 8.3.38 と 8.6.1）で、x86_64 と aarch64 の両方で確かめる（`ci/php-docker.sh --frankenphp <版>`、`heavy.yml` の `frankenphp`）。
- **FrankenPHP の強制停止**: ワーカーの始め直しで 6 秒を過ぎたリクエストは、FrankenPHP が PHP の時間切れの印を直接立てて止める。`set_time_limit(0)` では防げない。`.so` の呼び出し中なら、VM は閉じるが、結果 1 つがプロセスが終わるまで残る。PHP 8.5 以上では、上と同じ PHP の欠陥で、プロセスごと SIGSEGV で落ちる（8.6.1 で確認。8.3.38 では落ちない）。`fatal_error_backtraces=0` にすれば、普通の致命的エラーになる。README で案内する。SIGTERM での終了では、34 秒の `exec` も終わるまで待つことを確かめた。
- **スレッド**: `.so` は、プロセス全体で共有する状態も、スレッドに紐づく状態も持たない。セッションは `open()` ごとに別の領域にあり、PHP の側の static 変数（`.so` の束縛と、閉じていない物の一覧）は、ZTS ではスレッドごとに分かれる。

### 5.3 リソース制限

| 対象 | 手段 |
| --- | --- |
| 時間 | `.so` が期限を監視し、超えたらワーカーを SIGKILL して回収する |
| メモリ | 領域ごとに固定の上限を設ける: ゲスト RAM + タスクのスタック + JIT のコード領域 + 固定分。ワーカーの RSS の上限は、JIT なしで `memory_limit_mb` + 64 MB、JIT ありで + 160 MB（内訳は §5.4）とし、フォークボムと RAM の枯渇のテストで確かめる（JIT なしの実測では + 20 MB まで） |
| ゲストのメモリの枯渇 | ゲストの OOM killer が大きなプロセスを止める。下記の「ゲストのメモリの枯渇」 |
| フォークボム | プロセスとスレッドの数に上限を設け、超えたら VM を破棄する。下記の「プロセス数の上限」 |
| CPU | ゲストの実行はホストの 1 スレッドまで。使う量は実時間の期限で止める。期限はワーカー自身が守るため、乗っ取られた場合に備えて、`session_timeout_ms` + 60 秒で SIGKILL を送るタイマーを、seccomp の前にカーネルに置く（作れなければ `engine_error`）。seccomp の後は、止めることも延ばすこともできない。`RLIMIT_CPU`（`session_timeout_ms` × 3 スレッド + 60 秒ほど）は予備 |
| メモリの rlimit | 内訳を足して決める。`RLIMIT_DATA` = ゲスト RAM + タスクのスタック + 固定分 256 MiB。`RLIMIT_AS` は下げない（今ある割り当てだけを数えるため、ページテーブルの量は抑えられない）。タスクのスタック = カーネルのタスク数の上限 × 640 KiB（120〜360 MiB）。JIT ありでは、`RLIMIT_DATA` に 32 MiB を足す（§5.4） |
| その他の rlimit | `RLIMIT_CORE` = 0、`RLIMIT_FSIZE` = 0、`RLIMIT_STACK` = 0（メインスレッドのスタックは `RLIMIT_DATA` に入らないため、先に 1 MiB まで伸ばしてから、伸びなくする）、`RLIMIT_SIGPENDING` = 0（溜めたシグナルは、同じユーザーの全てのプロセスで数える。使い切って、他のワーカーのタイマーを作れなくすることを防ぐ。このワーカーのタイマーの分は、先に確保してある）、`RLIMIT_NOFILE` = 64（使うのは vsock の 16 接続を含めて 23）、`RLIMIT_NPROC` = 0（スレッドを作り終えた後にかけ、プロセスとスレッドを増やせなくする。root には効かないため、seccomp でも断る） |
| 巨大ファイル | ゲストの変更はゲスト RAM 上のみ。ホストのディスクは使わない |
| 巨大出力 | `output_limit_bytes` で打ち切る |
| VM の破棄漏れ | 下記の「破棄漏れへの対策」 |

**プロセス数の上限**

要求されたコマンドが使えるプロセスとスレッドは、合わせて `memory_limit_mb` × 2、最大で 512（64 MiB で 128、128 MiB で 256、256 MiB 以上で 512）。終わったまま回収されていないプロセスも数える。うち 5 個は VM 自身が使う（init、kwbox の hotplug、コンソールのログインシェル、セッションサービスと、コマンドごとの 1 個）。設定項目は設けない。

- **数の理由**: ゲストのカーネルには、ユーザーごとに RAM 1 MiB につき約 4 つの上限が元からある（64 MiB で 245、128 MiB で 497）。先にそちらへ届くと、VM が残ったまま fork だけが失敗し続け、フォークボムが `exited` で終わることもあるため、その半分にする。512 で止めるのは、CPU が 1 つでそれ以上の並列に利点がなく、スタックの上限を小さく保つため。128 MiB の VM で 200 段のパイプライン、100 並列の `xargs`、Python の 200 スレッド、512 MiB で Python の 100 プロセスが動くことを確かめた。
- **数え方**: ゲストの cgroup (`pids.max`) に数えさせる。セッションサービスだけでなく、init とその子も全て入れる。ログインシェルは `user` で動いて `~/.profile` を読み、終わると init が作り直すため、外に残すと、root でなくてもそこから上限なしで増やせる。サービスが入ったことを確かめ、入っていなければ `open` を失敗させる。超える fork をカーネルが断ってコンソールに書いた時点で、ワーカーが VM を止める。ホストからは、終わって回収を待つプロセスと、まだ動いていないプロセスが見えないため、スタックの数だけでは足りない。
- **ゲストの root への備え**: root は cgroup の上限を外せる。基本イメージの `user` も、`sudo` で root になれば同じ。そのため、ワーカーもスタックを使うときに数え、カーネル自身のスレッドなどの 64 を足した数を超えたら VM を止める。
- **ゲストの root に残ること**: 次の場合は、フォークボムでも `engine_error` にならないことがある。スタックの数の上限と期限は外せないため、ワーカーの RSS の上限は変わらない。
  - `dmesg -n 1` でコンソールの出力を止めると、ワーカーは fork が断られたことに気付かず、期限まで続いて `timeout` になる。
  - `pids.max` を `max` にすると、スタックを持つプロセスが増えればワーカーの上限で `engine_error` になる。終わって回収を待つプロセスが多いと、先にカーネルの上限で fork が失敗し、`timeout` か、VM が残ったまま `exited` (終了コード 2) になる。

**ゲストのメモリの枯渇**

- `memory_limit_mb` の下限は 64 とする。基本イメージは 24 MiB でも起動し、20 MiB では起動しない。64 では、起動した後に約 40 MB が空く。
- 結果は、コマンド自体が止められれば `signaled`（VM は使い続けられる）、その子が止められればコマンド次第、セッションサービスが止められるかカーネルパニックになれば `engine_error`。ファイルで埋めた場合は、プロセスを止めても空かないため `engine_error` になる。
- 何もしないと、このカーネルでは OOM killer が動かず、期限まで止まることが多い。メモリが尽きたときのプログラムの読み直しが、他のプロセスがメモリを要求するまで待ち続けるため。起動時に、1 秒ごとに 1 MiB を使ってすぐ返すプロセスを、ゲストに root で 1 つ残して防ぐ（待機中の CPU は約 0.3%）。ゲストの root はこれを止められるが、期限では必ず止まる。

**破棄漏れへの対策**

上から順に働き、どれかが漏れても次で止まるようにする。

1. **明示的な破棄**: `close()`。
2. **オブジェクトの破棄**: `__destruct`。
3. **リクエスト終了時**: `register_shutdown_function` で、開いたままのセッションと、受け取って写し終えていない結果を全て閉じる。致命的エラーでは `finally` と `__destruct` が実行されず、FPM ではプロセスが次のリクエストに使われて 4 も働かないため必要（ワーカーが残ることを実測した）。
   - **一覧の持ち方**: `Session` ではなく、その中の `.so` のポインタを持つオブジェクトを、強い参照で持つ。`Session` を持つと `__destruct` が動かない。`WeakMap` は使ってはいけない。致命的エラーの後は、PHP が `__destruct` を呼ばずにローカル変数を片付け、閉じる前に一覧から消えるため。特定の版の問題ではなく、8.3.6（Ubuntu）、8.3.38、8.5.14 の `memory_limit` のエラーで確認した。
   - **リクエストごとに動かない環境**: Swoole、RoadRunner、キューのワーカー。1、2、5 に頼る。FrankenPHP の worker モードも同じで、ワーカーのスクリプトが終わるときにだけ動く。1.14.3（PHP 8.3.38 と 8.6.1）の結合テストで、次を確かめた。
     - リクエストの終わりに参照がなくなる物は、どの終わり方でも閉じる。循環参照の中にある物は、GC が動くまで残る。
     - `register_shutdown_function` で `close()` する書き方は、FPM では働くが、ここでは漏れの原因になる。登録した関数はスクリプトが終わるまで動かず、`Session` を持ち続けるため、リクエストのたびに VM が増える。`finally` での `close()` を README で案内する。
     - static 変数に残した物は、正常な終わりと捕まえていない例外（`Error` を含む）では残り、同じスレッドの次のリクエストから使える。`exit()`、致命的エラー、時間切れ、スクリプトの終わり、管理 API による始め直しでは、スクリプトが終わるため閉じる。
     - 残した物は 5 で終わる。回収は、次にそのセッションを使うか手放すときで、それまではゾンビになる。
   - **VM が残り、5 で止まる場合**: shutdown 関数かデストラクターが致命的エラー、例外、`exit()` で終わり、PHP が残りを呼ばないとき（先に登録された関数の失敗、その中で開いたセッションを含む。正常なリクエストの後でも起きる）。古い PHP（8.3.14 で確認）で、再帰が `memory_limit` を使い切ったとき。
   - **結果が残る場合**: `max_execution_time` を止められない環境（§5.2 の「PHP 側の期限」）だけで起きる。`.so` の関数が戻った直後、PHP がポインタを受け取る前に時間切れのエラーが起きると、VM は閉じるが、その結果 1 つはプロセスが終わるまで残る。実時間で数える ZTS で起きやすい（FrankenPHP で、3 MB の出力なら 1 回に約 2.9 MB）。これも直すには、結果を `.so` の側でもセッションに結び付ける必要があり、C ABI の変更になるため行わない。
4. **PHP プロセスの終了**: ワーカーが通信路の切断を検知して終了する。`PR_SET_PDEATHSIG` は、親プロセスではなく起動したスレッドの終了で届き、ZTS や FrankenPHP で誤って働くため使わない。他のワーカーが通信路を引き継いで切断が伝わらなくなるのを防ぐため、`.so` が開く fd には全て close-on-exec を付ける。fork した子プロセスが通信路を持ち続ける場合は、5 で止まる。
5. **期限**: `idle_timeout_ms` と `session_timeout_ms` はワーカー自身が、カーネルとは別のスレッドで監視して終了する。PHP 側の状態にも、ゲストの状態にも依存しない。4 と 5 はワーカーが乗っ取られていないことが前提で、乗っ取られた場合は、`session_timeout_ms` の約 60 秒後にカーネルが止める（§5.3 の「CPU」）。待つのは要求の間だけで、理由は通信路と終了コードの両方で伝える。起動したのに設定が届かないときは、60 秒で終了する。

自分で終了したワーカーは、`.so` が次の呼び出し時に回収する。停止には pidfd を使い、再利用された PID を誤って止めないようにする。このため、ホストには Linux 5.4 以上が要る。他のコードに先に回収されていてもエラーにしない。

### 5.4 JIT

**接続方法**: カーネルはゲストの実行を `kw_run`、アドレス空間の変更を `kw_set_pgd`、`kw_flush_tlb_all`、`kw_flush_tlb_range` で行う。wasm2c の変換後はどれも普通の C 関数なので、ビルド時に定義を改名し、JIT 側の関数に差し替える（同じファイル内からも呼ばれるため、リンカの置き換えでは漏れる）。フラッシュと `kw_set_pgd` は、元の関数と JIT の両方を呼ぶ。排他モニタは、固定した版のカーネルが `kw_run` の前に解除しているため、差し替えた関数では触らない。go-linux は別のカーネルビルドを使うため、接続部分は流用できない。kwemu 自身の JIT は使わない (`kw_host_jit_caps` は 0)。

**動作**: 変換できる命令は機械語で実行し、未対応の命令は元の `kw_run`（kwemu）に任せる。対応命令が少ない段階でも正しく動くため、段階的に実装できる。

**実行ループ**（`crates/sandbox-jit/src/engine.rs`）:
- **ブロックの連結**: 直接の分岐は、行き先の機械語が見つかった時に連結の表につなぎ、次からは直接飛ぶ。間接分岐（BR、BLR、RET）は、番地とページの版で引くジャンプキャッシュから行き先を見つける。どちらも実行ループに戻らない。後方と別のページへの連結と間接分岐では割り込みを確かめ、命令数の上限はブロックごとに引くため、つないだ輪も必ず止まる。
- **古いコードを動かさない**（`versions.rs`）: 仮想ページの、コードの内容ごとに「版」の番号を付け、ブロックは版に属する。機械語が進めるのは、内容の版が分かっているページの、その版のブロックだけ。ページは、ページテーブルをたどって実行できることを確かめ、実行した印を付け、内容を前の写しと比べたときに、分かっている物になる。次のどれかが起きたら、全てのページを「分からない」に戻し、別のページへの連結を外す。同じ内容に戻れば、1 ページに 1 度比べ直すだけで、変換し直さずに使える。
  - 全体か範囲のフラッシュと `kw_set_pgd`。貼り替え、権限の変化、カーネルの書いたコードは、これで見える。範囲のフラッシュでも全て戻すのは、同じページを指す別の番地にも効かせるため。
  - kwemu が、実行したページに書く（別名からの書き込みを含む）とき。kwemu は書いた番地を教えないため、任せる前に命令とレジスタから求め、求められなければ書くと見なす。
  - IC IVAU。
  - 今のページテーブルでは読めない所を kwemu が動かしたときと、別のメモリに移ったとき。

  版の番号は、機械語の領域、ブロックの記録、版のどれかが一杯になって全て捨てるまで、使い回さない。
- **フラッシュせずに書き換えたコード**: JIT の有無で動きが違いうるのは、実行済みのコードをカーネルが書き換え、フラッシュも IC IVAU もしないうちだけ。例えば、動かした関数の上に `read(2)` で別のコードを読み込み、IC IVAU をせずに呼ぶと、前の命令が動くことも、新しい命令が動くこともある。JIT はブロック（多くて 64 命令）をまとめて変換するため、分岐や中断でまだ動いていない続きも、実行済みに含める。実行済みとは、前に 1 度でも動いた所を指し、動いてから書き換えるまでの間にフラッシュがあっても変わらない。このとき kwemu では新しい命令が動いても、JIT では前の命令が動きうる。書き換えた後に IC IVAU かフラッシュをすれば、必ず新しい命令が動き、結果は一致する。同じページでも未実行の所は、動かす前に今のメモリと比べるため、IC IVAU がなくても新しい命令が動く。ゲスト自身のストアは、すぐに見える。
- **TLB**（`tlb.rs`）: 1,024 組 × 2 で、読み込み用と書き込み用のタグを分けて持つ。機械語で外れたら、実行ループがページテーブルをたどって補充し、同じ命令からやり直す。入れるのは、kwemu がフォールトにしないと確かめた向きだけで、書き込み用には、書き込み済みのビットも要る。フォールト、ページをまたぐアクセス、上位バイトにタグのある番地は入れず、その命令を kwemu に任せる。フラッシュと `kw_set_pgd` で捨てる。項目が変わってからフラッシュまでは、kwemu と同じく前の項目のまま動きうる。
- **コードへの書き込み**: kwemu は、解読したコードを覚え、自分が書いた分だけをすぐに反映する。機械語が同じページに書くと、kwemu は古い命令を動かし続ける。そのため、全体のフラッシュの後に kwemu か機械語が実行したページには印を付け、書き込み用の TLB に入れず、そこへの書き込みを kwemu に任せる。後から実行したページは、実行する前に TLB から外す。連結で進む先も、印を付けた後にしかつながらない。印は線形アドレスに付けるので、別名のページにも効く。データとコードが同じページにあると、書き込みのたびに切り替わり、他のページも比べ直すため遅い。
- **出来事**: SVC は機械語から直接返す。命令数の上限、割り込み、フォールトなど他の出来事は、その状態で kwemu を呼んで作らせる。値を二重に実装しないため。ページテーブルや `kw_cpu` の値が壊れているときも、読まずに kwemu に任せる。
- **排他モニタ**: LDXR と STXR のモニタは JIT の側に別に持たず、`kw_cpu` の中の kwemu の物を使う。レジスタと同じく、機械語に入る前に読み、出た後に書き戻す。LDXR と STXR の片方だけを kwemu に任せても、間でフォールト、割り込み、命令数の上限、タスクの切り替えが起きても、モニタは 1 つなので、結果は kwemu だけのときと同じになる。このため、排他の系列をまとめて切り替える仕組みは要らない。カーネルが解除したことも、そのまま見える。STXR は kwemu と同じく、番地と大きさの両方が LDXR と同じときだけ書く（16 バイトの LDXP の後の 8 バイトの STXP は失敗する）。モニタの位置は `kw_emu.h` にない kwemu の中の値なので、VM ごとに、使う前に下の「有効な拡張」と同じ所で確かめ、違えば VM を止める。
- **アトミック命令**: 排他アクセスと LSE は、ホストの LOCK も CMPXCHG も使わず、普通の読み書きを並べる。ゲストの CPU は 1 つで、ゲストのメモリに触るのはカーネルのスレッドだけ。割り込みの確認とタスクの切り替えは命令の間でしか起きないため、読み書きの途中は誰からも見えない。固定した kwemu も、CPU が 1 つの前提で作られている（`kw_emu.h`）。複数 CPU のゲストに対応するときは、ここを見直す。実行した印のあるページへの書き込みは、普通のストアと同じく kwemu に任せる。
- **有効な拡張**（`probe.rs`）: 有効でない拡張の命令は `KW_EV_ILLEGAL` になるため、CRC32 と LSE は、ゲストで有効なときだけ変換する。VM ごとに 1 回、最初に JIT を使う前に、これから動くページの先頭に `ID_AA64ISAR0_EL1` と `ID_AA64ISAR1_EL1` を読む命令を少しの間だけ書き、kwemu に実行させる。レジスタ、`kw_cpu` の公開された欄（命令数と出来事を含む）、モニタ、書いた所を元に戻し、全体のフラッシュで kwemu にコードを確かめ直させるため、カーネルからもゲストからも見えない。割り込みが来ているか、ページを読めないときは、その回は全て kwemu に任せ、次の `kw_run` でやり直す。
- **浮動小数点**（`x86/translate/float.rs`）: スカラーの単精度と倍精度は、普通の値を SSE で計算し、x86 と ARM で結果が違いうる物を、その 1 命令だけ kwemu に任せる。任せるのは、結果が NaN（選び方、符号、既定の NaN が違う）、結果の絶対値が正規化数の最小値（アンダーフローを決めるのが、ARM は丸める前、x86 は丸めた後）、整数に収まらない値、FPCR の FZ が 1（半精度の変換では AHP が 1 のときも）のとき。値を二重に実装しないため。
  - 丸めと例外: 機械語に入るたびに、FPCR の丸めを MXCSR に入れる。起きた例外は MXCSR のフラグに残し、出た後に FPSR に足す。FPCR と FPSR に書く命令では、一度実行ループに戻る。kwemu に任せる前に、kwemu が起こさない例外を残さないよう、余計な例外を起こしうる計算の前には値の範囲を確かめる。
  - ホストの MXCSR: 機械語に入る共通コードが退避し、どの理由で戻るときも元に戻す。kwemu はその後に呼ぶため、kwemu のフォールトや trap の時には、もうホストの値に戻っている。機械語は MXCSR を読み出すだけで、書き換える命令は検証器が拒否する。
  - XMM: 1 命令の計算と、ベクトルの並べ替えや整数の計算の間だけ使う。XMM とメモリの間の命令は、検証器が許さない。入ったときに残っているホストの値は、「ブロックの中で、全体を書いてから読む」ことを検証器が確かめるため、ゲストに届かない。消す命令は置かない。
  - ホストの CPU: SSSE3（PSHUFB）、SSE4.1（PMOVZXBW、PMULLD など）、FMA、F16C、AES-NI、PCLMULQDQ、SHA-NI は、seccomp の前に CPUID で確かめて覚える。FMA と F16C は VEX の形なので、OS が YMM を保存すること（AVX が有効）も確かめる。なければ、それを使う命令だけを kwemu に任せる。検証器も、CPU にない命令を拒否する。
- **ベクトルの移動**（x86_64。`x86/translate/vector.rs`、`structure.rs`）: 移動、並べ替え、即値、論理演算は、64 ビットずつ汎用レジスタで計算する。XMM を使うのは、要素を細かく並べ替える ZIP、UZP、TBL、TBX だけ。どの値でも kwemu には任せない。LD1〜LD4 と ST1〜ST4 は、全ての範囲（多くて 64 バイト）を 1 度に照合してから、要素を 1 つずつ運ぶ。ページをまたぐか、使えない番地なら、何も変えないうちに kwemu に任せるため、フォールトの結果も kwemu と同じになる。
- **ベクトルの整数の計算**（x86_64。`decode/arithmetic.rs`、`x86/translate/arithmetic.rs`）: どの値でも、飽和しても kwemu には任せない。64 ビットずつ、8 バイトの要素は汎用レジスタで、小さい要素は XMM の下位 64 ビットか、桁上がりが隣の要素に移らない汎用レジスタの計算で、まとめて計算する。4 と 8 バイトの要素のレジスタの量のシフト、CLZ、CLS、SDOT、UDOT は、1 要素ずつ計算する。
  - 飽和: x86 の飽和の命令は、飽和したかを残さない。抑える前後の値を比べ、違えば FPSR の QC を 1 にする。浮動小数点の例外と同じく足すだけで、0 に戻すのは FPSR に書く命令だけ。
  - 拡張: SDOT と UDOT は、`ID_AA64ISAR0_EL1` で有効と分かったときだけ変換する。
- **命令数**: ブロックの入口でまとめて引く。残りが足りないときは、1 命令ごとに引く版を使い、ちょうど上限で止まる。途中で出るときは、終えていない分を戻す。1 命令も進まずに戻ったら、場所によらず kwemu で 1 命令進める。
- **借用**: 状態の借用は、kwemu を呼ぶ前に手放す。kwemu が trap してタスクごと捨てられても、別のタスクが `kw_run` に入っても、壊れない。
- **ブロックの記録**: 131,072 ブロック、2,048 版（1 つにつき 4 KiB の写しを持つ）、524,288 か所の出口まで。起動時に約 16.4 MiB を予約し（触れた分だけ使う）、増やさない。どれかが尽きたら、機械語が一杯のときと同じく全て捨てる。検証器が拒否したブロックも記録し、捨てるまで変換し直さない。
- **作っては捨てることを避ける**: 前に捨ててから機械語で動いた命令が約 6,700 万（2 の 26 乗）より少ないうちにまた捨てたら、変換の手間の方が大きいとみなし、4 回目からの変換を 1,024 回目からに遅らせる。約 1.3 億命令（2 の 27 乗、kwemu で約 10 秒）動いたら元に戻す。その間に始めた普通のプログラムも、変換が遅れる分だけ遅い。
- **ベクトルの浮動小数点**（x86_64。`decode/float_vector.rs`、`x86/translate/float_vector.rs`）: 要素を 1 つずつ、スカラーと同じ SSE の計算で作り、全部できてから V レジスタに書く。どれか 1 つの要素でも、上の「浮動小数点」で任せる値なら、書く前に命令の全体を kwemu に任せる。検証器に新しい形は足さない。FMULX は無限大と NaN を、FRECPS と FRSQRTS は絶対値が 2^60（倍精度は 2^500）以上の値も任せる。
- **暗号**（x86_64。`decode/crypto.rs`、`x86/translate/crypto.rs`）: ゲストで有効な拡張の命令だけを変換する。AES は AES-NI、PMULL は PCLMULQDQ、SHA256 は SHA-NI の、XMM どうしの 8 つの形で計算し、ホストの CPU になければ、要る命令だけを kwemu に任せる。SHA1、SHA512、SHA3 の拡張は、汎用レジスタで計算するので、どの CPU でも変換する。
- **変換する命令**（x86_64 と aarch64 で同じ。aarch64 での作り方は下の「aarch64」を参照）: 整数演算、分岐（条件、間接を含む）、NZCV、TPIDR、FPCR、FPSR の MRS / MSR、CNTVCT などの読み出し、バリア、SVC、整数とベクトルレジスタ（B〜Q）の LDR / STR / LDP / STP の全ての形、LDAR / STLR、DC ZVA、排他アクセス（LDXR / STXR と、その組、順序付きの物、CLREX）、LSE（LDADD など、SWP、CAS、CASP）、CRC32 と CRC32C。STLR は普通のストアにする（XCHG は使わない）。ベクトルレジスタの読み書きは、x86_64 では汎用レジスタ、aarch64 では V0〜V7 で運ぶ。スカラーの単精度と倍精度の、四則、平方根、FMADD の類、最大と最小、比較、選択、FMOV、丸め、整数と固定小数点との変換、半精度との変換、FJCVTZS。ベクトルの浮動小数点の、四則、平方根、FABD、FMULX、FMLA、FMLS、FRECPS、FRSQRTS、符号、比較、最大と最小、丸め、整数と固定小数点との変換、幅の変換（半精度との FCVTL と FCVTN を含む）、組と横断の演算（FADDP、FMAXV など。要素を指定する形と、スカラーの形も）。暗号の AES、PMULL（64 ビット）、SHA1、SHA2、SHA512、SHA3。ベクトルの DUP、INS、UMOV、SMOV、EXT、ZIP、UZP、TRN、TBL、TBX、REV16 / 32 / 64、RBIT、MOVI、MVNI、FMOV の即値、AND、BIC、ORR、ORN、EOR、NOT、BSL、BIT、BIF、整数の計算の全て（加減算、乗算、積和、比較、最大と最小、絶対値、差の絶対値、シフト、飽和、組と横断の演算、広げる物と狭める物、CNT、CLZ、CLS、PMUL、8 ビットの PMULL、SDOT、UDOT。要素を指定する形と、スカラーの形も）と、LD1〜LD4、ST1〜ST4、LD1R〜LD4R の全ての形（書き戻しを含む）。次は kwemu に任せる。
  - 逆数と平方根の見積もり（FRECPE、FRSQRTE、FRECPX、URECPE、URSQRTE）: 決められた桁数の表や繰り返しの計算が要り、x86 の RCPPS などとは値が違う。普通の割り算は FDIV を使うため、ほとんど使われない。続けて使う FRECPS と FRSQRTS は変換する。
  - FCVTXN: 奇数への丸めで、x86 に当たる物がない。倍精度から半精度へ 2 段で変換するときの他は使わない。
  - 半精度の計算（FEAT_FP16）、FRINT32 と FRINT64（FEAT_FRINTTS）は、kwemu にもなく、違法な命令になる。
- **今の速さ**: x86_64 は §7 の速度目標を全て満たす。`bench/run.sh 5` の結果（2026-12-30、x86_64、ベクトルの浮動小数点と暗号を足した #60 の後。条件は §3 の表と同じ。JIT なし、JIT あり、ネイティブを交互に 5 回ずつ）。時間は 1 回か 1 MiB あたりの最小〜最大。速さと遅さは、§3 と同じく最も速い回どうしの比。

  | 処理 | JIT なし | JIT あり | JIT の効果 | ネイティブに対する遅さ（なし / あり） | 目標（§7） |
  | --- | ---: | ---: | ---: | ---: | ---: |
  | シェルのループ 1 回 | 164〜196 µs | 16.5〜20.1 µs | 9.9 倍 | 85 / 9 倍 | 15 倍 |
  | `sha256sum` 1 MiB | 204〜276 ms | 20.5〜22.1 ms | 9.9 倍 | 35 / 4 倍 | 6 倍 |
  | Python の整数計算 1 回 | 5.4〜7.1 µs | 1.03〜1.15 µs | 5.2 倍 | 66 / 13 倍 | 20 倍 |
  | Python の小数計算 1 回 | 2.7〜3.3 µs | 0.48〜0.52 µs | 5.7 倍 | 73 / 13 倍 | — |
  | Python の起動（2 回目以降） | 0.43〜0.54 s | 0.15〜0.17 s | 3.0 倍 | 32 / 11 倍 | 15 倍 |
  | CSV 2,000 行の集計（2 回目） | 2.3〜2.6 s | 0.72〜0.90 s | 3.1 倍 | 48 / 15 倍 | — |

  - **短い処理 1 回だけなら、JIT は遅くなる。** VM を開いてすぐは、変換の手間が先にかかる。`Sandbox::open()` は 0.17〜0.31 s から 0.37〜0.43 s に、1 回目の Python の起動は 0.43〜0.55 s から 0.52〜0.59 s に延びた。一方、Python を 1 度起動した後の、1 回目の CSV の集計は 2.2〜2.8 s から 1.1〜1.3 s に縮んだ。
  - 機械語で動いた命令は、どの処理でも 99.9% 以上。シェルのループで機械語に入る回数は、連結の前の 4,600 万回から、#57 の後の 74.5 万回、#58 の後の 0.5 万回に減った。
  - kwemu が動かす命令は、#58 の後から #59 の後で、Python の起動 2 回で 11.8 万から 0.3 万に、CSV の集計で 14.6 万から 2.0 万に、整数計算で 8.1 万から 2.3 万に減った。この表の処理には、未対応の命令は残っていない。残りは、変換するまでの 3 回の実行と、フォールト。
  - ベクトルの浮動小数点と暗号を足す前後（#60）を交互に測った中央値（AES-NI、PCLMULQDQ、SHA-NI のある CPU、各 10 回）。時間は Python の起動を含む。§3 の 6 つの処理の差は 3% 以内で、ばらつきの中（各 12 回）。

    | 処理 | 前（秒） | 後（秒） |
    | --- | ---: | ---: |
    | Python の `hashlib.sha256`、8 MiB | 1.61 | 0.31 |
    | `hashlib.sha1`、8 MiB | 1.37 | 0.26 |
    | `hashlib.sha512`、8 MiB | 2.38 | 0.25 |
    | TLS（AES-128-GCM）で 4 MiB を送って受ける（`ssl`、メモリの中だけ） | 3.37 | 0.67 |
    | 単精度の配列の積和と、バイトとの変換（Python を使わない小さなプログラム） | 0.325 | 0.021 |

  - ベクトルの整数の計算を足す前後を交互に 5 回（各 2 回）ずつ測ると、中央値で、Python の起動は 13%、CSV の集計は 5% 速くなった。他の 4 つの差は 4% 以内で、測定のばらつきの中。
  - ベクトルの移動を足す前後を交互に 5 回（各 2 回）ずつ測ると、中央値で、シェルのループは 0.573 秒から 0.336 秒になった。DUP と MOVI などの即値だけを足した版でも 0.341 秒で、シェルに効くのはこの 2 つ。Python の起動と CSV の集計は約 5% 速くなり、他の 3 つの差は測定のばらつきの中。
  - 浮動小数点を足す前後を交互に 16 回ずつ測ると、小数計算は中央値で 0.263 秒から 0.093 秒になった。シェルのループと Python の整数計算は約 1〜3% 遅くなった。切り替え 1 回で約 20 ns 増えたうち、MXCSR を替える分は数 ns で、残りの理由は特定していない。Python の起動の差は 1% 以内。
  - 切り替えは、kwemu の 1 命令を含めて 1 回約 170〜190 ns かかる（同じ命令だけのループで実測）。
  - 変換と検証は 1 ブロックに約 21 µs かかる。JIT ありの `Sandbox::open()` は、起動の間に約 9,000 ブロックを変換するため、JIT なしの 0.17〜0.22 秒に対して 0.36〜0.60 秒（#61 より前の測定。最新の値は上の表の下）と遅い（連結の前から同じ）。1 度しか動かさない処理では、JIT の効果が小さい。
  - 遅いまま残る形（始めの 2 つの他は、混んだ PC での目安）:
    - 実行したページへの書き込みは 23 → 370 ns、ページをまたぐ書き込みは 21 → 270 ns。
    - 同じ TLB の組の 3 ページを読むと、1 周 33〜37 → 約 720 ns。
    - 3,000 ページを 1 か所ずつ動かして回ると、1 周 0.61 → 15.6 ms（連結の前は 0.95 ms。各 1 回）。版の表が尽き、全て捨てることを繰り返す。
    - よく動くコードが機械語の 32 MiB に入りきらないと、作っては捨てることを繰り返し、1 命令 44 → 7,041 ns だった。変換を控える（上の「作っては捨てることを避ける」）ようにして、96 万命令を回り続ける例で 1 命令 約 70 ns になった。それでも JIT なし（約 19 ns）より遅い。直後に動く普通のプログラムも、元に戻るまでは遅くなりうる。
    - 大きいプロセスの fork は JIT なしの約 1.9 倍、2 つのプロセスの `sched_yield` は約 1.6 倍の時間がかかる。
- **スタック**: 変換と検証は、カーネルのタスクのスタック（ホスト関数用の 64 KiB）で動く。スレッドのスタックを縮めた測定では、長い命令が 64 個続くブロックでも、作れる最小の 16 KiB で足りる（テストのビルドでも、変換器だけは最適化する）。

**安全性**: 信頼できないコードから機械語を作るため、次を必須とする。
- 変換器とは独立した検証器が、機械語を実行前に検査する。次を確認し、通らないブロックは kwemu で実行する。
  - メモリアクセスが、読み書きの権限を確認した上でゲストのメモリ内に収まる（書けるページは必ず読めるため、書き込みの権限を確認した番地は読んでもよい。逆は拒否する。条件分岐の予測が外れた先の投機実行も含む。間接分岐は含まない。下の「投機実行」を参照）。
  - 分岐がブロックと所定の出口の外へ出ない。ループは必ず命令数の上限を消費する。
  - 予約レジスタとスタックポインタを壊さず、ホストのアドレスをゲストに見せない。
- 検証器そのものは、`fuzz/` の `jit_verify_*` で検査する。変えた機械語を検証器に通し、通った物だけを、復号も意味も別に書いた解釈器で動かして、上の決まりを破らないことを確かめる。解釈器の知らない命令を検証器が通したら、失敗にする。確かめていない物は `fuzz/README.md` にある。
- 同じ仮想アドレスを、書き込み可能かつ実行可能にしない。コード領域は同じメモリを書き込み用と実行用の 2 か所に写し、seccomp の適用前に確保する。JIT が無効なら実行可能領域を作らない。
- **設定 `jit` の既定値は、v0.1.0 では `false` のままとする**（2027-01-02 に決定、#102）。検査の基準は満たした。長時間の検査（x86_64 のホスト）で、検証の拒否とクラッシュは 0、PHP プロセスの RSS の増加は上限内だった（§7 Phase 4。原因を特定できていない時間切れが 1 件ある。aarch64 の実機では短い実行だけ）。ワーカーの RSS も上限内（下の「実際の使用量」）。それでも既定にしない理由は次のとおり。必要な人は、設定 1 つで有効にできる。
  - 隔離が目的の製品で、機械語を作る分だけ、攻撃されうる範囲が広がる。ファジングでは検証器の抜けが 1 件見つかった（修正済み。§4「境界の一覧」）。
  - 実行可能なメモリを確保できない環境では、`open` がエラーになる（下の「確保できないとき」）。既定にすると、何も設定していない人も失敗する。
  - VM を開いて短い処理を 1 回だけ動かすなら遅くなり（上の「今の速さ」）、メモリも増える（下の「実際の使用量」）。

**投機実行**: CPU が結果を捨てる実行でも、読んだ番地はキャッシュなどに跡を残す。JIT が守る範囲は次のとおり。
- 条件分岐: 予測が外れた側へ進んでも、検証器が同じ条件で確かめた命令だけを通り、番地はゲストのメモリの中か、何も割り当てられていない 0 番地の近く（TLB の空き）に収まる。ベクトルレジスタの読み書きは、番地に番号や計算を使わず、決まった位置だけにする。
- 無条件の分岐の直後: CPU は、分岐だと分かる前に、直後のバイトを命令として動かすことがある。無条件の分岐と RET の直後には必ず INT3 を置き、そこで止める。検証器は、ブロックの中でこれを確かめ、INT3 に通常の実行で届くブロックを拒否する。ブロックの間と共通コードも INT3 で区切る。aarch64 では、Arm の指針に従って DSB SY と ISB を置く（BRK は投機実行を止める保証がない）。
- 間接分岐: 予測が外れた先は、保証の外とする。ブロックの連結と、共通コードからブロックへの分岐は、メモリかレジスタの番地へ飛ぶ。CPU は、実際の行き先が決まるまで、過去の分岐から予測した番地を動かす。他のブロックの途中や、ワーカーの別のコードへも進みうるため、レジスタの中身が検証器の前提と合わず、1 つのブロックを調べても防げない。retpoline などで予測を止める方法はあるが、連結のたびに予測が外れるのと同じ待ちが入り、連結で速くなる分の多くが失われる見込みのため、使わない。
- 影響: 間接分岐を通して読まれうるのは、機械語を動かすワーカー自身のプロセスのメモリ。ワーカーは PHP と別のプロセスで、PHP の秘密は置いていないため、PHP のメモリはここからは読めない。ワーカーが持つのは、その VM のメモリと、エンジンの状態（ホストの番地を含む）。番地が分かっても、検証器が確かめるアクセスの範囲は変わらない。CPU やカーネルの側の対策に頼る、プロセスをまたぐ攻撃は、JIT では扱わない。

**コード領域**（`crates/sandbox-jit/src/code.rs`）: `open` のときに全て確保し、以後は増やさず、返さない。memfd の共有の写像は `MADV_DONTNEED` ではメモリが返らず、返せる `MADV_REMOVE` は seccomp の許可リストにない。そのため、小さな固定の量にし、一杯になったら全て捨てて書き直す。

| 内訳 | 大きさ | 数えられる所 |
| --- | --- | --- |
| 機械語 32 MiB を、書き込み用と実行用に写す | 64 MiB（実際のメモリは 32 MiB） | RSS |
| 連結の表。機械語 128 バイトに 1 つで 262,144 個 × 16 バイト | 4 MiB | RSS、`RLIMIT_DATA` |
| TLB、ジャンプキャッシュなどの表（`State`） | 1.6 MiB | 同上 |
| 残り。変換したブロックとページの版の記録、実行したページの印など、実行ループがヒープに持つ物 | 26 MiB | 同上 |
| 合計 | 96 MiB（うち `RLIMIT_DATA` は 32 MiB） | |

- **大きさの理由**: 手本の既定値は合計 256 MiB、最小は機械語だけで 64 MiB で、`memory_limit_mb` の下限の 64 MiB に対して大きすぎる。触れた分だけ使う。連結の表などは、普通は機械語より先に尽きない数にし、尽きたら機械語が一杯のときと同じに扱う。ただし版は 2,048 で、多くのページで少しずつ動く形では、機械語より先に尽きる。
- **実際の使用量**（x86_64、ゲストメモリ 256 MiB）: シェルのループと Python の起動、CSV の集計まで続けると、機械語 20 MiB、連結 7.5 万、ブロック 3.6 万、出口 13.9 万、版 980 を使う。標準ライブラリを 30 ほど読み込むと、機械語が先に一杯になり、1 度全て捨てた。ワーカーの最大 RSS は、CSV の集計までで JIT なしの 77 MiB に対して 125 MiB、読み込みまで含めると 126 MiB に対して 199 MiB（+73 MiB）で、上限の +96 MiB に収まる。この結果から、機械語の 32 MiB と合計は変えず、余っていた連結の表と出口の表を半分にした。#60 の後に、標準ライブラリを 40 ほど読み込む形で測り直した最大 RSS（MiB、x86_64、各 1 回。読み込んだ物が違うため、上の値とは直接比べられない）:

  | ゲストメモリ | JIT | CSV の集計まで | 標準ライブラリの読み込みまで | RAM を使い切るまで | 上限 |
  | ---: | --- | ---: | ---: | ---: | ---: |
  | 64 MiB | なし | 74 | 79 | 79 | 128 |
  | 64 MiB | あり | 123 | 144 | 145 | 224 |
  | 256 MiB | なし | 77 | 115 | 測っていない | 320 |
  | 256 MiB | あり | 125 | 179 | 測っていない | 416 |

- **確保できないとき**: memfd がない、実行権限を付けられない、アドレス空間が足りないなどの環境では、`open` が `engine_error` になる。JIT なしで続けることはしない。確保した後に固定のブロックを 1 つ動かし、機械語に入って戻れることも確かめる。ホストのメモリが後から尽きたときは、ゲストの RAM と同じく、ワーカーが止められて `engine_error` になる。
- **fd と番地**: memfd は写した後に閉じる。書き込み用の写しの番地は、機械語と、機械語が読める表には書かない。ただし、2 つの写しの距離は推測できるため、安全の根拠にはせず、検証器が確かめるアクセスの範囲で守る。
- **置く手順**: 連結の番号を書き込み、検証器を通し、共通コードへの飛び先を書き込んでから、領域に写す。検証器を通らない機械語を置く入口は、テストにしかない。確保のときに動かす固定のブロックも検証器を通る。「一杯」（捨ててやり直す）と「拒否」（そのブロックを kwemu に任せ、拒否数に数える）は区別する。
- **同期**: 書いた番地と実行する番地が違うため、x86_64 でも、書いた後の最初の実行の前に直列化命令（IRETQ）を 1 回動かす。CPUID は仮想マシンの中で 7〜8 µs かかり、IRETQ は約 0.1 µs で済む。aarch64 は命令キャッシュがデータに追従しないため、下の手順を取る。
- **違反**: 機械語の中のアクセス違反や例外は、変換器か検証器の不具合とみなす。ゲストのメモリの範囲で起きても trap にはせず、ワーカーのプロセスごと終わり、`engine_error` になる。
- **aarch64**（`crates/sandbox-jit/src/arm64/`）: x86_64 と同じ命令を変換し、連結、TLB、ジャンプキャッシュの表も同じ物を使う。コード領域の確保、動かして確かめる固定のブロック、確保できないときの `engine_error`、rlimit も同じ。
  - **今の速さ**: §7 の「8 倍以上」は、`sha256sum` もシェルのループも満たす。シェルのループの余裕は小さい（表の 1 つ前の改善までの版では、同じ CPU で 8.04 倍）。`bench/run.sh 3` の結果（2026-12-30、GitHub の `ubuntu-24.04-arm`、Neoverse-N2）。時間は 1 回か 1 MiB あたりの最小〜最大。

    | 処理 | JIT なし（µs） | JIT あり（µs） | JIT の効果 | ネイティブに対する遅さ（なし / あり） |
    | --- | ---: | ---: | ---: | ---: |
    | シェルのループ 1 回 | 83.9〜84.6 | 10.3〜10.3 | 8.18 倍 | 54 / 7 倍 |
    | `sha256sum` 1 MiB | 154,919〜155,657 | 10,628〜10,805 | 14.58 倍 | 39 / 3 倍 |
    | Python の整数計算 1 回 | 4.74〜4.78 | 0.745〜0.755 | 6.36 倍 | 56 / 9 倍 |
    | Python の小数計算 1 回 | 2.47〜2.49 | 0.384〜0.399 | 6.43 倍 | 63 / 10 倍 |
    | Python の起動（2 回目以降） | 278,233〜279,014 | 114,778〜119,115 | 2.42 倍 | 21 / 9 倍 |
    | CSV 2,000 行の集計（`report.py`） | 1,443,145〜1,461,661 | 623,965〜656,239 | 2.31 倍 | 32 / 14 倍 |

    ランナーの CPU は日によって違い、Neoverse-V3 ではシェルのループが 9.77 倍だった（同じ日の、最後の改善の前）。1 度しか動かさない処理は、変換の分だけ遅くなる。`Sandbox::open()` は 118〜121 → 263〜269 ms、`exec(['true'])` は 2.1〜2.2 → 2.8〜3.2 ms、Python の 1 回目の起動は 307〜310 → 415〜430 ms。
  - **レジスタ**: ゲストの X0〜X15、X19〜X23、X29、X30 は同じ番号のホストのレジスタに、SP は X28 に置く。残りは状態に置き、使うときに X16、X17、X24、X27 へ読み込む。X25 が状態、X26 が残りの命令数を持つ。ホストの X18 と SP には触れない。NZCV はホストの NZCV にそのまま置く。V レジスタは x86_64 と同じく状態の外の領域に置く。
  - **ベクトルと浮動小数点**: ホストの V0〜V7 に読み、ホストの同じ命令で計算し、1 命令ごとに書き戻す。即値の移動と論理演算だけは、汎用レジスタで作る。V8〜V15 は、呼び出し規約で保つ必要があるため使わない。NaN の選び方、DN、FZ、AHP、丸め、例外もホストの命令に任せ、kwemu と同じになることを差分テストで確かめる。見積もりの命令と FCVTXN は、x86_64 と同じく kwemu に任せる。
  - **FPCR と FPSR**: 機械語に入る共通コードが、ホストの値を退避してゲストの FPCR を入れ、FPSR を 0 にする。どの理由で戻るときも、起きた例外を取り出してから、ホストの値に戻す。FPCR と FPSR に書く命令では、一度実行ループに戻る。機械語がどちらかに書く命令は、検証器が拒否する。
  - **TLB の順**: 組の 2 つ目に当たる道は遅い。よく使うページが 2 つ目に残ると、シェルのループでは読み書きの約半分がそこを通り、時間が 1〜2 割延びた。機械語は 2 つ目に 1,024 回当たるごとに実行ループに戻り、そこで順を入れ替える。
  - **途中で尽きるブロック**: 命令数の残りが足りないとき、1 命令ごとに引く版は、同じブロックで 33 回目に起きてから作る。それまでは残りを kwemu に任せる。作るのは約 15 µs、任せるのは 1 µs 未満で、多くのブロックでは数回しか起きない。
  - **メモリの順序**: ホストの CPU の弱い順序は、ゲストから見えない。ゲストのメモリに触るのは、機械語、kwemu、カーネル、ホスト関数のどれも、カーネルを動かす 1 つのスレッドだけで、1 つのスレッドは自分の書いた順に読める。そのため、LDAR / STLR は普通の読み書きに、排他アクセスと LSE は普通の読み書きの並びにし、ゲストの DMB / DSB は何もしない。ホストの LDXR / STXR と LSE は使わないため、LSE のない CPU でも同じ機械語が動く。
  - **割り込みのワード**: 他のスレッドはこのワードに書かない。`Handle` の中のアトミックな変数に印を付けるだけで、カーネルのスレッドが、約 20 ms ごとの `sched_yield` や時計の読み取りなど、カーネルから呼ばれたときに移す。機械語は、揃った 32 ビットの普通の読み込みで見る。続けて動く間に届いた物は、命令数の上限で戻った後に移るため、x86_64 と同じ長さだけ遅れる。
  - **連結の書き換え**: 機械語に書く番号（MOVZ と MOVK）は、置く前の写しに 1 度だけ書く。つなぐ、外すで変えるのは表の飛び先だけで、機械語は変えない。どちらも、機械語を動かすのと同じスレッドが行うため、命令キャッシュの同期も、データの順序の指定も要らない。
  - **ホストにない拡張**: AES、PMULL、SHA1、SHA2、SHA512、SHA3、CRC32、DotProd、JSCVT は、ホストの同じ命令を使う。なければ、その命令を変換せず kwemu に任せ、検証器も拒否する。seccomp の後は調べられないため、コード領域を確保するときに調べて覚える。FJCVTZS は、FZ が 1 のときの非正規化数のフラグが違う CPU があるため、1 度動かして確かめ、違えば kwemu に任せる。
  - **検証器**: ゲストの命令の解読器で機械語を読み直し、変換器が作る形だけを通す。エンコーダとは別に書いてあるため、片方の間違いは、もう片方で見つかる。ゲストの命令はほぼ同じ形のまま動くため、ホストの状態に触れる物（TPIDR、キャッシュの操作、ID レジスタ、間接分岐など）は形の時点で断る。V レジスタは V0〜V7 だけを、ブロックの中で全体を書いてから読むことを確かめるため、残っているホストの値はゲストに届かない。
  - **同期**: seccomp の後は `membarrier` も `cacheflush` に当たる物も呼べないため、EL0 の命令だけで行う。書いた後に、`CTR_EL0` の行の大きさごとに、書き込み用の番地へ DC CVAU、DSB ISH、実行用の番地へ IC IVAU、DSB ISH を行う。`IDC` か `DIC` が 1 なら、その操作は省き、DSB は残す。ISB は、書いた後の最初の実行の前に、機械語を動かすスレッドで行う。機械語を書くのも動かすのも 1 つのスレッドなので、他のスレッドの ISB は要らない。確かめた CPU（CI の Neoverse-N2）は `IDC` も `DIC` も 1 なので、テストで両方を 0 と見なし、DC CVAU と IC IVAU の道も必ず動かす。`IDC` か `DIC` が 0 の実機では、まだ確かめていない。

**差分テスト**: 同じプログラムを kwemu だけの VM と JIT を使う VM で動かし、結果を比べる（`crates/sandbox-worker/tests/jit.rs`）。命令単位では、`tests/jit/cases/` のアセンブリが、レジスタ、フラグ、V レジスタ、メモリを記録して出力する。ゲスト用の実行ファイルは、テストのときに固定した版の rustc で組み立て、リポジトリには置かない。結果が一致しても全て kwemu で動いていれば意味がないため、変換できるようになった命令のケースには、機械語で動いたことの条件も付ける。条件は、変換できる命令が違うため、ホストの CPU ごとに決める。aarch64 の FJCVTZS だけは、拡張の有無ではなく製品の判定に従い、その判定が正しいことを、ホストの命令と kwemu の結果を比べる別のテストで確かめる。FJCVTZS だけを kwemu に任せる設定でも、差分テストを動かす。1 周あたりの命令の数も kwemu と比べ、カーネルに見せる数（`icount` と `budget`）の間違いを見つける。実行した命令の数と検証の拒否数の統計、初回の実行から変換する設定は、テストだけが使い、利用者には出さない。

**更新時の確認**: unkernel の版を上げるときは、`KW_ABI_VERSION`、構造体の配置、対応命令を照合する。排他モニタの位置（`contract.rs`）は `kw_emu.h` にないため、変換後の C か、LDXR の前後の `kw_cpu` の違いから調べ直す。aarch64 ホストでは、ホストにない拡張命令を kwemu に任せる判定も必要。

**規模**: go-linux の該当部分は、x86_64 ゲスト用を除いて約 2 万行（arm64 / x86_64 の両ホスト分、テスト別）。v0.1.0 で最大の作業になる。移植元は MIT で、著作権表示を残す。

### 5.5 v0.1.0 に含めないもの

ネットワーク、VM のプール、ホストディレクトリのマウント、x86_64 ゲスト、複数 CPU、スナップショット、対話的な端末、逐次の入出力 API、非同期 API、macOS / Windows での実行（開発は Linux コンテナで行う）。ゲスト内の ASLR は既定の無効のままとする（VM の隔離には影響しない）。

## 6. リポジトリ構成

```text
crates/
  sandbox-ffi/      cdylib。C ABI、ワーカー管理 (MIT)
  sandbox-headers/  sandbox-ffi のヘッダーを生成する開発用の道具 (MIT)
  sandbox-proto/    .so とワーカー間のフレーム定義 (MIT)
  sandbox-worker/   カーネルホスト (GPL-2.0-only)
  sandbox-jit/      変換器と検証器 (MIT、go-linux から移植)
kernel/
  pins.toml         unkernel の版と SHA-256
  build.sh          取得 → 検証 → wasm2c → C
php/src/            PHP ラッパー
php/preload.php     opcache.preload 用。php/src を全て読み込む
php/tests/          PHPUnit
unkernel/           配布が止まったときに備えて、保管した材料だけで unkernel.wasm を作る手順と、材料の SHA-256。普段は使わない
images/
  fetch.sh          基本イメージの版と SHA-256、取得
  build-python.sh   基本イメージに Python を足した erofs イメージの作成
fuzz/               ファジングの対象。製品とは別の workspace で、配布しない。PR ごとの CI では、壊れていないかだけを見る
bench/              Python 入りのイメージの確認と、速度の測定。手元か手動の workflow で動かし、PR ごとの CI には入れない
```

- イメージの要件: ボリュームラベル `kwroot`、`/bin/sh`、`/sbin/init`、セッションサービス (`kwbox tty serve`) を起動する設定、uid 1000 の `user`。基本イメージは unkernel の Alpine とする。条件を満たさないイメージは、エラーにならず root の基本シェルで起動してしまうため、`open` は起動前にラベルを検査し、起動後に指定したイメージで動いていることと、uid 1000 の `user` があることを確認する。違えば `engine_error` にする。
- 変換後の C は約 150 MB になるためコミットしない。ビルド時に生成し、CI でキャッシュする。
- unkernel は開発が速く、ホスト側の ABI も変わりうる。版は固定し、更新は起動テストを通してから行う。
- `kernel/build.sh` の実行後、`cargo build --release` で `.so` とワーカーを生成できるようにする（x86_64 / aarch64 の Linux）。
- ビルドは固定した Rust ツールチェーンのコンテナで行う。

## 7. 実装フェーズ

リスクの高い順に進めるため、エンジンを FFI より先に置く。

### Phase 0: エンジンの成立確認（Rust）
- wasm2c の生成物を `build.rs` で Rust に組み込み、検証用 C ホストを Rust へ移植する。
- wasm2c のランタイムとホスト機能（§4）を Rust で実装する。
- スタック切替を crate（`corosensei` など、ライセンス要確認）に置き換える。
- vsock とセッションプロトコルを実装し、`uname -a` の出力と終了コードを取得する。
- **完了条件**: x86_64 と aarch64 の両方で成功する。
- **中止条件**: aarch64 で動かない場合は、対応範囲かエンジンを見直す。

### Phase 1: 縦に 1 本通す
- ワーカー、`.so`、PHP ラッパーをつなぎ、`Sandbox::open()` から `exec`、`writeFile`、`readFile` まで、実際の VM で動かす。モックは作らない。イメージの読み込み（Alpine、Python 入り）も含める。
- **完了条件**: CLI と FPM（preload 構成）の両方で、バイナリの stdin / stdout とファイルが一致する。1 つのセッションで続けて実行でき、ファイルが引き継がれる。同時に開いた 2 つのセッションの間では、ファイルもプロセスも見えない。

### Phase 2: 制限と隔離
- 期限、メモリ、出力上限、seccomp、rlimit、ホスト関数の引数検査。
- **完了条件**: 次の全てで PHP が生存し、期待どおりの `status` が返る。

| 状況 | 期待する `status` |
| --- | --- |
| 無限ループ、`SIGTERM` を無視するコマンド | `timeout` |
| ゲストのメモリ枯渇 | `signaled`、またはカーネルパニックなどで VM が止まれば `engine_error` |
| フォークボム | `engine_error`（プロセス数の上限）、または上限に届く前に期限が来れば `timeout`。ゲストの root が上限を外した場合は、`exited` もありうる（§5.3） |
| 巨大な出力 | `output_limit` |
| ワーカーの強制終了 | `engine_error`、次の呼び出しは `session_closed` |

- **完了条件（権限）**: ワーカーの `/proc/<pid>/environ` と `/proc/<pid>/fd` に余分なものがない（`PR_SET_DUMPABLE=0` のため、テストでは特権で読む）。許可していないシステムコールで停止する。
- **完了条件（API）**: 未知のフィールド、未登録のイメージ、clone / serialize、fork 後の使用、`close()` 後の使用が、全て仕様どおりのエラーになる。
- **完了条件（破棄漏れ）**: `close()` の呼び忘れ、例外、致命的エラー、`exit()`、PHP の SIGKILL の全てで、ワーカーが残らない。対策 1〜4 を無効にしても、期限で終了する。

### Phase 3: JIT
1. `kw_run` などの差し替えと、全命令を kwemu に任せる素通しの実装。結果が変わらないことを確認する。
2. x86_64 ホスト: 整数演算、分岐、メモリアクセスと、その検証器。
3. x86_64 ホスト: ベクトル、浮動小数点、暗号命令。
4. aarch64 ホスト: 同じ範囲。

- **完了条件（正しさ）**: 命令単位とプログラム単位の差分テストで、kwemu と結果が一致する。
- **完了条件（速度、x86_64）**: ネイティブに対する遅さが、シェルのループ 15 倍、`sha256sum` 6 倍、Python の整数計算 20 倍、Python の起動 15 倍以内（go-linux の実測に余裕を加えた値）。
- **完了条件（速度、aarch64）**: JIT なしに比べ、シェルのループと `sha256sum` が 8 倍以上速い（go-linux の公表値 12〜13 倍に余裕を加えた値。ネイティブ比は実測後に定める）。#64 で、どちらも満たした（§5.4）。
- **見直し条件**: 手順 2 の時点でシェルのループが 2 倍に届かなければ、続行するか判断する。連結（#55）まででシェルのループは約 5 倍になり、条件を満たした（§5.4）。

### Phase 4: 堅牢化と v0.1.0 の公開
- CLI と FPM での 1 万回の連続実行で、ゾンビプロセスと fd の漏れがなく、1,000 回目以降の PHP プロセスの RSS の増加が 5 MB 以内。検査は `ci/endurance.sh`。RSS は、ホストの都合で上下するファイルの写しを除き、スワップを足して測る。除いた写しの漏れは、同じ 5 MB の上限を `VmSize`（アドレス空間）の増加にも当てて見つける（理由は `php/tests/Endurance/README.md`）。
- PHP 8.3 以上の各版、NTS / ZTS で結合テストが通る。FrankenPHP の worker モードで、複数スレッドから別々のセッションを同時に使える。
- JIT の検証器、ホスト関数、フレーム解析のファジング（対象ごとに 24 時間でクラッシュ 0）、`.so` の AddressSanitizer / Valgrind 検査（`ci/memory.sh`。範囲、除いた物、受け入れる漏れは `ci/memory/README.md`）。
- `catch_unwind` による panic 防御を、全ての公開関数でテストする。
- x86_64 / aarch64 のビルド手順とライセンス文書（`THIRD-PARTY.md`）の整備。手順は README の「始め方」に置き、`ci/readme.sh` が、何もない Ubuntu の中で書いてあるとおりに動かす（`heavy.yml` の `readme`、両方の CPU）。ビルド済みバイナリの配布は、安定後に改めて判断する。
- unkernel をソースからビルドしたカーネルでも起動することを確認する。
- `v0.1.0` のタグを付け、ソースを公開する。

**長時間の検査の結果（#101、2027 年 1 月 2 日まで）**。Intel の Mac の上の Docker（x86_64）で動かした。製品のコードは commit `8476bb0` と同じ。

連続実行は、4 通りとも 1 万回で合格した。単位は KiB で、上限は 5,120。

| 場合 | `RSS` の増加の最大 | 最後の増加 | `VmSize` の増加の最大 | 最後の増加 |
| --- | ---: | ---: | ---: | ---: |
| CLI、JIT なし | 2,016 | 1,824 | 3,648 | 2,560 |
| CLI、JIT あり | 1,824 | 1,760 | 3,584 | 2,496 |
| FPM、JIT なし | 増加なし | 増加なし | 1,040 | 512 |
| FPM、JIT あり | 増加なし | 増加なし | 1,232 | 80 |

ファジングは、commit `8d3a748` で、対象ごとに CPU 時間で 24 時間（失敗した回の時間は除く）動かした。実行回数は失敗した回も含み、通った辺は最後の回の値。

| 対象 | 実行回数 | 通った辺 | 失敗 |
| --- | ---: | ---: | ---: |
| `request_frames` | 435,034,272 | 2,425 | 0 |
| `reply_frames` | 509,428,482 | 2,206 | 0 |
| `host_calls` | 36,169,653 | 3,171 | 0 |
| `vsock` | 24,609,585 | 1,772 | 0 |
| `host_jit` | 5,160,761 | 6,270 | 0 |
| `jit_translate_x86_64` | 140,882,045 | 4,755 | 1（下記） |
| `jit_translate_aarch64` | 278,297,414 | 3,594 | 0 |
| `jit_verify_x86_64` | 316,070,401 | 3,525 | 0 |
| `jit_verify_aarch64` | 568,566,229 | 2,819 | 0 |

- **製品の欠陥は見つからなかった。** 始めに `host_jit` と `jit_verify_aarch64` で 1 件ずつ失敗し、どちらも検査の側の誤りだった。直した後、全ての対象を 0 から数え直した。
- `jit_translate_x86_64` の 1 件は、1 つの入力が 10 秒の制限を超えた物。**再現せず、原因は特定できていない。** 同じ入力は、2 万回続けても 1 回約 4 ms で終わり、同じ乱数でのやり直し（途中から順が変わった）でも起きなかった。失敗した入力は、14 秒動いた所で打ち切られた。約 14 分後から約 1 時間 20 分測ると、Docker の仮想マシンの CPU が 5 秒以上止まることが 84 回あり、最長は 10.2 秒だった。このような停止が重なったと見ているが、14 秒の停止は確認できておらず、失敗したときに止まっていたかの記録もない。
- aarch64 の実機では、`heavy.yml` の短い実行だけをしている。
- 後で対象のコードを変えたら、その対象だけをやり直す。

### v0.2.0: エージェントごと VM で動かす
- 許可リスト式ネットワーク（既定は全て遮断）。仲介はワーカー側に置き、VM が外に触れる経路をワーカーだけに絞る。
- API キーの中継。キーはホスト側で付け、VM には渡さない。
- 逐次の入出力。FFI のコールバックではなく、PHP から順に読み取る関数で提供する。
- 長時間の実行管理（中止、無応答の検知）と、エージェント入りイメージ。
- 着手前に、エージェントが実用的な速度で動くかを go-linux の VM で測る。

### 時期未定
スナップショットによる起動短縮（go-linux の公表値で復元 2〜3 ms。急がない理由は §3）、x86_64 ゲスト。

## 8. 主なリスク

| リスク | 対応 |
| --- | --- |
| 計算が遅く用途に合わない | Phase 1 で測り、JIT の目標値は変えないと決めた（§3）。Phase 3 の測定で、目標を満たした（§5.4）。JIT は既定で無効なため、計算が多いときは利用者が有効にする |
| JIT の実装が長引く | kwemu に任せる構造で段階的に進め、Phase 2 までの成果は JIT なしで使える状態に保つ |
| JIT の欠陥による脱出や計算の誤り | 検証器、差分テスト、ワーカー分離、既定は無効 |
| unkernel への依存（新しく、変化が速い） | 版の固定、ソースの保管、起動テスト |
| 変換コードやホスト関数の欠陥による脱出 | ワーカー分離、seccomp、ファジング |
| PHP の `disable_functions` で `exec` / `proc_open` が禁止 | 影響なし。ワーカーは `.so` が OS の機能で直接起動する |
| FFI が禁止 | `.so` を使えない。`proc_open` が使えるなら、PHP からワーカーを直接起動する経路を後から足せる |
| OS やコンテナの設定でプロセス起動が禁止 | 別に起動しておいたワーカーへ Unix ソケットで接続する方式を後から足せる。v0.1.0 では対象外 |
| Python の起動が遅い | JIT なしで約 0.4 秒。JIT を有効にすると、2 回目以降は約 3 倍速い（x86_64。§5.4）。1 回目は速くならないが、スナップショットは時期未定のままと決めた（§3） |
| 1 つのセッション内で、前のコマンドの影響が残る | 仕様として明記する。信頼の境界が異なる利用者には、必ず別のセッションを使う |
