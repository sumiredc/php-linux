#!/usr/bin/env bash
# ワーカー、.so、PHP から本物の VM を動かすテスト。ci/kernel.sh と ci/local.sh kernel で動かす。先に
# kernel/build.sh を実行しておく。
# 使い方: ci/vm.sh [Rust の検査の前に付けるコマンド...]  (例: ci/vm.sh docker exec <コンテナ>)
set -euo pipefail
cd "$(dirname "$0")/.."

log=$(mktemp)
background=
# 途中で失敗しても、裏のコンテナを残さない。終了コードは変えない
trap 'wait; rm -f "$log"' EXIT
# 止められたら、裏のコンテナも止める。裏のプロセスには Ctrl-C が届かない
stop() { [[ -z $background ]] || kill "$background" 2>/dev/null || true; }
trap 'stop; exit 130' INT
trap 'stop; exit 143' TERM

images/fetch.sh
# PHP のイメージと Composer の取得は待つだけなので、他の検査の裏で済ませる
ci/php-docker.sh --vm composer install --no-interaction --no-progress &
background=$!
"$@" ci/worker.sh
"$@" ci/ffi.sh build
wait "$background" || {
  status=$?
  echo '裏で動かした composer install が失敗した。ログは上にある' >&2
  exit "$status"
}

# PHP のテストが使うのは lib/ の写しなので、.so のテストが target/ を作り直しても影響しない。
# ログが混ざらないように、PHP の方は終わってから出す。片方が失敗しても、もう片方の結果まで出す
ci/php-docker.sh --vm >"$log" 2>&1 &
background=$!
ffi=0
"$@" ci/ffi.sh || ffi=$?
php=0
wait "$background" || php=$?
background=
echo '--- PHP のテスト (ci/php-docker.sh --vm) のログ ---'
cat "$log"
echo "--- 終了コード: .so のテスト (ci/ffi.sh) ${ffi}、PHP のテスト (ci/php-docker.sh --vm) ${php} ---"
((ffi == 0 && php == 0))
