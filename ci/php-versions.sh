#!/usr/bin/env bash
# PHP の版ごとの検査。ci/php-docker.sh --php から動かす。先に ci/ffi.sh build を実行しておく。
#   ci/php-versions.sh <版>  (例: 8.6-zts)
set -euxo pipefail
cd "$(dirname "$0")/.."

[[ $(php -r 'echo PHP_MAJOR_VERSION, ".", PHP_MINOR_VERSION, PHP_ZTS ? "-zts" : "-nts";') == "$1" ]]
# FPM は 2 通りだけで動かす。他のイメージには入っていない
options=(--exclude-group fpm)
case $1 in
  8.5-nts | 8.6-zts)
    php-fpm -v
    options=()
    ;;
esac

composer install --no-interaction --no-progress
vendor/bin/phpunit
# 飛ばしたテストも失敗にする (phpunit.xml の failOnAllIssues)
vendor/bin/phpunit --testsuite vm ${options[@]+"${options[@]}"}
