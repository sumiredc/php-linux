#!/usr/bin/env bash
# PHP の検査を Docker の中で動かす。CI と手元の両方で使う。
#   ci/php-docker.sh       .so を使わない検査
#   ci/php-docker.sh --vm  lib/ の .so で、本物の VM を動かすテスト。先に ci/ffi.sh build を実行しておく
# 続けて引数を渡すと、検査の代わりにそのコマンドを動かす (例: ci/php-docker.sh composer update)。
set -euo pipefail
cd "$(dirname "$0")/.."

name=php
options=()
if [[ ${1-} == --vm ]]; then
  name=php-vm
  options=(--cap-add SYS_PTRACE) # ci/local.sh と同じ
  shift
fi
image=php-linux-ci:$name-8.3

docker build --quiet --tag "$image" - <"ci/$name.Dockerfile"

# lib/ のヘッダーには .so の絶対パスが入るため、コンテナの中でも同じ場所に置く。
# exec で、このスクリプトへのシグナルをコンテナに届ける
exec docker run --rm --init ${options[@]+"${options[@]}"} \
  --user "$(id -u):$(id -g)" \
  --volume "$PWD:$PWD" --workdir "$PWD" \
  --env HOME=/tmp \
  "$image" "${@:-ci/$name.sh}"
