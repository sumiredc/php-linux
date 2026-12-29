#!/usr/bin/env bash
# 出力がそろっているか、ライブラリの記号が想定どおりかを確認する。Linux で動かす (binutils が必要)。
# 使い方: check.sh [出力ディレクトリ]
set -euo pipefail
cd "$(dirname "$0")"
out=${1:-out}

fail() { echo "NG: $*" >&2; exit 1; }

for file in key cmdline initrd libkernel.a include/kernel.h include/wasm-rt.h; do
  [[ -s $out/$file ]] || fail "$out/$file がないか空"
done
cmp -s include/wasm-rt.h "$out/include/wasm-rt.h" || fail 'wasm-rt.h がリポジトリの物と違う'
[[ $(od -An -tx1 -N2 "$out/initrd" | tr -d ' ') =~ ^(1f8b|3037)$ ]] || fail 'initrd が gzip でも cpio でもない'

case $(uname -m) in
  x86_64) machine='X86-64' ;;
  aarch64) machine='AArch64' ;;
  *) fail "対応しない CPU: $(uname -m)" ;;
esac
machines=$(readelf -h "$out/libkernel.a" | sed -n 's/^ *Machine: *//p' | sort -u)
[[ $machines == *"$machine" && $machines != *$'\n'* ]] || fail "CPU が違う: $machines"

defined=$(nm -g --defined-only "$out/libkernel.a" | awk 'NF == 3 { print $3 }' | sort -u)
undefined=$(nm -g --undefined-only "$out/libkernel.a" | awk 'NF == 2 { print $2 }' | sort -u)
imports=$(comm -13 <(echo "$defined") <(echo "$undefined"))

# 起動に使う関数と、JIT が差し替えた元の関数 (hook.sh)
for name in wasm2c_kernel_{instantiate,free,get_func_type,min_env_memory,max_env_memory} \
  w2c_kernel_{0x5Fstart,ret_from_fork,kw_resume,wasm_host_irqs,kw_abi_version} \
  kwemu_kw_{run,set_pgd,flush_tlb_all,flush_tlb_range}; do
  grep -qx "$name" <<<"$defined" || fail "$name がない"
done
# カーネルからの呼び出しは、ワーカーの関数に届く
for name in w2c_kernel_kw_{run,set_pgd,flush_tlb_all,flush_tlb_range}; do
  grep -qx "$name" <<<"$imports" || fail "$name が差し替えられていない"
done

# ランタイムは sandbox-worker が持つ。wasm2c 付属の実装 (Apache-2.0) を混ぜない
! grep -E '^_?wasm_rt_' <<<"$defined" || fail 'ランタイムの実装が入っている'

# 外に求めてよいのは、ホスト関数、JIT が差し替える関数、自作ヘッダーで宣言したランタイム、libc、libm、libgcc だけ
allowed='w2c_(env|unkernel|wasi__snapshot__preview1)_.+'
allowed+='|w2c_kernel_kw_(run|set_pgd|flush_tlb_all|flush_tlb_range)'
allowed+='|wasm_rt_(trap|is_initialized|grow_memory|allocate_funcref_table|free_funcref_table)'
allowed+='|mem(cpy|move|set|cmp)|__assert_fail|_GLOBAL_OFFSET_TABLE_'
allowed+='|(floor|ceil|trunc|nearbyint|sqrt|__isnan)f?|__popcount[ds]i2'
! grep -vxE "$allowed" <<<"$imports" || fail '想定外の外部参照がある'

echo "OK: $(du -h "$out/libkernel.a" | cut -f1) $machine, 外部参照 $(wc -l <<<"$imports") 個"
