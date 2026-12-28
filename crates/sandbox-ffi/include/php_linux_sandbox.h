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
