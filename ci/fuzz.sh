#!/usr/bin/env bash
# ファジングを Docker の中で動かす。対象は fuzz/src/bin/ にあり、結果は fuzz/out/<対象>/ に残る。
#   ci/fuzz.sh <対象> <秒>          続きから、この時間だけ動かす
#   ci/fuzz.sh <対象> --total <秒>  今のコードで使った CPU 時間の合計が、この秒数になるまで動かす
#   ci/fuzz.sh <対象> <ファイル>    1 つの入力だけを動かす (クラッシュの再現)
#   ci/fuzz.sh list [kernel]        対象の一覧。kernel なら、先に kernel/build.sh が要る物だけ
#   ci/fuzz.sh status               対象とバイナリごとの合計
# 1 つの実行が、CPU を 1 つと、メモリを最大 3 GB 使う。並列に動かすには、別々に起動する (同じ対象でもよい)。
# 詳細は fuzz/README.md を参照。
set -euo pipefail
cd "$(dirname "$0")/.."

usage() {
  sed -n '2,7s/^# //p' "$0" >&2
  exit 2
}

targets() { basename -s .rs fuzz/src/bin/*.rs; }
needs_kernel() { grep -A1 -xF "name = \"$1\"" fuzz/Cargo.toml | grep -qxF 'required-features = ["kernel"]'; }

status() {
  local target
  echo '| 対象 | バイナリ | CPU 時間 (秒) | 実時間 (秒) | 実行回数 | カバレッジ (辺) | 失敗 | commit |'
  echo '| --- | --- | --- | --- | --- | --- | --- | --- |'
  for target in $(targets); do
    [[ -f fuzz/out/$target/runs.tsv ]] || continue
    # 列は fuzz/run.sh にある。--total と同じく、失敗した回の時間は数えない
    awk -F '\t' -v target="$target" '
      !($9 in runs) { order[++n] = $9 }
      { runs[$9] += $4; coverage[$9] = $5 }
      $6 == "failed" { failed[$9]++; if ($7 == "-") lost[$9]++ }
      $6 != "failed" { cpu[$9] += $2; wall[$9] += $3 }
      !(($9, $8) in seen) {
        seen[$9, $8]
        commits[$9] = commits[$9] (commits[$9] ? ", " : "") substr($8, 1, 7) ($8 ~ /-dirty$/ ? "-dirty" : "")
      }
      END {
        for (i = 1; i <= n; i++) {
          b = order[i]
          note = lost[b] ? sprintf(" (うち %d 回は入力なし)", lost[b]) : ""
          printf "| %s | %s | %d | %d | %d | %d | %d%s | %s |\n",
            target, substr(b, 1, 8), cpu[b], wall[b], runs[b], coverage[b], failed[b], note, commits[b]
        }
      }
    ' "fuzz/out/$target/runs.tsv"
  done
}

case ${1-} in
  list)
    for target in $(targets); do
      [[ ${2-} != kernel ]] || needs_kernel "$target" || continue
      echo "$target"
    done
    exit
    ;;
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

# 対象ごとの、ビルドの指定
read -ra flags < <(sed -n 's,^// cargo-fuzz: ,,p' "fuzz/src/bin/$target.rs") || true
if needs_kernel "$target"; then
  flags+=(--features kernel)
  [[ -f kernel/out/key ]] || { echo "$target にはカーネルが要る。先に kernel/build.sh を実行する" >&2; exit 1; }
  require_kernel=1
fi

# 依存関係も fuzz/target/ に残し、2 回目からは取得しない。
# cargo fuzz には --locked がないため、fuzz/Cargo.lock のずれは、先に cargo fetch で確かめる
"${container[@]}" --env CARGO_HOME="$PWD/fuzz/target/cargo-home" --env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
  --env SANDBOX_REQUIRE_KERNEL="${require_kernel-}" \
  "$image" sh -ec 'cargo fetch --quiet --locked; exec cargo fuzz build --fuzz-dir . "$@"' sh ${flags[@]+"${flags[@]}"} "$target"

# メモリの上限は、fuzz/run.sh の 1.5 GB が先に働く。コンテナの上限は、それが効かないときの備えで、
# 速く増えても間に合うよう、差を空ける。4 つ並べても 12 GB に収まる
container+=(--network none --memory 3g --memory-swap 3g --env COMMIT="$commit")

# exec で、このスクリプトへの停止の合図をコンテナに届ける
if [[ $1 != --total && ! $1 =~ ^[0-9]+$ ]]; then
  # リポジトリの外のファイルも使えるよう、中身を標準入力で渡す
  exec "${container[@]}" --interactive "$image" ./run.sh "$target" --input <"$1"
fi
exec "${container[@]}" "$image" ./run.sh "$target" "$@"
