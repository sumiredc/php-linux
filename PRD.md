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

- **unkernel**: 依存する。カーネル、ゲスト CPU の模倣 (kwemu)、VM 内の基本環境を部品として組み込む。版は固定し、配布版を SHA-256 で検証して使う。供給が止まる場合に備えてソースを保管し、自分たちでもビルドできることを確認する。
- **go-linux**: 依存しない。JIT や通信処理の移植元として参考にし、移植したコードには MIT の著作権表示を残す。

### 2.4 ライセンス

`unkernel.wasm` は Linux と BusyBox を含む GPL-2.0-only で、変換後のコードも同じ扱いになる。

- **ワーカー**: GPL-2.0-only。配布時は対応ソースの提供が必要。Apache-2.0 のみの crate は GPL-2.0 と両立しないため使わない（MIT とのデュアルは可）。wasm2c 付属のランタイム (`wasm-rt*`、ヘッダーを含む) も Apache-2.0 のため組み込まず、メモリ、テーブル、trap の処理は Rust で自作する。
- **`.so` と PHP パッケージ**: MIT を想定。プロセスを分けることで GPL 部分との境界が明確になる。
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

- **JIT の目標値（§7）は変えない。** 目標に届くには、JIT なしに比べてシェルのループと `sha256sum` を約 6 倍、Python の整数計算を約 4 倍、起動を約 2 倍にすればよい。go-linux は同じ PC で、それぞれ約 9 倍、11 倍、7.5 倍、3 倍にしている。Python の計算の目標は、`bench/workloads.json` のループで判定する。
- **スナップショットは前倒しせず、時期未定のままとする。** 起動直後の VM を復元しても、減るのは `open` の約 0.15 s だけで、Python の起動と計算は速くならない。数秒かかるスクリプトには JIT の方が効く。Phase 3 の後に測り直し、起動と `import` がまだ問題なら、Python を読み込んだ状態からの復元を含めて考え直す。
- JIT のない間、軽いスクリプトなら使えるが、`exec` の期限の既定値（5 秒）には余裕がない。Python では `timeoutMs` を延ばすことを README に書く。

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

### seccomp の許可リスト

下の物以外は、番号が何であっても、ワーカーのプロセス全体を終わらせる（`KILL_PROCESS`。`.so` は `engine_error` にする）。別の CPU の呼び出し（x86_64 の `int 0x80`）と x32 ABI も同じ。フィルターは、外部の crate を使わず、小さな BPF を自作する。

| 用途 | システムコール（引数の条件） |
| --- | --- |
| 待機、スレッド間 | `poll`（x86_64 だけ）、`ppoll`、`futex`（待つ、起こすだけ）、`sched_yield`、`restart_syscall`、`eventfd2`、`read`、`write`、`close` |
| 通信路 | `recvfrom`、`sendto`（fd 3 だけ、宛先なし、`MSG_DONTWAIT` と `MSG_NOSIGNAL` だけ） |
| イメージ | `pread64`（fd 4 だけ） |
| メモリ | `mmap`（非共有で、ファイルなし、場所の指定なし）と `mprotect`（どちらも読み書きの権限だけ）、`munmap`、`mremap`（場所の指定なし）、`madvise`（`DONTNEED`、`HUGEPAGE`）、`brk` |
| 時計、乱数 | `clock_gettime`（実時間と単調時計）、`getrandom` |
| trap、異常終了 | `rt_sigreturn`、`rt_sigaction`、`rt_sigprocmask`、`sigaltstack`、`getpid`、`gettid`、`tgkill`（自分だけ）、`writev`（stderr だけ）、`exit_group` |
| その他 | `fcntl`（`F_GETFD` だけ。最適化しないビルドの標準ライブラリが使う） |
| 断って続ける | `openat` は `EACCES` を返す。glibc の malloc が、無くてもよい設定を動作中に読みに行くため |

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
- 公開関数は全て `catch_unwind` で包み、panic を `engine_error` に変換する。panic が PHP 側へ伝わらないようにするため、`panic = "abort"` は使わない。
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
  - FFI を呼ぶ PHP クラスを全て preload の対象にし、束縛は `FFI::scope()` で取得する。クラスは `opcache.preload`、`.so` は `ffi.preload` で読み込み、両方を設定する。FPM を root で起動すると `opcache.preload_user` が必須になり、その構成では preload の中で `FFI::load()` を使えないため。
  - `opcache.preload` は 1 ファイルしか指定できないため、アプリの preload からも `require` できる `php/preload.php` を同梱する。先に読み込まれていたクラスは、読み直さない。
  - どちらも `php.ini` で指定する。プール設定の `php_admin_value` は、preload の後に働くため効かない。
  - `ffi.enable=true` は全スクリプトに FFI を開放するため推奨しない。
- **セッションの分離**: `Sandbox::open()` は毎回、新しいワーカープロセスと VM を作る。VM の共有プールや、ID で既存の VM を探す機能は設けない。
  - `Session` の clone と serialize は禁止する。
  - `open()` した PHP プロセスの ID を記録し、fork した子プロセスから使われたら例外にする。子プロセスで破棄されたときは通信路の fd を閉じるだけにし、親の VM には触れない。
  - 利用者やジョブごとに `open()` し、singleton や static 変数に入れないことを文書に明記する（Octane、Swoole、キューのワーカー）。
- **長いセッション**: エージェントでの利用は数分以上続くため、CLI やキューのワーカーを基本とする。セッションはリクエストをまたげない。
- **呼び出し中の占有**: 呼び出しは同期で、実行中は PHP-FPM のワーカー、FrankenPHP のスレッド、Swoole のプロセス全体が塞がる。非同期 API は v0.1.0 に含めない。同時実行数の上限は、利用側の設定とキューで管理する。
- **PHP 側の期限**: `max_execution_time` は、NTS の Linux では CPU 時間だけを数え、VM の待ち時間を含まない。ほかの構成では異なりうるため、当てにしない。FPM の `request_terminate_timeout` は VM の期限より長くする。`.so` は `EINTR` で再試行する。
- 対象は PHP 8.3 以上、NTS / ZTS 両対応。

### 5.3 リソース制限

| 対象 | 手段 |
| --- | --- |
| 時間 | `.so` が期限を監視し、超えたらワーカーを SIGKILL して回収する |
| メモリ | 領域ごとに固定の上限を設ける: ゲスト RAM + タスクのスタック + JIT のコード領域 + 固定分。ワーカーの RSS の上限は、JIT なしで `memory_limit_mb` + 64 MB とし、フォークボムと RAM の枯渇のテストで確かめる（実測では + 20 MB まで） |
| ゲストのメモリの枯渇 | ゲストの OOM killer が大きなプロセスを止める。下記の「ゲストのメモリの枯渇」 |
| フォークボム | プロセスとスレッドの数に上限を設け、超えたら VM を破棄する。下記の「プロセス数の上限」 |
| CPU | ゲストの実行はホストの 1 スレッドまで。使う量は実時間の期限で止める。長いセッションでは正常な CPU 時間の上限が決まらないため、`RLIMIT_CPU` は使わない |
| メモリの rlimit | 内訳を足して決める。`RLIMIT_DATA` = ゲスト RAM + タスクのスタック + 固定分 256 MiB。`RLIMIT_AS` = ガードページ用の予約 8 GiB + タスクのスタック + 固定分。タスクのスタック = カーネルのタスク数の上限 × 640 KiB（120〜360 MiB）。JIT のコード領域は、実装するときに足す |
| その他の rlimit | `RLIMIT_CORE` = 0、`RLIMIT_FSIZE` = 0、`RLIMIT_NOFILE` = 64（使うのは vsock の 16 接続を含めて 23）、`RLIMIT_NPROC` = 0（スレッドを作り終えた後にかけ、プロセスとスレッドを増やせなくする。root には効かないため、seccomp でも断る） |
| 巨大ファイル | ゲストの変更はゲスト RAM 上のみ。ホストのディスクは使わない |
| 巨大出力 | `output_limit_bytes` で打ち切る |
| VM の破棄漏れ | 下記の「破棄漏れへの対策」 |

**プロセス数の上限**

要求されたコマンドが使えるプロセスとスレッドは、合わせて `memory_limit_mb` × 2、最大で 512（64 MiB で 128、128 MiB で 256、256 MiB 以上で 512）。終わったまま回収されていないプロセスも数える。うち 5 個は VM 自身が使う（init、kwbox の hotplug、コンソールのログインシェル、セッションサービスと、コマンドごとの 1 個）。設定項目は設けない。

- **数の理由**: ゲストのカーネルには、ユーザーごとに RAM 1 MiB につき約 4 つの上限が元からある（64 MiB で 245、128 MiB で 497）。先にそちらへ届くと、VM が残ったまま fork だけが失敗し続け、フォークボムが `exited` で終わることもあるため、その半分にする。512 で止めるのは、CPU が 1 つでそれ以上の並列に利点がなく、スタックの上限を小さく保つため。128 MiB の VM で 200 段のパイプライン、100 並列の `xargs`、Python の 200 スレッド、512 MiB で Python の 100 プロセスが動くことを確かめた。
- **数え方**: ゲストの cgroup (`pids.max`) に数えさせる。セッションサービスだけでなく、init とその子も全て入れる。ログインシェルは `user` で動いて `~/.profile` を読み、終わると init が作り直すため、外に残すと、root でなくてもそこから上限なしで増やせる。サービスが入ったことを確かめ、入っていなければ `open` を失敗させる。超える fork をカーネルが断ってコンソールに書いた時点で、ワーカーが VM を止める。ホストからは、終わって回収を待つプロセスと、まだ動いていないプロセスが見えないため、スタックの数だけでは足りない。
- **ゲストの root への備え**: root は cgroup の上限を外せる。基本イメージの `user` も、`sudo` で root になれば同じ。そのため、ワーカーもスタックを作るときに数え、カーネル自身のスレッドなどの 64 を足した数を超えたら VM を止める。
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
   - **リクエストごとに動かない環境**: Swoole、RoadRunner、キューのワーカー。1、2、5 に頼る。FrankenPHP の worker モード（1.14.3、PHP 8.3.38、`dunglas/frankenphp@sha256:2dcf2af5ffa289dd7914f8b2213649aeed4f04d39fa01d177803508a5f413750` で確認）も同じで、ワーカーのスクリプトが終わるときにだけ動く。
   - **VM が残り、5 で止まる場合**: shutdown 関数かデストラクターが致命的エラー、例外、`exit()` で終わり、PHP が残りを呼ばないとき（先に登録された関数の失敗、その中で開いたセッションを含む。正常なリクエストの後でも起きる）。古い PHP（8.3.14 で確認）で、再帰が `memory_limit` を使い切ったとき。
   - **結果が残る場合**: `.so` の関数が戻った直後、PHP がポインタを受け取る前に `max_execution_time` のエラーが起きると、VM は閉じるが、その結果 1 つはプロセスが終わるまで残る。Linux の NTS は CPU 時間で数えるため起きにくいが、FrankenPHP は実時間で数えるため、`exec` の途中で過ぎると起きる（3 MB の出力で、1 回に約 2.9 MB の増加を実測した）。直すには、結果を `.so` の側でもセッションに結び付ける必要があり、C ABI の変更になるため、まだ行わない。
4. **PHP プロセスの終了**: ワーカーが通信路の切断を検知して終了する。`PR_SET_PDEATHSIG` は、親プロセスではなく起動したスレッドの終了で届き、ZTS や FrankenPHP で誤って働くため使わない。他のワーカーが通信路を引き継いで切断が伝わらなくなるのを防ぐため、`.so` が開く fd には全て close-on-exec を付ける。fork した子プロセスが通信路を持ち続ける場合は、5 で止まる。
5. **期限**: `idle_timeout_ms` と `session_timeout_ms` はワーカー自身が、カーネルとは別のスレッドで監視して終了する。PHP 側の状態にも、ゲストの状態にも依存しない。待つのは要求の間だけで、理由は通信路と終了コードの両方で伝える。起動したのに設定が届かないときは、60 秒で終了する。

自分で終了したワーカーは、`.so` が次の呼び出し時に回収する。停止には pidfd を使い、再利用された PID を誤って止めないようにする。このため、ホストには Linux 5.4 以上が要る。他のコードに先に回収されていてもエラーにしない。

### 5.4 JIT

**接続方法**: カーネルはゲストの実行を `kw_run`、アドレス空間の変更を `kw_set_pgd`、`kw_flush_tlb_all`、`kw_flush_tlb_range` で行う。wasm2c の変換後はどれも普通の C 関数なので、ビルド時に定義を改名し、JIT 側の関数に差し替える（同じファイル内からも呼ばれるため、リンカの置き換えでは漏れる）。フラッシュと `kw_set_pgd` は、元の関数と JIT の両方を呼ぶ。排他モニタは、固定した版のカーネルが `kw_run` の前に解除しているため、差し替えた関数では触らない（JIT が自分のモニタを持つときは、入口で毎回解除する）。go-linux は別のカーネルビルドを使うため、接続部分は流用できない。kwemu 自身の JIT は使わない (`kw_host_jit_caps` は 0)。

**動作**: 変換できる命令は機械語で実行し、未対応の命令は元の `kw_run`（kwemu）に任せる。対応命令が少ない段階でも正しく動くため、段階的に実装できる。

**安全性**: 信頼できないコードから機械語を作るため、次を必須とする。
- 変換器とは独立した検証器が、機械語を実行前に検査する。次を確認し、通らないブロックは kwemu で実行する。
  - メモリアクセスが、読み書きの権限を確認した上でゲストのメモリ内に収まる（投機実行中も含む）。
  - 分岐がブロックと所定の出口の外へ出ない。ループは必ず命令数の上限を消費する。
  - 予約レジスタとスタックポインタを壊さず、ホストのアドレスをゲストに見せない。
- 同じ仮想アドレスを、書き込み可能かつ実行可能にしない。コード領域は同じメモリを書き込み用と実行用の 2 か所に写し、seccomp の適用前に確保する。JIT が無効なら実行可能領域を作らない。
- 設定 `jit` の既定値は `false`。Phase 4 の検査を通った時点で、既定で有効にするか判断する。

**更新時の確認**: unkernel の版を上げるときは、`KW_ABI_VERSION`、構造体の配置、対応命令を照合する。aarch64 ホストでは、命令キャッシュの同期と、ホストにない拡張命令を kwemu に任せる判定も必要。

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
images/
  fetch.sh          基本イメージの版と SHA-256、取得
  build-python.sh   基本イメージに Python を足した erofs イメージの作成
bench/              Python 入りのイメージの確認と、速度の測定。手元で動かし、CI には入れない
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
- **完了条件（速度、aarch64）**: JIT なしに比べ、シェルのループと `sha256sum` が 8 倍以上速い（go-linux の公表値 12〜13 倍に余裕を加えた値。ネイティブ比は実測後に定める）。
- **見直し条件**: 手順 2 の時点でシェルのループが 2 倍に届かなければ、続行するか判断する。

### Phase 4: 堅牢化と v0.1.0 の公開
- CLI と FPM での 1 万回の連続実行で、ゾンビプロセスと fd の漏れがなく、1,000 回目以降の PHP プロセスの RSS の増加が 5 MB 以内。
- PHP 8.3 以上の各版、NTS / ZTS で結合テストが通る。FrankenPHP の worker モードで、複数スレッドから別々のセッションを同時に使える。
- JIT の検証器、ホスト関数、フレーム解析のファジング（対象ごとに 24 時間でクラッシュ 0）、`.so` の AddressSanitizer / Valgrind 検査。
- `catch_unwind` による panic 防御を、全ての公開関数でテストする。
- x86_64 / aarch64 のビルド手順とライセンス文書の整備。ビルド済みバイナリの配布は、安定後に改めて判断する。
- unkernel をソースからビルドしたカーネルでも起動することを確認する。
- `v0.1.0` のタグを付け、ソースを公開する。

### v0.2.0: エージェントごと VM で動かす
- 許可リスト式ネットワーク（既定は全て遮断）。仲介はワーカー側に置き、VM が外に触れる経路をワーカーだけに絞る。
- API キーの中継。キーはホスト側で付け、VM には渡さない。
- 逐次の入出力。FFI のコールバックではなく、PHP から順に読み取る関数で提供する。
- 長時間の実行管理（中止、無応答の検知）と、エージェント入りイメージ。
- 着手前に、エージェントが実用的な速度で動くかを go-linux の VM で測る。

### 時期未定
スナップショットによる起動短縮（go-linux の公表値で復元 2〜3 ms）、x86_64 ゲスト。

## 8. 主なリスク

| リスク | 対応 |
| --- | --- |
| 計算が遅く用途に合わない | Phase 1 で測り、JIT の目標値は変えないと決めた（§3）。Phase 3 で同じ測定を繰り返す |
| JIT の実装が長引く | kwemu に任せる構造で段階的に進め、Phase 2 までの成果は JIT なしで使える状態に保つ |
| JIT の欠陥による脱出や計算の誤り | 検証器、差分テスト、ワーカー分離、既定は無効 |
| unkernel への依存（新しく、変化が速い） | 版の固定、ソースの保管、起動テスト |
| 変換コードやホスト関数の欠陥による脱出 | ワーカー分離、seccomp、ファジング |
| PHP の `disable_functions` で `exec` / `proc_open` が禁止 | 影響なし。ワーカーは `.so` が OS の機能で直接起動する |
| FFI が禁止 | `.so` を使えない。`proc_open` が使えるなら、PHP からワーカーを直接起動する経路を後から足せる |
| OS やコンテナの設定でプロセス起動が禁止 | 別に起動しておいたワーカーへ Unix ソケットで接続する方式を後から足せる。v0.1.0 では対象外 |
| Python の起動が遅い | Phase 1 の測定では約 0.4 秒で、スナップショットは前倒ししないと決めた（§3）。JIT の後に測り直す |
| 1 つのセッション内で、前のコマンドの影響が残る | 仕様として明記する。信頼の境界が異なる利用者には、必ず別のセッションを使う |
