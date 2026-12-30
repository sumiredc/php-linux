#!/usr/bin/env bash
# ci/fuzz.sh が、コンテナの中で呼ぶ。
#   ./run.sh <対象> <秒>
#   ./run.sh <対象> --total <秒>
#   ./run.sh <対象> --input        標準入力の内容を、1 つの入力として動かす
set -euo pipefail
cd "$(dirname "$0")"

target=$1
shift
mode=run
case ${1-} in
  --total | --input) mode=${1#--}; shift ;;
esac
goal=${1-}
if [[ $mode != input && ! $goal =~ ^[1-9][0-9]*$ ]]; then
  echo "秒数が正しくない: $goal" >&2
  exit 2
fi

out=out/$target
mkdir -p "$out/corpus" "$out/crashes" "seeds/$target"

# 動かしている間に、別の実行がビルドし直しても変わらないよう、写して使う
binary=/tmp/$target
cp "target/$(uname -m)-unknown-linux-gnu/release/$target" "$binary"
sha=$(sha256sum "$binary" | cut -d' ' -f1)
log=$(mktemp)

rss_limit=1536
export RUST_BACKTRACE=1
# - クラッシュの場所を、関数名と行で出す
# - libFuzzer がメモリを調べるのは 1 秒ごとで、速く増えると、その前にコンテナの上限で強制終了され、入力が残らない。
#   AddressSanitizer は 0.1 秒ごとに調べる
# 対象が __asan_default_options で決めた他の値は、そのまま使う
export ASAN_OPTIONS=allow_addr2line=1:hard_rss_limit_mb=$rss_limit

options=(
  "-rss_limit_mb=$rss_limit"
  -timeout=10 # 1 つの入力にかける秒数。超えたらクラッシュとして扱う
  -print_final_stats=1
  "-artifact_prefix=$out/crashes/"
)
# 対象ごとの指定。後に書いた方が優先される
read -ra extra < <(sed -n 's,^// libfuzzer: ,,p' "src/bin/$target.rs") || true
options+=(${extra[@]+"${extra[@]}"})

if [[ $mode == input ]]; then
  cat >/tmp/input
  "$binary" "${options[@]}" /tmp/input 2>&1 | tee "$log"
  # 対象が途中で _exit(0) すると、終了コードでは分からない
  grep -aq '^Executed /tmp/input in ' "$log" || { echo '入力の処理が終わる前に、対象が終了した' >&2; exit 1; }
  exit
fi

# runs.tsv の列: 1 開始、2 CPU 時間 (秒)、3 実時間 (秒)、4 実行回数、5 カバレッジ、6 結果、7 失敗の入力、8 commit、
# 9 バイナリの SHA-256
runs=$out/runs.tsv
touch "$runs"

# 今のバイナリが、失敗せずに使った CPU 時間。別のコードで動かした分は数えない
total() { awk -F '\t' -v sha="$sha" '$9 == sha && ($6 == "ok" || $6 == "stopped") { s += $2 } END { print s + 0 }' "$runs"; }

stopped=
trap 'stopped=1' INT TERM
begin_all=$SECONDS
stalls=0

# 10 分ごとに区切って記録する。電源が切れても、失うのは最後の区切りだけになる
while [[ ! $stopped ]]; do
  # <秒> は実時間、--total は CPU 時間で数える
  if [[ $mode == total ]]; then done_seconds=$(total); else done_seconds=$((SECONDS - begin_all)); fi
  ((done_seconds < goal)) || break
  limit=$((goal - done_seconds))
  ((limit <= 600)) || limit=600
  # 短すぎると、CPU 時間が 1 秒に届かず、合計が進まない
  [[ $mode == run ]] || ((limit >= 20)) || limit=20

  started=$(date -u +%FT%TZ)
  begin=$SECONDS
  status=0
  # 停止の合図では、この部分も tee も終わらず、最後の出力と CPU 時間を受け取る
  {
    trap : INT TERM
    TIMEFORMAT='%U %S'
    time "$binary" "${options[@]}" "-max_total_time=$limit" "$out/corpus" "seeds/$target" 2>&3
  } 3>&1 2>/tmp/cpu | (trap '' INT TERM; exec tee "$log") || status=$?
  wall=$((SECONDS - begin))
  # 強制終了されると、シェルの知らせも混ざるため、最後の行だけを読む。端数は捨てる
  cpu=$(tail -n 1 /tmp/cpu | awk '{ print int($1 + $2) }')
  executed=$(sed -nE 's/^stat::number_of_executed_units: *([0-9]+)$/\1/p' "$log")
  coverage=$(grep -aoE ' cov: [0-9]+' "$log" | tail -n 1 | grep -oE '[0-9]+' || true)
  # slow-unit- は、遅かっただけの入力で、失敗ではない
  input=$(sed -nE 's,^.*Test unit written to .*/((crash|leak|oom|timeout)-[^/]+)$,\1,p' "$log" | tail -n 1)

  # 対象が途中で _exit(0) すると終了コードは 0 になるため、libFuzzer が最後まで動いたことも確かめる。
  # 72 は、停止の合図で止まった libFuzzer の終了コード。130 と 143 は、libFuzzer が準備を終える前に止まったとき。
  # 失敗を調べている途中で止めても、72 になる。失敗の方を残す
  if ((status == 0)) && grep -aqE '^Done [0-9]+ runs in ' "$log"; then
    result=ok
  elif [[ $stopped && $status =~ ^(72|130|143)$ ]] && ! grep -aqE ' ERROR: | panicked at ' "$log"; then
    result=stopped
  else
    result=failed
  fi
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$started" "$cpu" "$wall" \
    "${executed:-0}" "${coverage:-0}" "$result" "${input:--}" "$COMMIT" "$sha" >>"$runs"

  if [[ $result == failed ]]; then
    echo "失敗した (終了コード $status)" >&2
    if [[ $input ]]; then
      echo "再現: ci/fuzz.sh $target fuzz/$out/crashes/$input" >&2
    else
      echo '入力は残っていない。原因は、上の出力から調べる' >&2
    fi
    exit 1
  fi

  # 対象が何かを待ち続けると、CPU 時間の合計は目標に届かない
  ((wall <= limit)) || wall=$limit
  if ((cpu * 20 < wall)); then stalls=$((stalls + 1)); else stalls=0; fi
  if [[ $mode == total ]] && ((stalls >= 3)); then
    echo 'CPU 時間がほとんど進まないため、やめる' >&2
    exit 1
  fi
done

summary="このバイナリの合計は CPU 時間で $(total) 秒"
if [[ $stopped ]]; then
  echo "止めた。$summary" >&2
  exit 130
fi
echo "終わり。$summary" >&2
