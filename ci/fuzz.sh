#!/usr/bin/env bash
# ファジングを Docker の中で動かす。対象は fuzz/src/bin/ にあり、結果は fuzz/out/<対象>/ に残る。
#   ci/fuzz.sh <対象> <秒>          続きから、この時間だけ動かす
#   ci/fuzz.sh <対象> --total <秒>  これまでの合計がこの時間になるまで動かす。止めたら、同じコマンドで続ける
#   ci/fuzz.sh <対象> <ファイル>    1 つの入力だけを動かす (クラッシュの再現)
#   ci/fuzz.sh list                 対象の一覧
#   ci/fuzz.sh status               対象ごとの合計
# 1 つの実行が、CPU を 1 つと、メモリを最大 2 GB 使う。並列に動かすには、別々に起動する (同じ対象でもよい)。
# 詳細は fuzz/README.md を参照。
set -euo pipefail
cd "$(dirname "$0")/.."

usage() {
  sed -n '2,7s/^# //p' "$0" >&2
  exit 2
}

targets() { basename -s .rs fuzz/src/bin/*.rs; }

status() {
  local target
  echo '| 対象 | 時間 (秒) | 実行回数 | カバレッジ (辺) | クラッシュ | commit |'
  echo '| --- | --- | --- | --- | --- | --- |'
  for target in $(targets); do
    [[ -f fuzz/out/$target/runs.tsv ]] || continue
    # カバレッジは、コードが変わると比べられないため、最後の値を出す
    awk -F '\t' -v target="$target" \
      -v crashes="$(find "fuzz/out/$target/crashes" -type f | wc -l | tr -d ' ')" '
      { seconds += $2; runs += $3; coverage = $4 }
      !seen[$6]++ { commits = commits (commits ? ", " : "") substr($6, 1, 7) ($6 ~ /-dirty$/ ? "-dirty" : "") }
      END { printf "| %s | %d | %d | %d | %d | %s |\n", target, seconds, runs, coverage, crashes, commits }
    ' "fuzz/out/$target/runs.tsv"
  done
}

case ${1-} in
  list) targets; exit ;;
  status) status; exit ;;
esac

target=${1-}
[[ -n $target && -f fuzz/src/bin/$target.rs ]] || usage
shift
case $#:${1-} in
  2:--total) [[ $2 =~ ^[1-9][0-9]*$ ]] || usage ;;
  1:*) [[ $1 =~ ^[1-9][0-9]*$ || -f $1 ]] || usage ;;
  *) usage ;;
esac

channel() { sed -nE 's/^channel = "(.*)"$/\1/p' "$1"; }
nightly=$(channel fuzz/rust-toolchain.toml)
image=php-linux-ci:fuzz-$nightly
docker build --quiet --tag "$image" \
  --build-arg "RUST_VERSION=$(channel rust-toolchain.toml)" --build-arg "NIGHTLY=$nightly" \
  - <ci/fuzz.Dockerfile >/dev/null

commit=$(git rev-parse HEAD)
[[ -z $(git status --porcelain) ]] || commit+=-dirty

# 停止の合図を、fuzz/run.sh だけでなく libFuzzer にも届け、途中までの結果を記録させる
container=(docker run --rm --init --env TINI_KILL_PROCESS_GROUP=1
  --user "$(id -u):$(id -g)" --volume "$PWD:$PWD" --workdir "$PWD/fuzz")

# 依存関係も fuzz/target/ に残し、2 回目からは取得しない
"${container[@]}" --env CARGO_HOME="$PWD/fuzz/target/cargo-home" --env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
  "$image" cargo fuzz build --fuzz-dir . "$target"

# ファイルの指定は、今のディレクトリではなく、リポジトリのルートから数える
[[ ! -f ${1-} ]] || set -- "$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
# メモリの上限は、libFuzzer の -rss_limit_mb が先に働く。コンテナの上限は、それが効かないときの備え。
# exec で、このスクリプトへの停止の合図をコンテナに届ける
exec "${container[@]}" --network none --memory 2g --memory-swap 2g --env COMMIT="$commit" \
  "$image" ./run.sh "$target" "$@"
