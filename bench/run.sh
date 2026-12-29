#!/usr/bin/env bash
# Python 入りのイメージを確かめ、測る。PR ごとの CI では動かさない (手動の .github/workflows/bench.yml から使う)。
# 先に images/build-python.sh と、lib/ への install.sh (ci/local.sh kernel でもよい) を実行しておく。
#   bench/run.sh check   PRD のコード例を動かす
#   bench/run.sh [回数]  速度を、JIT なし、JIT あり、同じ CPU のネイティブで比べる (既定は 3 回で、1 分半ほどかかる)
#   bench/run.sh kw-run [回数]  JIT が速くできる部分の割合を測る (bench/kw-run.sh)
set -euo pipefail
cd "$(dirname "$0")/.."

usage() { sed -n '2,6s/^# //p' "$0" >&2; exit "$1"; }

if [[ ${1-} == kw-run ]]; then
  [[ ${2-3} =~ ^[1-9][0-9]*$ ]] || usage 2
  exec ci/local.sh run "bench/kw-run.sh ${2-3}"
fi
rounds=${1-3}
[[ $rounds == check || $rounds =~ ^[1-9][0-9]*$ ]] || usage 2
[[ -f images/out/python.erofs && -f lib/php_linux_sandbox.ffi.h ]] || usage 1

data=$(mktemp -d)
trap 'rm -rf "$data"' EXIT
chmod 755 "$data" # ネイティブのコンテナは、持ち主と違うユーザーで動くことがある
cp bench/report.py "$data/"
awk 'BEGIN {
  print "date,code,quantity,price"
  for (i = 0; i < 2000; i++)
    printf "2026-%02d-%02d,%s,%d,%.2f\n", i % 12 + 1, i % 28 + 1,
      (i % 200 == 0 ? "invalid" : sprintf("%s-%04d", substr("AABBCCDD", i % 4 * 2 + 1, 2), i)), i % 9 + 1, i * 7 % 1000 / 10
}' >"$data/sales.csv"

# 登録の設定は、lib/ の物を変えずに、Python を足した物を重ねる
in_vm_container() {
  docker run --rm --init --interactive --cpus 2 \
    --user "$(id -u):$(id -g)" --env HOME=/tmp \
    --volume "$PWD:$PWD" --volume "$data:/data:ro" \
    --volume "$PWD/images/python/php-linux-images.json:$PWD/lib/php-linux-images.json:ro" \
    --workdir "$PWD" "$vm_image" "$@"
}
vm_image=php-linux-ci:php-vm-8.3
docker build --quiet --tag "$vm_image" - <ci/php-vm.Dockerfile >/dev/null
in_vm_container composer install --quiet --no-interaction

if [[ $rounds == check ]]; then
  in_vm_container php bench/example.php /data
  exit
fi

# イメージに入れた物と同じ版の、ホストの CPU 用の Python と BusyBox
native_image=$(sed -nE 's/^FROM (python:[^ ]+) AS python-host$/\1/p' images/python/Dockerfile)
# 同じ PC の他の処理の影響が片方に偏らないように、交互に動かす
for ((i = 0; i < rounds; i++)); do
  docker run --rm --cpus 2 --volume "$PWD/bench:/bench:ro" --volume "$data:/data:ro" "$native_image" \
    python3 /bench/native.py /bench /data >>"$data/native.jsonl"
  in_vm_container php bench/vm.php /data off </dev/null >>"$data/vm.jsonl"
  in_vm_container php bench/vm.php /data on </dev/null >>"$data/jit.jsonl"
done
in_vm_container php bench/table.php /data </dev/null
