#!/usr/bin/env bash
# 標準入力で GitHub Actions の needs (JSON) を受け取り、1 つでも失敗か取り消しがあれば失敗する。
# 変更検出と、選ばれた領域と同じ名前のジョブは、必ず成功していること。対象外のジョブは skipped でもよい。
set -euo pipefail

jq -er '
  . as $needs
  | (to_entries[] | "\(.key): \(.value.result)"),
  if .changes.result == "success"
    and all(.[]; .result == "success" or .result == "skipped")
    and all(.changes.outputs.areas | fromjson[]; $needs[.].result == "success")
  then "OK" else "NG\n" | halt_error(1) end
'
