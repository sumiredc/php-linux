#!/usr/bin/env bash
# 標準入力で GitHub Actions の needs (JSON) を受け取り、1 つでも失敗か取り消しがあれば失敗する。
# 変更検出は必ず成功していること。ほかのジョブは skipped も成功とみなす。
set -euo pipefail

jq -er '
  (to_entries[] | "\(.key): \(.value.result)"),
  if .changes.result == "success"
    and all(.[]; .result == "success" or .result == "skipped")
  then "OK" else "NG\n" | halt_error(1) end
'
