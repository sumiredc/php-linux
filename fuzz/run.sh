#!/usr/bin/env bash
# ci/fuzz.sh が、コンテナの中で呼ぶ。引数は ci/fuzz.sh と同じ。
set -euo pipefail
cd "$(dirname "$0")"

target=$1
shift
out=out/$target
mkdir -p "$out/corpus" "$out/crashes" "seeds/$target"

# 動かしている間に、別の実行がビルドし直しても変わらないよう、写して使う
binary=/tmp/$target
cp "target/$(uname -m)-unknown-linux-gnu/release/$target" "$binary"

export RUST_BACKTRACE=1
# クラッシュの場所を、関数名と行で出す。対象が __asan_default_options で決めた他の値は、そのまま使う
export ASAN_OPTIONS=allow_addr2line=1

options=(
  -rss_limit_mb=1536
  -timeout=10 # 1 つの入力にかける秒数。超えたらクラッシュとして扱う
  -print_final_stats=1
  "-artifact_prefix=$out/crashes/"
)
# 対象ごとの指定。後に書いた方が優先される
read -ra extra < <(sed -n 's,^// libfuzzer: ,,p' "src/bin/$target.rs") || true
options+=(${extra[@]+"${extra[@]}"})

if [[ -f $1 ]]; then
  exec "$binary" "${options[@]}" "$1"
fi

total() { [[ ! -f $out/runs.tsv ]] || awk -F '\t' '{ s += $2 } END { print s + 0 }' "$out/runs.tsv"; }

if [[ $1 == --total ]]; then
  goal=$2
  done_seconds() { total; }
else
  goal=$1
  ran=0
  done_seconds() { echo "$ran"; }
fi

stopped=
trap 'stopped=1' INT TERM
log=$(mktemp)

# 10 分ごとに区切って記録する。電源が切れても、失うのは最後の区切りだけになる
while elapsed=$(done_seconds); elapsed=${elapsed:-0}; ((elapsed < goal)); do
  limit=$((goal - elapsed))
  ((limit <= 600)) || limit=600
  started=$(date -u +%FT%TZ)
  begin=$SECONDS
  status=0
  # tee は、停止の合図を無視させ、最後の出力まで受け取らせる
  "$binary" "${options[@]}" "-max_total_time=$limit" "$out/corpus" "seeds/$target" 2>&1 |
    (trap '' INT TERM; exec tee "$log") || status=$?
  seconds=$((SECONDS - begin))
  # PC がスリープしていた時間を数えない
  ((seconds <= limit + 10)) || seconds=$limit
  runs=$(sed -nE 's/^stat::number_of_executed_units: *([0-9]+)$/\1/p' "$log")
  coverage=$(grep -oE ' cov: [0-9]+' "$log" | tail -1 | grep -oE '[0-9]+' || true)
  result=ok
  if [[ $stopped ]]; then
    result=stopped
  elif ((status)); then
    result=failed
  fi
  # 開始、秒数、実行回数、カバレッジ、結果、commit
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
    "$started" "$seconds" "${runs:-0}" "${coverage:-0}" "$result" "$COMMIT" >>"$out/runs.tsv"
  if [[ $stopped ]]; then
    echo "止めた。合計 $(total) 秒" >&2
    exit 130
  elif ((status)); then
    echo "失敗した (終了コード $status)。入力は fuzz/$out/crashes/ にある。再現: ci/fuzz.sh $target <ファイル>" >&2
    exit 1
  fi
  ran=$((${ran:-0} + seconds))
done
echo "終わり。合計 $(total) 秒" >&2
