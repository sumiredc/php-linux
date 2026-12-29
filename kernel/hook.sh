#!/usr/bin/env bash
# 変換後の C のうち、ワーカーの JIT (PRD §5.4) が差し替える関数の定義を kwemu_* に改名する。
# 呼び出しは元の名前のまま残り、ワーカーの同じ名前の関数に届く。定義と同じファイルからも呼ばれるため、
# リンク時の差し替えでは漏れる。
# 使い方: hook.sh <変換後の C のディレクトリ>
set -euo pipefail
cd "$1"

hook() { # 戻り値の型 名前 引数の数 呼び出しの数
  local type=$1 name=$2 count=$3 calls=$4 found old=w2c_kernel_$2 new=kwemu_$2 types='w2c_kernel*' args='w2c_kernel* instance' i
  for ((i = 0; i < count; i++)); do
    types+=', u64'
    args+=", u64 var_p$i"
  done
  # 引数の型まで一致する宣言と定義が 1 つずつなければ、Rust の側とずれているため失敗させる
  local declaration="$type $old($types);" definition="$type $old($args) {" file
  [[ $(grep -cxF -- "$declaration" kernel-impl.h) == 1 ]] ||
    { echo "$name の宣言が想定と違う: $declaration" >&2; exit 1; }
  [[ $(cat -- *.c | grep -cxF -- "$definition") == 1 ]] ||
    { echo "$name の定義が想定と違う: $definition" >&2; exit 1; }
  file=$(grep -lxF -- "$definition" *.c)
  # 元の宣言は、呼び出しのために残す
  sed -i "s/^$type $old(.*);\$/&\n$type $new($types);/" kernel-impl.h
  sed -i "s/^$type $old(\(.*{\)\$/$type $new(\1/" "$file"
  [[ $(grep -cxF -- "$type $new($types);" kernel-impl.h) == 1 && $(grep -cxF -- "$type $new($args) {" "$file") == 1 ]] ||
    { echo "$name を改名できない" >&2; exit 1; }
  # 数が減ったら、呼び出し元に展開されて差し替えを通らない所があるかもしれない。中身を見てから数を直す
  found=$(cat -- *.c | grep -oF -- "$old(" | wc -l)
  ((found == calls)) || { echo "$name の呼び出しの数が想定と違う: $found (想定は $calls)" >&2; exit 1; }
  echo "$name: $file"
}

# kw_set_pgd と kw_flush_tlb_all は、最適化で cpu の引数が消えている (CPU は 1 つで、場所が決まっているため)
hook u32 kw_run 2 3
hook void kw_set_pgd 1 3
hook void kw_flush_tlb_all 0 2
hook void kw_flush_tlb_range 3 6
