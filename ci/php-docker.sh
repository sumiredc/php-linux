#!/usr/bin/env bash
# PHP の検査を Docker の中で動かす。CI と手元の両方で使う。
#   ci/php-docker.sh       .so を使わない検査
#   ci/php-docker.sh --vm  lib/ の .so で、本物の VM を動かすテスト。先に ci/ffi.sh build を実行しておく
#   ci/php-docker.sh --php <版>  8.3-nts から 8.6-zts までの版で、--vm のテストと .so を使わないテストを動かす。
#                          vendor/ はコンテナごとに分けるため、違う版を同時に動かせる
#   ci/php-docker.sh --frankenphp <版>  PHP 8.3 か 8.6 の FrankenPHP で、worker モードのテストを動かす。lib/ と
#                          vendor/ は --php と同じ
# 続けて引数を渡すと、検査の代わりにそのコマンドを動かす (例: ci/php-docker.sh composer update)。
set -euo pipefail
cd "$(dirname "$0")/.."

name=php
version=8.3
options=()
build=()
arguments=()
if [[ ${1-} == --vm ]]; then
  name=php-vm
  options=(--cap-add SYS_PTRACE) # ci/local.sh と同じ
  shift
elif [[ ${1-} == --php || ${1-} == --frankenphp ]]; then
  name=php-versions
  [[ $1 == --php ]] || name=frankenphp
  version=${2:?版を指定する (例: --php 8.6-zts、--frankenphp 8.6)}
  # Linux では、ないディレクトリを Docker が root で作る
  mkdir -p vendor
  options=(--cap-add SYS_PTRACE --tmpfs "$PWD/vendor:exec,mode=755,uid=$(id -u),gid=$(id -g)")
  build=(--build-arg "VERSION=$version")
  arguments=("$version")
  shift 2
fi
image=php-linux-ci:$name-$version

docker build --quiet --tag "$image" ${build[@]+"${build[@]}"} - <"ci/$name.Dockerfile"

(($#)) || set -- "ci/$name.sh" ${arguments[@]+"${arguments[@]}"}

# lib/ のヘッダーには .so の絶対パスが入るため、コンテナの中でも同じ場所に置く。
# exec で、このスクリプトへのシグナルをコンテナに届ける
exec docker run --rm --init ${options[@]+"${options[@]}"} \
  --user "$(id -u):$(id -g)" \
  --volume "$PWD:$PWD" --workdir "$PWD" \
  --env HOME=/tmp \
  "$image" "$@"
