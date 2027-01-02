# 第三者の物とライセンス

このリポジトリの部品ごとのライセンスは [README](README.md#ライセンス) にある。ここには、他から来た物と、配るときに要る事を書く。法律の助言ではない。

## ソースに入っている物

リポジトリのソースを配るときは、次の表示と `LICENSE-MIT`、`LICENSE-GPL-2.0` を残す。

| 移植元 | 使っている所 | ライセンスと表示 |
| --- | --- | --- |
| [go-linux](https://github.com/goccy/go-linux) | `crates/sandbox-jit/src/` | MIT。[`LICENSE-go-linux`](crates/sandbox-jit/LICENSE-go-linux) |
| 同上 | `crates/sandbox-worker/` の一部のソースとテスト。場所は表示の始めにある | MIT。[`LICENSE-go-linux`](crates/sandbox-worker/LICENSE-go-linux) |
| [unkernel](https://github.com/pithings/unkernel) の JavaScript の部分 | `crates/sandbox-worker/src/worker/files.rs` | MIT。[`LICENSE-unkernel-js`](crates/sandbox-worker/LICENSE-unkernel-js) |

unkernel のカーネル、wasm2c のランタイム、イメージ、crate のソースは入っていない。`crates/sandbox-jit/src/contract.rs` は、カーネルとつなぐための定数と構造体の位置を、unkernel の `kw_emu.h` に合わせている。

## ビルドで取得する物

| 物 | 使う所 | ライセンス | 入る所 |
| --- | --- | --- | --- |
| `unkernel.wasm` (`kernel/pins.toml`) | `kernel/build.sh` | 下記 | ワーカー |
| wabt の wasm2c (`kernel/pins.toml`) | `kernel/build.sh` | Apache-2.0 | 変換した C に書き出す補助コードだけが、ワーカーに入る |
| `alpine.erofs` (`images/fetch.sh`) | `images/fetch.sh` | パッケージごとに違う。GPL-2.0-only (BusyBox、apk-tools など)、MIT (musl)、Apache-2.0 (OpenSSL) など。ゲストの `/lib/apk/db/installed` の `L:` の行にある | `lib/alpine.erofs` |
| Python 入りのイメージの材料 (`images/python/Dockerfile`) | `images/build-python.sh` (任意) | [images/README.md](images/README.md) を参照 | `python.erofs` |
| Rust の crate (`Cargo.lock`) | `cargo build` | 下記 | `.so` とワーカー |

**`unkernel.wasm`**: unkernel は、特に書いていない限り GPL-2.0-or-later。中の Linux 7.3.8 とそのパッチは GPL-2.0-only で、初期のファイル (initrd) に BusyBox (GPL-2.0-only) を含む。全体は GPL-2.0-only として扱う。unkernel が使う他の物は、上流の [THIRD-PARTY.md](https://github.com/pithings/unkernel/blob/v0.3.0-261211-8c60aa6/THIRD-PARTY.md) にある。

**リンクする crate**: どれも MIT を選べる。

| 入る所 | crate |
| --- | --- |
| `.so` とワーカー | itoa、libc、serde、serde_core、serde_json (MIT か Apache-2.0)、memchr (MIT か Unlicense)、zmij (MIT) |
| ワーカーだけ | cfg-if、corosensei、scopeguard (MIT か Apache-2.0) |

他の crate は、ビルドと開発のときだけ動き、できた物には入らない。Rust の標準ライブラリもリンクする。一覧は次で確かめられる。

```sh
cargo tree --locked -e normal,no-proc-macro -p sandbox-ffi -p sandbox-worker --prefix none -f '{p} {l}' | sort -u
```

## ビルドした物を再配布するとき

自分のサーバーで動かすだけなら、ここは当てはまらない。`lib/` を入れた Docker イメージを公開したり、製品に同梱して渡したりすると、再配布になる。

**このプロジェクトは、ビルドした物を配ってよいかを確かめていない。** ワーカーには、GPL-2.0-only のカーネルと一緒に、wasm2c が書き出した Apache-2.0 の補助コードが入る。この 2 つは両立しないとされるため、扱いを専門家に確かめてから配る。その上で、少なくとも次が要る。

- **ワーカー (`php-linux-worker`)**: GPL-2.0 の全文と、対応するソース。このリポジトリだけでは足りず、使った版の unkernel、Linux、BusyBox のソースと、ビルドの手順も要る。材料と取得元は [unkernel/README.md](unkernel/README.md) にあるが、BusyBox などの initrd の中身のソースは揃っていない
- **`.so`**: `LICENSE-MIT` と、上の crate の表示
- **ワーカーと `.so` の両方**: go-linux などの表示 (ワーカー)、リンクした crate の `LICENSE-MIT`、Rust の標準ライブラリの表示 (`$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html`)
- **イメージ (`*.erofs`)**: 中のパッケージごとのライセンス。GPL の物は、対応するソースも要る
