# `.so` のメモリ検査

```sh
ci/memory.sh            # 全て
ci/memory.sh asan       # Rust と C のテストを AddressSanitizer で
ci/memory.sh valgrind   # PHP のテストを Valgrind で
ci/memory.sh defects    # わざと欠陥を入れた写しで、上の 2 つが見つけることを確かめる
```

誤りが 0、definite と indirect の漏れが 0 でなければ失敗する。`heavy.yml` の `memory` ジョブ (x86_64) でも同じ物を動かす。

| | ASan | Valgrind |
| --- | --- | --- |
| 動かす物 | `sandbox-ffi` と `sandbox-proto` の全てのテスト。`.so` を読み込む物、C からリンクする物 (`program.c`)、panic の防御 (`fault.rs`) を含む | PHP の VM のテストと、PHP の終わり方 (`endings.php`) |
| `.so` | nightly (`fuzz/` と同じ版)、最適化なし | 配布する物と同じ版と最適化 |
| 見つけられない物 | 初期化していない値、static 変数にたまる物、fork した子での漏れ (どれも Valgrind は見つける) | 確保した範囲の中での読み違い |

- ワーカーは対象外で、通常のビルドを使う。seccomp と rlimit のため、ASan では動かない。
- 標準ライブラリはビルド済みの物なので、その中だけで起きる範囲外のアクセスは、ASan では一部しか見つからない。Valgrind では見つかる。
- C のプログラム自身のコードには、ASan の計測が入らない。見つかるのは、`.so` の中の誤りと漏れ、二重解放。

## 除いた物

- **Valgrind で動かさない PHP のテスト**: `valgrind-excluded.txt` に、理由と、データセットまでの名前を書く。書いた名前がないか、残りの全てが動かなければ失敗するため、テストを足しても黙って除かれることはない。PHP-FPM を使うテストだけは、`fpm` グループごと除く。FPM を使わないテストを、このグループに入れない。
- **抑制リスト**: `valgrind.supp` と `lsan.supp`。どれも PHP かテストが確保した物だけで、`.so` のフレームには一致しない。

## PHP が途中で終わるとき

`.so` から受け取った結果とセッションは、PHP の `Handle` が持ち、リクエストの終わりに返す。`exit()`、例外、`memory_limit`、`max_execution_time`、シグナルハンドラーの中の `exit()` のどれでも漏れは 0 とし、`endings.php` で確かめる。

例外は 1 つだけある。`max_execution_time` を止められない環境 (`disable_functions` など) で、`.so` の呼び出し中に期限が来ると、PHP は戻り値を変数に入れる前にエラーになる。**このときの結果 1 つは、漏れとして受け入れる。**

- PHP のコードからは、受け取る前のポインタを知る方法がない。`.so` がセッションごとに結果を覚え、`sandbox_close` で解放することもできない。結果は `sandbox_result_free` まで有効だと ABI で約束しており、閉じた後に結果を読む、正しい呼び出し側を壊す。
- 残るのは、その 1 回の結果 (最大で `outputLimitBytes` ほど) だけ。VM は閉じる。CLI ではプロセスの終わりに消え、PHP-FPM では `pm.max_requests` でプロセスが入れ替わるまで残る。避け方はリポジトリの `README.md` にある。

抑制はせず、`time-limit-in-call` で、漏れがちょうど結果 1 つ (4 ブロック) であることを確かめる。増えても、なくなっても失敗する。

PHP が SIGKILL などで終わるときは、`.so` が後始末をする機会がなく、メモリは OS が回収するため、検査しない。

## 見つかったとき

報告は出力に、関数名と行番号付きで出る。Valgrind の「uninitialised value」は、`VALGRIND_OPTS=--track-origins=yes` を付けて動かすと、値を確保した場所も出る。

## 仕組みを変えるとき

- ASan で作った `.so` は、実行ファイルの側に ASan のランタイムがないと読み込めない。Rust のテストには `-rdynamic` を、C のプログラムには `SANDBOX_TEST_CC_ARGS` で、Rust に付属するランタイムを渡す。
- `defects/*.patch` は、`crates/sandbox-ffi/src/lib.rs` に当てる欠陥。周りのコードを変えて当たらなくなったら、作り直す。
- Valgrind が `pidfd_send_signal` に対応したら、SIGKILL を理由に除いたテストを戻す。
