#!/usr/bin/env bash
# FrankenPHP の worker モードから本物の VM を動かすテスト。ci/php-docker.sh --frankenphp から動かす。先に
# ci/ffi.sh build を実行しておく。
#   ci/frankenphp.sh <PHP の版>  (例: 8.6)
set -euxo pipefail
cd "$(dirname "$0")/.."

[[ $(php -r 'echo PHP_MAJOR_VERSION, ".", PHP_MINOR_VERSION, PHP_ZTS ? "-zts" : "-nts";') == "$1-zts" ]]
frankenphp version
composer install --no-interaction --no-progress
# 飛ばしたテストも失敗にする (phpunit.xml の failOnAllIssues)
vendor/bin/phpunit --testsuite frankenphp
