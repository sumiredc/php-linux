#!/usr/bin/env bash
# PHP の検査を Docker の中で動かす。CI と手元の両方で使う。
# 引数を渡すと、検査の代わりにそのコマンドを動かす (例: ci/php-docker.sh composer update)。
set -euo pipefail
cd "$(dirname "$0")/.."

image=php-linux-ci:php-8.3

docker build --quiet --tag "$image" - <ci/php.Dockerfile

docker run --rm --init \
  --user "$(id -u):$(id -g)" \
  --volume "$PWD:/work" --workdir /work \
  --env HOME=/tmp \
  "$image" "${@:-ci/php.sh}"
