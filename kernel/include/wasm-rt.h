/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * 変換後の C が使うランタイムの宣言。wasm2c 付属の wasm-rt.h (Apache-2.0) とは別に、
 * 変換後の C が参照する名前から書き起こした。実装は sandbox-worker が Rust で持つ。
 *
 * 型は全て repr(C) で表せる。列挙型は C の int として扱う。
 *
 * trap の扱い:
 * - trap した VM は続行できない。メモリへの書き込みがどこまで済んだかも決まらない。
 *   ワーカーは VM 全体を終了とし、instance の関数を二度と呼ばない。
 * - trap は wasm_rt_trap の呼び出しと、ガードページへのアクセス (SIGSEGV) の 2 通りで届く。
 *   どちらも小さなタスク用スタックの上で起きる。変換後の C に後始末は要らないため、
 *   そのスタックを捨てて、VM を起動した側のスタックへ切り替えてよい。
 * - シグナルハンドラーの中から直接スタックを切り替えない。SIGSEGV が塞がれたままになり、
 *   次の違反でプロセスが落ちる。ucontext の PC と SP を書き換えて戻るか、マスクを元に戻す。
 * - SIGSEGV の処理は sigaltstack の上で行う (溢れたスタックは使えない)。アドレスが
 *   線形メモリの予約範囲内なら OOB、実行中のタスクのガードページ内なら EXHAUSTION、
 *   それ以外はワーカーの不具合なので、既定の動作に戻して異常終了させる。
 */
#ifndef PHP_LINUX_WASM_RT_H
#define PHP_LINUX_WASM_RT_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#if !defined(__linux__) || !defined(__LP64__) || __BYTE_ORDER__ != __ORDER_LITTLE_ENDIAN__
#error "64 ビット、リトルエンディアンの Linux だけに対応する"
#endif

/* ---- 変換後の C の動作を決める設定 ---- */

/*
 * load / store の範囲検査をガードページに任せる。アドレスは 32 ビットの値と 32 ビットの
 * オフセットの和で、幅は 8 バイト以下なので、必ず data から 2^33 + 6 バイト以内に収まる。
 * この範囲を全て予約しておけば検査の代わりになる。memory.copy / fill / init は
 * この設定に関係なく、size と比べて検査される。
 */
#define WASM_RT_MEMCHECK_GUARD_PAGES 1
#define WASM_RT_MEMORY_RESERVE_BYTES ((UINT64_C(1) << 33) + 65536)

/* セグメントレジスタを使う最適化。スタック切替と衝突し、x86_64 でしか使えない */
#define WASM_RT_ALLOW_SEGUE 0
#define WASM_RT_SANITY_CHECKS 0

/*
 * 呼び出しの深さは数えない。数える変数は全タスクで共有され、タスクを切り替えると狂う。
 * スタック溢れは、タスクごとのスタックの下に置くガードページで検出する。変換後の C は
 * 4 KiB ごとにスタックへ触れるが、libc と Rust の関数は保証がないため、ガードは 64 KiB
 * 以上にする。
 */
#define WASM_RT_STACK_DEPTH_COUNT 0

#define LIKELY(x) __builtin_expect(!!(x), 1)
#define UNLIKELY(x) __builtin_expect(!!(x), 0)
#define wasm_rt_memcpy(dest, src, n) __builtin_memcpy((dest), (src), (n))

/* ---- trap ---- */

typedef enum {
  WASM_RT_TRAP_OOB = 1,                /* メモリかテーブルの範囲外 */
  WASM_RT_TRAP_INT_OVERFLOW = 2,       /* 整数の除算か変換の桁あふれ */
  WASM_RT_TRAP_DIV_BY_ZERO = 3,        /* 整数の 0 除算 */
  WASM_RT_TRAP_INVALID_CONVERSION = 4, /* NaN から整数への変換 */
  WASM_RT_TRAP_UNREACHABLE = 5,        /* unreachable 命令。カーネルの panic もここに来うる */
  WASM_RT_TRAP_CALL_INDIRECT = 6,      /* 間接呼び出しの範囲外、空の要素、型の不一致 */
  WASM_RT_TRAP_EXHAUSTION = 7,         /* スタック溢れ */
} wasm_rt_trap_t;

/*
 * 戻ってはならない。C のフレームの上で呼ばれるため、Rust の panic を外へ出してもいけない。
 */
__attribute__((noreturn, cold)) void wasm_rt_trap(wasm_rt_trap_t code);

/* instantiate が assert で確かめる。シグナル処理の準備が済んでいれば true を返す */
bool wasm_rt_is_initialized(void);

/* ---- 線形メモリ ---- */

/*
 * 変換後の C は data、size、pages を直接読む。
 * - data から WASM_RT_MEMORY_RESERVE_BYTES バイトを PROT_NONE で予約し、先頭の size バイト
 *   だけを読み書き可能にする。size より後ろは必ずアクセス違反になること。
 * - 値は 0 で初期化しておく。size == pages * 65536 を常に保つ。
 * - 変換後の C が動いている間に data を変えない。
 */
typedef struct {
  uint8_t* data;
  uint64_t size;      /* バイト数 */
  uint64_t pages;     /* 64 KiB 単位 */
  uint64_t max_pages; /* 65536 以下 */
} wasm_rt_memory_t;

/*
 * memory.grow。成功なら増やす前のページ数、max_pages を超えるか確保できなければ、何も変えずに
 * UINT32_MAX を返す。今の版のカーネルは呼ばないため、最初から必要な量を確保しておく。
 */
uint64_t wasm_rt_grow_memory(wasm_rt_memory_t* memory, uint64_t delta_pages);

/* ---- 関数テーブル ---- */

/* 関数の型。32 バイトの識別子を指す。ポインタが違っても、中身が同じなら同じ型とみなす */
typedef const char* wasm_rt_func_type_t;

/* 実際の型に戻してから呼ぶ */
typedef void (*wasm_rt_function_ptr_t)(void);

/* 末尾呼び出し用。使わないため fn は常に NULL だが、変換後の C が場所を必要とする */
typedef struct wasm_rt_tailcallee_t {
  void (*fn)(void** instance_ptr, void* tail_call_stack, struct wasm_rt_tailcallee_t* next);
} wasm_rt_tailcallee_t;

/* 変換後の C がこの順で初期化するため、並びを変えない。空の要素は全て NULL */
typedef struct {
  wasm_rt_func_type_t func_type;
  wasm_rt_function_ptr_t func;
  wasm_rt_tailcallee_t func_tailcallee;
  void* module_instance; /* 呼び出しの第 1 引数 */
} wasm_rt_funcref_t;

static const wasm_rt_funcref_t wasm_rt_funcref_null_value = {NULL, NULL, {NULL}, NULL};

/* 変換後の C は data と size を直接読み、呼び出しのたびに範囲、NULL、型を検査する */
typedef struct {
  wasm_rt_funcref_t* data;
  uint32_t size;
  uint32_t max_size;
} wasm_rt_funcref_table_t;

/* 全要素を空にして確保する。失敗したら戻らずにプロセスを終了する */
void wasm_rt_allocate_funcref_table(wasm_rt_funcref_table_t* table, uint32_t elements, uint32_t max_elements);
void wasm_rt_free_funcref_table(wasm_rt_funcref_table_t* table);

/* externref は変換後の C の共通部分が型だけを参照する。カーネルは使わない */
typedef void* wasm_rt_externref_t;
static const wasm_rt_externref_t wasm_rt_externref_null_value = NULL;
typedef struct {
  wasm_rt_externref_t* data;
  uint32_t size;
  uint32_t max_size;
} wasm_rt_externref_table_t;

/* wasm2c_kernel_get_func_type の可変長引数に渡す値の型 */
typedef enum {
  WASM_RT_I32,
  WASM_RT_I64,
  WASM_RT_F32,
  WASM_RT_F64,
} wasm_rt_type_t;

#endif
