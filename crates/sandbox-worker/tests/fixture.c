/* SPDX-License-Identifier: GPL-2.0-only */
/* 変換後の C と同じ形でランタイムを使う関数。実際のヘッダーを通して、Rust 側と合うことも確かめる。 */
#include <stddef.h>
#include "wasm-rt.h"

/* ---- 構造体の配置 ---- */

const size_t fx_memory_layout[] = {
    sizeof(wasm_rt_memory_t),          offsetof(wasm_rt_memory_t, data),
    offsetof(wasm_rt_memory_t, size),  offsetof(wasm_rt_memory_t, pages),
    offsetof(wasm_rt_memory_t, max_pages)};
const size_t fx_funcref_layout[] = {
    sizeof(wasm_rt_funcref_t), offsetof(wasm_rt_funcref_t, func_type),
    offsetof(wasm_rt_funcref_t, func), offsetof(wasm_rt_funcref_t, func_tailcallee),
    offsetof(wasm_rt_funcref_t, module_instance)};
const size_t fx_table_layout[] = {
    sizeof(wasm_rt_funcref_table_t), offsetof(wasm_rt_funcref_table_t, data),
    offsetof(wasm_rt_funcref_table_t, size), offsetof(wasm_rt_funcref_table_t, max_size)};
const uint64_t fx_reserve_bytes = WASM_RT_MEMORY_RESERVE_BYTES;

/* ---- メモリ。load / store は検査せず、ガードページに任せる ---- */

static uint8_t* at(const wasm_rt_memory_t* m, uint32_t address, uint32_t offset) {
  return &m->data[(uint64_t)address + offset];
}

uint64_t fx_load8(const wasm_rt_memory_t* m, uint32_t address, uint32_t offset) {
  return *at(m, address, offset);
}

uint64_t fx_load64(const wasm_rt_memory_t* m, uint32_t address, uint32_t offset) {
  uint64_t value;
  wasm_rt_memcpy(&value, at(m, address, offset), sizeof value);
  return value;
}

void fx_store8(const wasm_rt_memory_t* m, uint32_t address, uint32_t offset, uint64_t value) {
  *at(m, address, offset) = (uint8_t)value;
}

void fx_store64(const wasm_rt_memory_t* m, uint32_t address, uint32_t offset, uint64_t value) {
  wasm_rt_memcpy(at(m, address, offset), &value, sizeof value);
}

static void check_range(const wasm_rt_memory_t* m, uint32_t address, uint32_t n) {
  if (UNLIKELY((uint64_t)address + n > m->size))
    wasm_rt_trap(WASM_RT_TRAP_OOB);
}

void fx_fill(const wasm_rt_memory_t* m, uint32_t dest, uint32_t value, uint32_t n) {
  check_range(m, dest, n);
  __builtin_memset(m->data + dest, (int)value, n);
}

void fx_copy(const wasm_rt_memory_t* m, uint32_t dest, uint32_t src, uint32_t n) {
  check_range(m, dest, n);
  check_range(m, src, n);
  __builtin_memmove(m->data + dest, m->data + src, n);
}

/* ---- テーブル ---- */

static const char type_a[32] = "a";
static const char type_a_copy[32] = "a";
static const char type_b[32] = "b";

static uint32_t add_one(void* instance, uint32_t value) {
  return *(uint32_t*)instance + value + 1;
}

/* 0: 正しい関数、1: 型だけ違う、2 以降: 空 */
void fx_table_init(wasm_rt_funcref_table_t* table, uint32_t elements, uint32_t* instance) {
  wasm_rt_allocate_funcref_table(table, elements, UINT32_MAX);
  table->data[0] = (wasm_rt_funcref_t){type_a_copy, (wasm_rt_function_ptr_t)add_one, {NULL}, instance};
  table->data[1] = (wasm_rt_funcref_t){type_b, (wasm_rt_function_ptr_t)add_one, {NULL}, instance};
}

uint32_t fx_call_indirect(const wasm_rt_funcref_table_t* table, uint32_t index, uint32_t value) {
  if (UNLIKELY(index >= table->size))
    wasm_rt_trap(WASM_RT_TRAP_CALL_INDIRECT);
  const wasm_rt_funcref_t* f = &table->data[index];
  if (UNLIKELY(!f->func || (f->func_type != type_a && __builtin_memcmp(f->func_type, type_a, 32))))
    wasm_rt_trap(WASM_RT_TRAP_CALL_INDIRECT);
  return ((uint32_t (*)(void*, uint32_t))f->func)(f->module_instance, value);
}

/* ---- 命令の trap ---- */

int32_t fx_div(int32_t a, int32_t b) {
  if (UNLIKELY(b == 0))
    wasm_rt_trap(WASM_RT_TRAP_DIV_BY_ZERO);
  if (UNLIKELY(a == INT32_MIN && b == -1))
    wasm_rt_trap(WASM_RT_TRAP_INT_OVERFLOW);
  return a / b;
}

int32_t fx_trunc(double value) {
  if (UNLIKELY(value != value))
    wasm_rt_trap(WASM_RT_TRAP_INVALID_CONVERSION);
  return (int32_t)value;
}

void fx_unreachable(void) {
  wasm_rt_trap(WASM_RT_TRAP_UNREACHABLE);
}

/* ---- スタック ---- */

uint32_t fx_recurse(uint32_t depth) {
  volatile char buffer[256];
  buffer[0] = (char)depth;
  return depth == 0 ? 0 : fx_recurse(depth - 1) + (uint8_t)buffer[0];
}

/* ガードより大きなフレーム。途中に触れずに飛び越えないことを確かめる */
uint32_t fx_huge_frame(void) {
  volatile char buffer[1 << 20];
  buffer[0] = 1;
  return (uint8_t)buffer[0];
}

/* スタックを size バイト使ってから callback を呼ぶ */
void fx_consume(uint32_t size, void (*callback)(void)) {
  __attribute__((unused)) volatile char buffer[size + 1];
  buffer[0] = 1;
  buffer[size] = 2;
  callback();
  __asm__ volatile("");
}

/* C のフレームを挟んで Rust を呼ぶ */
void fx_callback(void (*callback)(void*), void* argument) {
  callback(argument);
  __asm__ volatile(""); /* 末尾呼び出しにさせず、このフレームを残す */
}
