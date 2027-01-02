// SPDX-License-Identifier: MIT
// sandbox-headers が生成した。直接編集しない

#ifndef PHP_LINUX_SANDBOX_H
#define PHP_LINUX_SANDBOX_H

#include <stddef.h>
#include <stdint.h>

// この ABI の版。関数、設定、結果のどれかの互換性がなくなる変更で上げる。
#define SANDBOX_ABI_VERSION 1

// 1 回の呼び出しの結果。
typedef struct sandbox_result sandbox_result;

// 1 つの VM。
//
// 複数のスレッドから同時に使ってはならない。別々のセッションは、同時に使える。
//
// fork した子プロセスでは使えない。`sandbox_exec` とファイル操作は `invalid_request` を返し、`sandbox_close` は
// 子プロセスの側の後始末だけをする。どちらも、親プロセスの VM には影響しない。
typedef struct sandbox_session sandbox_session;

#ifdef __cplusplus
extern "C" {
#endif // __cplusplus

// この `.so` の版。静的領域にあり、解放しない。
const char *sandbox_version(void);

// この `.so` の `SANDBOX_ABI_VERSION`。呼び出し側が想定する値と違えば、他の関数を使わない。
uint32_t sandbox_abi_version(void);

// ワーカーを起動し、VM が使えるようになるまで待つ。
//
// `config_json` は JSON のオブジェクト。既定値だけなら `{}` を渡す。成功すると `status` は `ok` で、
// `*out` にセッションが入る。失敗すると `*out` は NULL になる。`out` が NULL なら `invalid_request`。
//
// | フィールド | 型 | 既定値 | 内容 |
// | --- | --- | --- | --- |
// | `memory_limit_mb` | 整数 | 128 | ゲストの RAM。64 から 2048 |
// | `image` | 文字列か null | null | イメージの登録名。null なら既定のイメージ |
// | `boot_timeout_ms` | 整数 | 5000 | この関数の期限。1 から 86400000 |
// | `io_timeout_ms` | 整数 | 5000 | `sandbox_write_file` と `sandbox_read_file` 1 回の期限。1 から 86400000 |
// | `session_timeout_ms` | 整数 | 600000 | セッション全体の期限。この関数の始まりから数える。1 から 86400000 |
// | `idle_timeout_ms` | 整数 | 120000 | 最後の呼び出しの完了から、次の呼び出しまでの期限。1 から 86400000 |
// | `jit` | 真偽値 | false | ゲストの計算に JIT を使う。長い計算は数倍から十数倍速くなるが、この関数は遅くなり、メモリも多く使う。実行できるメモリを確保できない環境では失敗する |
//
// 未知のフィールドと範囲外の値は、無視せずに `invalid_request` にする。同じ名前のフィールドが複数あれば、
// 最後の物を使う。
//
// イメージは、`.so` と同じディレクトリの `php-linux-images.json` に登録する。
//
// ```json
// {"default": "alpine", "images": {"alpine": "alpine.erofs", "python": "/srv/images/python.erofs"}}
// ```
//
// - `images` は、登録名とファイルのパス。相対パスは、設定ファイルのあるディレクトリから数える。`default` は、
//   `image` が null のときに使う登録名。どちらも必須で、他の項目は書けない
// - 登録名は、英小文字、数字、`.`、`_`、`-` だけの 1 から 64 文字で、先頭は英小文字か数字
// - 登録名の形でない `image` (パスや空の文字列) と、登録されていない名前は `invalid_request`
// - 設定ファイルがないか正しくない、イメージを開けない、イメージが要件を満たさないときは `engine_error`
//
// 成功したときは、指定したイメージで起動したことを確かめてあり、`user` が書き込める `/work` がある。
//
// # 期限
//
// `boot_timeout_ms`、`timeout_ms` (`sandbox_exec`)、`io_timeout_ms` のどれかを過ぎると、VM を破棄して
// `timeout` を返す。0 (無期限) は指定できない。要求の送信、ゲストが読まない stdin、答えない VM も含めて、
// 関数の始まりから実時間で数える。ホストの時刻の変更には影響されず、サスペンド中は進まない。
//
// 実際の期限は、それぞれの値と、`session_timeout_ms` の残りの短い方。`error.code` は、前者なら `timeout`、
// 後者なら `session_timeout` になる。
//
// `session_timeout_ms` と `idle_timeout_ms` は、ワーカーも自分で監視し、呼び出しがなくても終了する。
// 次の呼び出しがワーカーを回収し、`session_closed` を返す。`error.code` は、`session_timeout`、
// `idle_timeout`、`worker_died` (それ以外の理由で VM がない) のどれか。呼び出しの間は、`idle_timeout_ms` を
// 数えない。
//
// 期限の後には、ワーカーを SIGKILL して回収する時間だけがかかる。普通は数十ミリ秒までで、ワーカーがホストの
// カーネルの中で止まっていても、2 秒で諦めて戻る。諦めたら `sandbox_close` がもう一度回収する。この関数の
// 失敗では回収する機会がなく、呼び出し元が終わるまでゾンビとして残る。
//
// ワーカーとイメージのファイルを開くのと、プロセスの起動は、途中でやめられない。遅いファイルシステムに
// 置くと、その分だけ遅れる。
//
// 戻り値は NULL にならない。`sandbox_result_free` で解放する。
//
// # Safety
//
// `config_json` は `config_len` バイトを読めること。`out` は NULL か、書き込めること。
sandbox_result *sandbox_open(const char *config_json,
                             size_t config_len,
                             sandbox_session **out);

// コマンドを実行し、終わるまで待つ。
//
// `request_json` は JSON のオブジェクト。`stdin_data` は、`stdin_len` が 0 なら NULL でもよい。
// `session` が NULL なら `invalid_request`。
//
// | フィールド | 型 | 既定値 | 内容 |
// | --- | --- | --- | --- |
// | `command` | 文字列の配列 | 必須 | プログラムと引数。シェルは介さない。プログラムは空にできない |
// | `env` | オブジェクト | `{}` | 値は文字列。名前は空にできず、`=` を含められない |
// | `cwd` | 文字列 | `/work` | 空にできない |
// | `user` | 文字列 | `user` | 名前か uid。1 から 64 バイト。既定の `user` は uid 1000 |
// | `timeout_ms` | 整数 | 5000 | この関数の期限。1 から 86400000。詳しくは `sandbox_open` |
// | `output_limit_bytes` | 整数 | 8388608 | stdout と stderr の合計の上限。1 から 1073741824 |
//
// - `env` が空のときは、省略するか `{}` にする。`[]` は `invalid_request` になる
// - 文字列は NUL を含められない。全体で 64 KiB 未満 (引数、`名前=値`、`cwd`、`user` の長さと、
//   それぞれの 3 バイト、固定の 13 バイトの合計が 65535 以下)
// - 未知のフィールドと範囲外の値は、無視せずに `invalid_request` にする。同じ名前のフィールドが複数あれば、
//   最後の物を使う
//
// 期限を過ぎたら `timeout`、stdout と stderr の合計が上限を超えたら `output_limit` を返す。どちらも VM を
// 破棄し、それまでの出力を、合計が上限に収まる分だけ返す。上限ちょうどなら成功する。結果は、
// `sandbox_result_free` まで、上限と同じ量までのメモリを使う。
//
// 戻り値は NULL にならない。`sandbox_result_free` で解放する。結果の `session_alive` が `false` なら
// もう使えないため、`sandbox_close` を呼ぶ。
//
// # Safety
//
// `session` は NULL か、閉じていないセッションであること。`request_json` は `request_len` バイト、
// `stdin_data` は `stdin_len` バイトを、この関数が戻るまで読めること。
sandbox_result *sandbox_exec(sandbox_session *session,
                             const char *request_json,
                             size_t request_len,
                             const char *stdin_data,
                             size_t stdin_len);

// ファイルを書く。なければ作り、あれば置き換える。
//
// `path` は `path_len` バイトの UTF-8 で、NUL で終わらなくてよい。`data` は、`data_len` が 0 なら NULL でも
// よい。成功すると `status` は `ok`。ゲストの `user` (uid 1000) として書く。
//
// - `path` は、ファイルを指す絶対パス。4095 バイトまでで、`/` で区切った名前は 255 バイトまで。相対パス、
//   空の文字列、NUL を含む物、UTF-8 でない物、`/`、`/.`、`/..` で終わる物は `invalid_request`
// - 親ディレクトリがなければ作る (権限は 755)。その後で失敗しても、作ったディレクトリは残る
// - 同じディレクトリの一時ファイル (`.php-linux.` で始まる) に全てを書いてから、置き換える。途中の内容が
//   見えることはなく、失敗したら元のファイルのまま残る
// - 新しいファイルの権限は 644。置き換えるときは、元の読み書きと実行の権限 (下位 9 ビット) を引き継ぐ。
//   持ち主は `user` になり、ハードリンクの他の名前は元の内容のまま残る
//
// 失敗は `file_error` で、`error.code` は次のどれか。VM は使い続けられる。
//
// | `code` | 書き込み | 読み込み |
// | --- | --- | --- |
// | `not_found` | パスの途中がディレクトリでない | 左に加えて、ファイルがない |
// | `permission_denied` | ディレクトリか、既にあるファイルに書けない | 読めない |
// | `not_regular_file` | ディレクトリ、シンボリックリンク、デバイスなど | ディレクトリ、FIFO、デバイスなど |
// | `no_space` | ゲストの空き容量かメモリが足りない | メモリが足りない |
// | `too_large` | | `max_bytes` より大きい |
//
// ゲストの `/bin/sh` や `cat` が壊されているなど、手順そのものを動かせないときは、VM を破棄して
// `engine_error` を返す。`sandbox_open` の `io_timeout_ms` を過ぎたら、VM を破棄して `timeout` を返す。
//
// 戻り値は NULL にならない。`sandbox_result_free` で解放する。`session` が NULL なら `invalid_request`。
//
// # Safety
//
// `session` は NULL か、閉じていないセッションであること。`path` は `path_len` バイト、`data` は
// `data_len` バイトを、この関数が戻るまで読めること。
sandbox_result *sandbox_write_file(sandbox_session *session,
                                   const char *path,
                                   size_t path_len,
                                   const char *data,
                                   size_t data_len);

// ファイルを読む。成功すると `status` は `ok` で、内容を `sandbox_result_stdout` で受け取る。
//
// `path` の条件、失敗の種類、実行するユーザー、期限は `sandbox_write_file` と同じ。失敗したら、期限を過ぎた
// ときも含めて、途中までの内容は返さない。
//
// - 通常のファイルだけを読む。シンボリックリンクは、指す先を読む。FIFO やデバイスは開かない
// - `max_bytes` ちょうどまでは読める。超えたら `too_large` にし、途中までの内容は返さない。0 なら、空の
//   ファイルだけを読める。使うメモリは `max_bytes` に応じて増えるため、受け取れる量にする。ゲストが
//   ファイルの大きさを偽っても、これを超えない
// - `/proc` のファイルのように大きさが 0 と見える物も、中身を読む
//
// 戻り値は NULL にならない。`sandbox_result_free` で解放する。`session` が NULL なら `invalid_request`。
//
// # Safety
//
// `session` は NULL か、閉じていないセッションであること。`path` は `path_len` バイトを、この関数が戻る
// まで読めること。
sandbox_result *sandbox_read_file(sandbox_session *session,
                                  const char *path,
                                  size_t path_len,
                                  size_t max_bytes);

// VM を破棄する。ワーカーを終了させ、回収してから戻る。NULL なら何もしない。
//
// VM の状態に関わらず待たされない。SIGKILL してから 2 秒経っても終わらなければ、回収せずに戻る。
//
// 使えなくなったセッション (`session_alive` が `false`) にも必ず呼ぶ。戻った後の `session` は
// 解放済みで、もう一度閉じることを含め、使ったときの動作は未定義。
//
// # Safety
//
// `session` は NULL か、閉じていないセッションであること。
void sandbox_close(sandbox_session *session);

// 結果のメタデータ。UTF-8 の JSON で、長さを `*len` に書く。
//
// ```json
// {"status": "exited", "exit_code": 0, "signal": null, "duration_ms": 180, "session_alive": true, "error": null}
// ```
//
// `status` は `ok`、`exited`、`signaled`、`start_failed`、`file_error`、`timeout`、`output_limit`、
// `session_closed`、`invalid_request`、`engine_error` のどれか。最初の 3 つ以外では、`error` が
// `{"code": "...", "message": "..."}` になる。`code` は、細かい分類がなければ `status` と同じ値。
//
// `error.message`、終了コード、シグナル、stdout、stderr は、ゲストが自由に決められる。信頼せず、表示や
// ログの前にエスケープする。ゲストが決められる `error.message` は、64 KiB より短い。
//
// 返すポインタは NULL にならず、`sandbox_result_free` まで有効。`len` は NULL でもよい。
//
// # Safety
//
// `result` は NULL か、解放していない結果であること。`len` は NULL か、書き込めること。
const char *sandbox_result_meta(const sandbox_result *result,
                                size_t *len);

// stdout のバイト列。途中に NUL を含みうるため、必ず `*len` を使う。
//
// 返すポインタは NULL にならず、`sandbox_result_free` まで有効。`len` は NULL でもよい。
//
// # Safety
//
// `sandbox_result_meta` と同じ。
const char *sandbox_result_stdout(const sandbox_result *result,
                                  size_t *len);

// stderr のバイト列。使い方は `sandbox_result_stdout` と同じ。
//
// # Safety
//
// `sandbox_result_meta` と同じ。
const char *sandbox_result_stderr(const sandbox_result *result, size_t *len);

// 結果を解放する。NULL なら何もしない。
//
// # Safety
//
// `result` は NULL か、解放していない結果であること。
void sandbox_result_free(sandbox_result *result);

#ifdef __cplusplus
}  // extern "C"
#endif  // __cplusplus

#endif  /* PHP_LINUX_SANDBOX_H */
