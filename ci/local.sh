#!/usr/bin/env bash
# CI と同じ検査を Docker (Linux) の中で動かす。
#   ci/local.sh         軽量 CI
#   ci/local.sh kernel  カーネル CI。kernel/out がないか古ければビルドする
#   ci/local.sh run <コマンド>  同じコンテナで、シェルのコマンドを動かす
set -euo pipefail
cd "$(dirname "$0")/.."

in_rust_container() { # コマンド... (options は docker run に渡す)
  local version image
  version=$(sed -nE 's/^channel = "(.*)"$/\1/p' rust-toolchain.toml)
  image=php-linux-ci:rust-$version
  # $(...) の中では set -e が外れるため、失敗したら自分で戻る。古いイメージで続けない
  docker build --quiet --tag "$image" --build-arg "RUST_VERSION=$version" - <ci/Dockerfile >&2 || return

  # CI と同じく毎回まっさらな状態からビルドする。ホストの target/ とも混ざらない
  # SYS_PTRACE は、ci/Dockerfile で権限を付けた perl だけが使う。一般ユーザーで動く他のプロセスには付かない
  docker run --rm --init ${options[@]+"${options[@]}"} --cap-add SYS_PTRACE \
    --user "$(id -u):$(id -g)" \
    --volume "$PWD:$PWD" --workdir "$PWD" \
    --env CARGO_TARGET_DIR=/tmp/target \
    --env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
    "$image" "$@"
}

options=()
case ${1-light} in
  light)
    in_rust_container sh -ec 'ci/selftest.sh; ci/rust.sh'
    ci/php-docker.sh
    ;;
  # ci/kernel.sh と同じ検査。道具が違うため、コンテナを分ける
  kernel)
    kernel/build.sh
    kernel/build.sh check
    # target/ を使い回すため、Rust の検査は 1 つのコンテナで動かす
    options=(--detach)
    container=$(in_rust_container sleep infinity)
    trap 'docker rm --force "$container" >/dev/null' EXIT
    ci/vm.sh docker exec "$container"
    ;;
  run) in_rust_container sh -ec "$2" ;;
  *)
    sed -n '2,5s/^# //p' "$0" >&2
    exit 2
    ;;
esac
