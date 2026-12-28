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
// fork した子プロセスでは使えない。`sandbox_exec` は `invalid_request` を返し、`sandbox_close` は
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
// | `jit` | 真偽値 | false | `true` には、まだ対応していない |
//
// 未知のフィールド、まだ対応していないフィールド (期限など)、範囲外の値は、無視せずに
// `invalid_request` にする。同じ名前のフィールドが複数あれば、最後の物を使う。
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
//
// - `env` が空のときは、省略するか `{}` にする。`[]` は `invalid_request` になる
// - 文字列は NUL を含められない。全体で 64 KiB 未満 (引数、`名前=値`、`cwd`、`user` の長さと、
//   それぞれの 3 バイト、固定の 13 バイトの合計が 65535 以下)
// - 未知のフィールド、まだ対応していないフィールド (`timeout_ms` など)、範囲外の値は、無視せずに
//   `invalid_request` にする。同じ名前のフィールドが複数あれば、最後の物を使う
//
// stdout と stderr の合計が 8 MiB を超えると、VM を破棄して `output_limit` を返す。時間の期限はまだない。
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

// VM を破棄する。ワーカーを終了させ、回収してから戻る。NULL なら何もしない。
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
// ログの前にエスケープする。`error.message` は、約 512 KiB まで長くなりうる。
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
