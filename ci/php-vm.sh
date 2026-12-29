#!/usr/bin/env bash
# PHP から本物の VM を動かすテスト。カーネル CI で動かす。先に ci/ffi.sh build を実行しておく。
set -euxo pipefail
cd "$(dirname "$0")/.."

composer install --no-interaction --no-progress
vendor/bin/phpunit --testsuite vm
