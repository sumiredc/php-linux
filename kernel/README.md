# カーネルのビルド

unkernel の配布版を取得し、SHA-256 を確かめ、wasm2c で C に変換して静的ライブラリにする。Docker が必要。

```sh
kernel/build.sh         # ビルド。入力が前回と同じなら何もしない。並列数は JOBS (既定 4)
kernel/build.sh check   # 出力の検査と、SHA-256 の不一致などのテスト
```

## 出力 `kernel/out/`

コミットしない。ビルドしたマシンの CPU 用の物だけが入る。

| パス | 内容 |
| --- | --- |
| `libkernel.a` | 変換したカーネル。実行ファイル用 (`-fPIE`) で、共有ライブラリには入れられない |
| `include/kernel.h` | wasm2c が生成した宣言 |
| `include/wasm-rt.h` | [自作のランタイムの宣言](include/wasm-rt.h)。実装側が守る条件もここに書く |
| `initrd`、`cmdline` | カーネルに渡す initramfs と起動引数。`cmdline` の終わりに改行や NUL はない |
| `key` | 入力から決まるキー。`kernel/build.sh key` と同じなら最新 |

ビルドに失敗すると `kernel/out/` は残らない。途中の物は `kernel/build/` に置く。

## リンクする側が用意する物

- `w2c_unkernel_*`、`w2c_wasi__snapshot__preview1_*`、`w2c_env_memory`: ホスト関数。`kernel.h` を参照
- `w2c_kernel_kw_run`、`w2c_kernel_kw_set_pgd`、`w2c_kernel_kw_flush_tlb_all`、`w2c_kernel_kw_flush_tlb_range`: JIT が差し替える関数。元の関数は `kwemu_kw_*` に改名してある (`hook.sh`)
- `wasm_rt_*`: `include/wasm-rt.h` を参照
- `libm`: `floor`、`sqrt` など。リンクの順番は `libkernel.a` より後にする

起動の順番は、`w2c_env_memory` が返すメモリを確保する → `wasm2c_kernel_instantiate` → タスク用のスタックの上で `w2c_kernel_0x5Fstart`。

## 使うカーネル

配布版の `unkernel.wasm` の本体（1 CPU 用）をそのまま変換する。同梱の `unkernel.kernel.smp.kwpatch` と、別に配布される `unkernel-smp.wasm` は複数 CPU 用で、共有メモリとスレッドが必要なため使わない。

## CI

キャッシュするのは `kernel/out/` だけで、キーは `kernel/` の入力全てと CPU から決まる。`main` で保存し、PR は参照だけにする。作り直すには、CI の workflow を `main` で手動実行する。

```sh
gh workflow run ci.yml --ref main
```

## 補足

- wasm2c 付属のランタイム (`wasm-rt*`) は含まない。ただし、wasm2c が変換結果に書き出す補助コード (Apache-2.0) は `libkernel.a` に入る。バイナリを配る前に扱いを確認する (PRD §2.4)。
- ビルド用コンテナの gcc などは版を固定していない。更新しても `key` は変わらないため、取り込むときは `main` で workflow を手動で動かす。
