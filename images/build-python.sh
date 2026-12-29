#!/usr/bin/env bash
# Python 入りのイメージを images/out/python.erofs に作る。Docker (BuildKit) が要る。
set -euo pipefail
cd "$(dirname "$0")"

./fetch.sh
# 材料は全てダイジェストで固定してある。ホストの CPU に関係なく作れる
docker build --file python/Dockerfile --output type=local,dest=out out
ls -l out/python.erofs
