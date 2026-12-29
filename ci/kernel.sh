#!/usr/bin/env bash
# カーネル CI の検査。先に kernel/build.sh を実行しておく。
set -euxo pipefail
cd "$(dirname "$0")/.."

[[ $(<kernel/out/key) == "$(kernel/build.sh key)" ]]
kernel/check.sh
kernel/test.sh
exec ci/vm.sh
