#!/usr/bin/env bash
# ビルド手順の失敗すべき場面をテストする。通信はしない。
set -euo pipefail
kernel=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
failures=0

check() { # 名前 期待する終了 (成功/失敗) 出力に含む文字列 コマンド...
  local name=$1 expected=$2 text=$3 actual=成功
  shift 3
  "$@" >"$tmp/log" 2>&1 || actual=失敗
  if [[ $actual == "$expected" ]] && { [[ -z $text ]] || grep -qF -- "$text" "$tmp/log"; }; then
    echo "ok: $name"
  else
    echo "NG: $name (期待: $expected, 実際: $actual)"
    cat "$tmp/log"
    failures=$((failures + 1))
  fi
}

mkdir -p "$tmp/kernel/include"
cp "$kernel"/*.sh "$kernel"/*.py "$kernel/Dockerfile" "$tmp/kernel/"
cp "$kernel/include/wasm-rt.h" "$tmp/kernel/include/"
cd "$tmp/kernel"

pin() { # SHA-256
  printf '[unkernel]\nversion = "test"\nurl = "file://%s"\nsha256 = "%s"\n' "$tmp/asset" "$1" >pins.toml
}

# --- 取得と検証 ---
printf 'asset' >"$tmp/asset"
good=$(sha256sum "$tmp/asset" | cut -d' ' -f1)
bad=${good//[0-9]/a}

pin "$good"
check '正しい SHA-256' 成功 'SHA-256 OK' ./assets.py fetch unkernel "$tmp/fetched"
pin "$bad"
check '違う SHA-256' 失敗 'SHA-256 が違う' ./assets.py fetch unkernel "$tmp/none"
check '違うファイルを残さない' 成功 '' test ! -e "$tmp/none"
check '取得済みのファイルも検証する' 失敗 'SHA-256 が違う' ./assets.py fetch unkernel "$tmp/fetched"

mkdir out
check '違えばビルド全体が失敗する' 失敗 'SHA-256 が違う' ./compile.sh key
check '失敗したら前の出力も残さない' 成功 '' test ! -e out

# --- カスタムセクション ---
printf '\0asm\1\0\0\0\0\4\1axy' >"$tmp/one.wasm"
printf '\0asm\1\0\0\0\0\3\1ax\0\3\1ay' >"$tmp/two.wasm"
check 'セクションを取り出す' 成功 '' ./assets.py section "$tmp/one.wasm" a "$tmp/a"
check '中身が一致する' 成功 '' test "$(cat "$tmp/a")" = xy
check 'セクションがない' 失敗 'ちょうど 1 つ必要' ./assets.py section "$tmp/one.wasm" b "$tmp/b"
check 'セクションが重複' 失敗 'ちょうど 1 つ必要' ./assets.py section "$tmp/two.wasm" a "$tmp/b"

# --- 差し替える関数の改名 ---
converted() { # 定義の行を変える sed の式
  rm -rf "$tmp/c"
  mkdir "$tmp/c"
  cat >"$tmp/c/kernel-impl.h" <<'END'
u32 w2c_kernel_kw_run(w2c_kernel*, u64, u64);
void w2c_kernel_kw_set_pgd(w2c_kernel*, u64);
void w2c_kernel_kw_flush_tlb_all(w2c_kernel*);
void w2c_kernel_kw_flush_tlb_range(w2c_kernel*, u64, u64, u64);
END
  sed "$1" >"$tmp/c/kernel_0.c" <<'END'
u32 w2c_kernel_kw_run(w2c_kernel* instance, u64 var_p0, u64 var_p1) {
void w2c_kernel_kw_set_pgd(w2c_kernel* instance, u64 var_p0) {
void w2c_kernel_kw_flush_tlb_all(w2c_kernel* instance) {
void w2c_kernel_kw_flush_tlb_range(w2c_kernel* instance, u64 var_p0, u64 var_p1, u64 var_p2) {
    var_i0 = w2c_kernel_kw_run(instance, var_j0, var_j1);
END
  local name
  for name in run{,} set_pgd{,,} flush_tlb_all{,} flush_tlb_range{,,,,,}; do
    echo "    w2c_kernel_kw_$name(instance);"
  done >"$tmp/c/kernel_9.c"
}
converted ''
check '定義を改名する' 成功 'kw_run: kernel_0.c' ./hook.sh "$tmp/c"
check '呼び出しは元の名前のまま' 成功 '' test "$(grep -c '^[a-z].* kwemu_kw_' "$tmp/c/kernel_0.c") $(grep -c w2c_kernel_kw_ "$tmp/c/kernel_0.c")" = '4 1'
check '宣言は両方とも残る' 成功 '' test "$(grep -c kwemu_kw_ "$tmp/c/kernel-impl.h") $(grep -c w2c_kernel_kw_ "$tmp/c/kernel-impl.h")" = '4 4'
check '改名済みなら失敗' 失敗 'kw_run の定義が想定と違う' ./hook.sh "$tmp/c"
converted '/kw_flush_tlb_all/d'
check '定義がなければ失敗' 失敗 'kw_flush_tlb_all の定義が想定と違う' ./hook.sh "$tmp/c"
converted 's/kw_set_pgd(.*/kw_set_pgd(w2c_kernel* instance) {/'
check '引数が違えば失敗' 失敗 'kw_set_pgd の定義が想定と違う' ./hook.sh "$tmp/c"
converted ''
cp "$tmp/c/kernel_0.c" "$tmp/c/kernel_1.c"
check '定義が 2 つあれば失敗' 失敗 'kw_run の定義が想定と違う' ./hook.sh "$tmp/c"
converted ''
sed -i '$d' "$tmp/c/kernel_9.c"
check '呼び出しが減れば失敗' 失敗 'kw_flush_tlb_range の呼び出しの数が想定と違う: 5' ./hook.sh "$tmp/c"

# --- キー ---
before=$(./build.sh key)
echo '# 変更' >>README.md
check '文書だけならキーは同じ' 成功 '' test "$(./build.sh key)" = "$before"
for file in pins.toml Dockerfile compile.sh hook.sh assets.py include/wasm-rt.h; do
  before=$(./build.sh key)
  echo >>"$file"
  check "$file でキーが変わる" 成功 '' test "$(./build.sh key)" != "$before"
done

exit $((failures > 0))
