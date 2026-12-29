#!/usr/bin/env bash
# CI と同じ検査を Docker (Linux) の中で動かす。
#   ci/local.sh         軽量 CI
#   ci/local.sh kernel  カーネル CI。kernel/out がないか古ければビルドする
#   ci/local.sh run <コマンド>  同じコンテナで、シェルのコマンドを動かす
set -euo pipefail
cd "$(dirname "$0")/.."

in_rust_container() { # シェルのコマンド
  local version image
  version=$(sed -nE 's/^channel = "(.*)"$/\1/p' rust-toolchain.toml)
  image=php-linux-ci:rust-$version
  docker build --quiet --tag "$image" --build-arg "RUST_VERSION=$version" - <ci/Dockerfile

  # CI と同じく毎回まっさらな状態からビルドする。ホストの target/ とも混ざらない
  # SYS_PTRACE は、ci/Dockerfile で権限を付けた perl だけが使う。一般ユーザーで動く他のプロセスには付かない
  docker run --rm --init --cap-add SYS_PTRACE \
    --user "$(id -u):$(id -g)" \
    --volume "$PWD:$PWD" --workdir "$PWD" \
    --env CARGO_TARGET_DIR=/tmp/target \
    --env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
    "$image" sh -ec "$1"
}

case ${1-light} in
  light)
    in_rust_container 'ci/selftest.sh; ci/rust.sh'
    ci/php-docker.sh
    ;;
  # ci/kernel.sh と同じ検査。道具が違うため、コンテナを分ける
  kernel)
    kernel/build.sh
    kernel/build.sh check
    images/fetch.sh
    in_rust_container 'ci/worker.sh; ci/ffi.sh'
    ci/php-docker.sh --vm
    ;;
  run) in_rust_container "$2" ;;
  *)
    sed -n '2,5s/^# //p' "$0" >&2
    exit 2
    ;;
esac
