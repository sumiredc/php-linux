# unkernel を自分たちでビルドする

unkernel の配布が止まったときに備えて、手元に残した材料だけで `unkernel.wasm` (1 CPU 用) を作る手順。普段のビルドは配布版を使い (`kernel/build.sh`)、ここは使わない。CI でも動かさない。

x86_64 の Docker が必要。材料は約 1.1 GB、ビルド中は Docker の中に 5 GB ほど (上流の案内の値) を使う。

```sh
unkernel/fetch.sh <材料の置き場所>                    # 材料を取得し、固定値と照合する。通信するのはここだけ
unkernel/build.sh <材料の置き場所> <出力先>           # 通信なしでビルドする。3 CPU で約 2 時間 (他の作業と同時に測定)。大半は wasm-ld (LLVM)
unkernel/check.sh <材料の置き場所> <出力先>/unkernel.wasm <空の作業場所>  # 普段の手順で変換し、カーネル CI と同じ検査を動かす
```

## 材料

`SHA256SUMS` に全ての SHA-256 がある。`fetch.sh` と `build.sh` は、始めに照合し、違えば何も動かさない。材料とできたバイナリはコミットしない。

| ファイル | 大きさ | 取得元と、照合した固定値 |
| --- | --- | --- |
| `unkernel.wasm`、`alpine.erofs` | 17 MB | unkernel の release `v0.3.0-261211-8c60aa6`。`kernel/pins.toml` と `images/fetch.sh` の SHA-256 |
| `unkernel.git.tar` | 10 MB | `github.com/pithings/unkernel` のタグ `v0.3.0-261211-8c60aa6` (commit `8c60aa6`) までの履歴 |
| `linux.git.tar` | 305 MB | kernel.org の stable の `v7.3.8`。上流の `kernel/build.sh` が固定する commit `5c98661` だけ |
| `llvm.git.tar` | 286 MB | `github.com/llvm/llvm-project` の `llvmorg-22.1.8`。同じく commit `ca7933e` だけ |
| `binaryen-*.tar.gz` | 111 MB | Binaryen 133 の release。上流の `kernel/build.sh` の SHA-256 |
| `zig-*.tar.xz` | 55 MB | ziglang.org の 0.16.0。`download/index.json` の SHA-256 |
| `node-*.tar.xz` | 35 MB | nodejs.org の 26.15.1。`SHASUMS256.txt` の SHA-256 |
| `wabt-1.0.36.tar.xz` | 7 MB | `kernel/build.sh` が使う wasm2c。`kernel/pins.toml` の SHA-256 |
| `builder-image.tar.gz` | 319 MB | `Dockerfile` から作ったイメージ。clang 22.1.8 (配布版と同じ版) と apt のパッケージを含む |

- git の写しは、そのまま使える bare リポジトリを tar にした物。写しとイメージは作り直すと SHA-256 が変わる。そのときは `fetch.sh` が新しい値を出して失敗するので、`SHA256SUMS` を直す。
- apt.llvm.org は古い版を消すため、`Dockerfile` はいずれ作り直せなくなる。保管したイメージを使う。
- `libkernel.a` までの全てを通信なしで作れるわけではない。`check.sh` は wabt と基本イメージに写しを使うが、コンテナのイメージと、apt、Rust、PHP のパッケージは、普段と同じく取得する。

## 配布版との違い

2026-12-30 にビルドした物と、配布版の `unkernel.wasm` を比べた結果。

| 項目 | 配布版 | ビルドした物 |
| --- | --- | --- |
| SHA-256 | `462be42a…` | `56e960ff…` |
| 大きさ | 13,346,400 バイト | 11,064,111 バイト |
| 関数 / インポート / エクスポート | 15,849 / 84 / 9 | 同じ。名前と型も同じ |
| カーネルの版 | `7.3.8+`、ビルド ID `#bdb9ff8723eb` | 同じ。ID は、上流がパッチ後のカーネル、kwemu などのソースから計算するハッシュ |
| コンパイラー | clang 22.1.8 (`20260714135019.80`) | 同じ |
| リンカーの表示 | `LLD 22.1.8 (https://github.com/… 7e959b5…)` | `LLD 22.1.8 (file:///tmp/work/llvm.git 2d8f256…)` |
| 複数 CPU 用の差分 (`unkernel.kernel.smp.kwpatch`) | あり (2.3 MB) | なし。使わないため作らない |
| データディスクのひな形 (`unkernel.datadisk`) | あり (18 KB) | なし。使わないため作らない |

- 大きさの差は、ほぼ、使わない 2 つのセクションの分。
- 機械的に比べると、関数の長さは全て同じで、13,891 個は中身も同じだった。残る 1,958 個の違いは、値が 16〜64 小さくなった数だけで、リンカーの表示が短くなり、後ろのデータの番地がずれたため。命令とデータを解読して、違いが全て定数と offset だけで、ずれが範囲ごとに一定であることを確かめた。
- initrd は配布版から取り出した物なので、同じ。上流が固定した busybox (`busybox-static-1.37.0-r32.apk`) が配布元から消えており、元と同じ物は作れない。busybox の他に、`kwbox`、`kw_drv_video.so`、`libvulkan_kw.so` の 3 つの ELF も配布版の物のままで、ソースと合うことは確かめていない。
- initrd の中身を直す必要が出たら、新しい busybox に変えて作り直す。そのための材料がここに揃っているかは、確認していない。
- 設定は `<出力先>/config` に出る。配布版には設定が入っていないため、直接は比べていない。

## 版を上げるとき

`kernel/pins.toml` の unkernel を上げたら、`fetch.sh`、`fetch-in-container.sh`、`compile.sh`、`build.sh` の版と commit、`SHA256SUMS` も、上流の `kernel/build.sh` に合わせて直し、材料を取り直す。`unkernel.wasm` の SHA-256 が `kernel/pins.toml` と違う間は、`build.sh` は失敗する。
