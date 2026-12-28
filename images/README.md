# イメージ

ゲストのルートにする erofs イメージ。

```sh
images/fetch.sh   # 基本イメージ (unkernel の Alpine、約 4 MB) を images/out/alpine.erofs に取得する
```

版と SHA-256 は `fetch.sh` で固定する。`kernel/pins.toml` の unkernel と一緒に上げる。`kernel/` の外に置くのは、イメージだけを変えたときに、カーネルをビルドし直さないため。`images/out/` はコミットしない。
