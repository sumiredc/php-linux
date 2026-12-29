#!/usr/bin/env bash
# カーネル CI の検査。先に kernel/build.sh を実行しておく。
set -euxo pipefail
cd "$(dirname "$0")/.."

[[ $(<kernel/out/key) == "$(kernel/build.sh key)" ]]
kernel/check.sh
kernel/test.sh
images/fetch.sh
# PHP のイメージと Composer の取得は待つだけなので、他の検査の裏で済ませる
ci/php-docker.sh --vm composer install --no-interaction --no-progress &
prepare=$!
# 途中で失敗しても、裏のコンテナを残さない。終了コードは変えない
trap 'wait' EXIT
ci/worker.sh
ci/ffi.sh
wait "$prepare"
ci/php-docker.sh --vm
