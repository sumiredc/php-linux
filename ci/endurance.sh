#!/usr/bin/env bash
# 1 つの PHP プロセスで VM の使用を繰り返し、プロセス、fd、メモリ、ファイルが残らないことを確かめる。
#   ci/endurance.sh <回数> [cli|cli-jit|fpm|fpm-jit]...  省略すると 4 つを順に動かす。本番は 10000
#   ci/endurance.sh --lib <回数> [...]                   lib/ を作り直さず、今ある物を使う
#   ci/endurance.sh status                               全ての記録の表。実行中でもよい
# 記録は php/tests/Endurance/out/ に残る。詳細は php/tests/Endurance/README.md を参照。
set -euo pipefail
cd "$(dirname "$0")/.."

build=1
if [[ ${1-} == --lib ]]; then
  build=
  shift
fi
case ${1-} in
  status) build= arguments=(status) ;;
  '' | *[!0-9]*)
    sed -n '2,6s/^# //p' "$0" >&2
    exit 2
    ;;
  *)
    commit=$(git rev-parse --short HEAD)
    [[ -z $(git status --porcelain) ]] || commit+=-dirty
    arguments=("$commit" "$@")
    ;;
esac

# 古い lib/ で長く動かさないように、毎回作り直す
if [[ -n $build ]]; then
  kernel/build.sh
  images/fetch.sh
  ci/local.sh run 'ci/ffi.sh build'
fi

# exec で、このスクリプトへのシグナルをコンテナに届ける
# shellcheck disable=SC2016
exec ci/php-docker.sh --vm sh -ec '
  # 状況を見るだけのときに、実行中の検査が使う vendor/ を触らない
  [ "$1" = status ] && [ -f vendor/autoload.php ] || composer install --quiet --no-interaction
  exec php php/tests/Endurance/run.php "$@"
' sh "${arguments[@]}"
