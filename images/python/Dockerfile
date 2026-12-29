# check=skip=FromPlatformFlagConstDisallowed
# images/build-python.sh 用。基本イメージ (Alpine) に、公式の Python イメージの中身を重ねて erofs にする。
# ゲストは aarch64 なので、ホストに関係なく arm64 の Python を使う。ここで arm64 のプログラムは動かさない。

# 基本イメージと同じ Alpine の版の物を使う。違うと、musl や共有ライブラリが合わないことがある。
# 版を上げるときは、下の python-host のダイジェストも一緒に直す (同じ物)
FROM --platform=linux/arm64 python:3.13.18-alpine3.24@sha256:9ef1a599f863231c3d91e941389bfdc4a2d6070557243d54df1a4e57015b960e AS python-guest

# 公式のイメージには .pyc がなく、ゲストの user は標準ライブラリの隣に書けない。そのままだと起動のたびに
# コンパイルするため、先に作る。.pyc は CPU に依存しない。イメージでは更新時刻を揃えるため、時刻では照合しない
FROM python:3.13.18-alpine3.24@sha256:9ef1a599f863231c3d91e941389bfdc4a2d6070557243d54df1a4e57015b960e AS python-host
COPY --from=python-guest /usr/local /guest/usr/local
RUN python3 -m compileall -q -j 2 -s /guest -p / --invalidation-mode unchecked-hash /guest/usr/local/lib/python3.13

# 基本イメージは zstd で圧縮してある。Alpine の erofs-utils は zstd に対応していない
FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS build
RUN apt-get update \
  && apt-get install -y --no-install-recommends erofs-utils \
  && rm -rf /var/lib/apt/lists/*
COPY alpine.erofs /
COPY --from=python-guest / /python
COPY --from=python-host /guest/usr/local /python/usr/local
# 足りないファイルだけを足す。同じ名前の物は、起動の設定を含む基本イメージの物を残す。
# UUID と時刻を固定し、同じ材料から同じイメージができるようにする。圧縮の設定は基本イメージと同じ
RUN fsck.erofs --extract=/rootfs --preserve /alpine.erofs \
  && [ "$(cut -d. -f1,2 /rootfs/etc/alpine-release)" = "$(cut -d. -f1,2 /python/etc/alpine-release)" ] \
  && tar -C /python -c usr/local usr/lib usr/share/zoneinfo | tar -C /rootfs -x --skip-old-files \
  && mkfs.erofs --quiet -L kwroot -U a7bc0d29-7f5a-4d05-9e35-1b1c62b6a3d8 -T 0 \
    -zzstd,level=15 -C131072 -Efragments /python.erofs /rootfs \
  && fsck.erofs /python.erofs

FROM scratch
COPY --from=build /python.erofs /
