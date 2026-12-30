#!/usr/bin/env bash
# ci/memory.sh が、コンテナの中で動かす。
set -euo pipefail

target=/tmp/target
tree=/tmp/tree
logs=/tmp/valgrind
host=$(rustc -vV | sed -n 's/^host: //p')

fail() {
  echo "$*" >&2
  exit 1
}

copy_tree() { # 写し先
  mkdir "$1"
  tar -C /src --exclude=./.git --exclude=./target --exclude=./fuzz --exclude=./vendor --exclude=./lib \
    --exclude=./kernel/build -cf - . | tar -C "$1" -xf -
}

# ワーカーは、seccomp と rlimit のため ASan では動かない。どちらの検査でも、通常のビルドを使う。
# 配布する物と同じ最適化で、行番号だけを足す
build_release() { # cargo build の引数...
  CARGO_TARGET_DIR=$target CARGO_PROFILE_RELEASE_DEBUG=line-tables-only cargo build --locked --release "$@"
}

# ---- ASan

# 引数は cargo test に渡す。今いるディレクトリの .so を検査する
asan() (
  export CARGO_TARGET_DIR=$target RUSTUP_TOOLCHAIN=$NIGHTLY SANDBOX_REQUIRE_KERNEL=1
  # -rdynamic は、実行ファイルに入る ASan のランタイムを、dlopen した .so から見えるようにする。
  # --target を付けると、ビルド時に動くコード (マクロなど) には RUSTFLAGS が効かない
  export RUSTFLAGS='-Zsanitizer=address -Clink-arg=-rdynamic'
  local runtime
  runtime=$(rustc --print sysroot)/lib/rustlib/$host/lib/librustc-nightly_rt.asan.a
  export SANDBOX_TEST_CC_ARGS="-rdynamic -Wl,--whole-archive $runtime -Wl,--no-whole-archive -lm -ldl"
  export ASAN_OPTIONS=detect_leaks=1:strict_string_checks=1
  export ASAN_SYMBOLIZER_PATH=/src/ci/memory/addr2line
  export LSAN_OPTIONS=suppressions=/src/ci/memory/lsan.supp
  cargo build --locked --target "$host" --package sandbox-ffi
  cp "$target/release/php-linux-worker" "$target/$host/debug/"
  cargo test --locked --no-fail-fast --target "$host" "$@" -- --include-ignored
)

# ---- Valgrind

# 引数のコマンドと、そこから起動した PHP を検査する。誤りか漏れがあれば、ログを出して失敗する
memcheck() {
  rm -rf "$logs"
  mkdir "$logs"
  local status=0 bad
  # .so は PHP が終わる前に外されるため、--keep-debuginfo がないと、漏れの呼び出し元が ??? になる
  valgrind --trace-children=yes --trace-children-skip='*/sh,*/perl*,*/php-linux-worker' \
    --suppressions=/src/ci/memory/valgrind.supp --keep-debuginfo=yes --num-callers=40 \
    --leak-check=full --show-leak-kinds=definite,indirect --errors-for-leak-kinds=definite,indirect \
    --error-exitcode=99 --log-file="$logs/%p" "$@" || status=$?
  bad=$(grep -lE 'ERROR SUMMARY: [1-9]' "$logs"/* || true)
  [[ -z $bad ]] || { xargs cat <<<"$bad" >&2; return 1; }
  grep -q 'ERROR SUMMARY: 0 errors' "$logs"/* || { echo 'Valgrind の結果がない' >&2; return 1; }
  return "$status"
}

# PCRE の JIT が作るコードは、確保した範囲の外まで 16 バイトずつ読み、誤りとされるため、止める
export PHP_INI_SCAN_DIR=:/src/ci/memory/php

# 使うテスト。FPM は、テストのために setuid を付けてあり、Valgrind では動かせない
suite=(--testsuite vm --exclude-group fpm)

# PHP 独自のメモリ管理を使わず、PHP の文字列 1 つごとの範囲も検査する
phpunit() { USE_ZEND_ALLOC=0 memcheck php vendor/bin/phpunit "${suite[@]}" --do-not-cache-result "$@"; }

valgrind_tests() {
  local plan regex count
  plan=$(vendor/bin/phpunit "${suite[@]}" --list-tests | php ci/memory/plan.php ci/memory/valgrind-excluded.txt)
  { read -r count && read -r regex; } <<<"$plan"
  # 出力は、進み具合が見えるように、そのまま流す
  phpunit --exclude-filter "$regex" | tee /tmp/phpunit
  # 飛ばされたテストがあっても気付く
  grep -q "^OK ($count tests, " /tmp/phpunit || fail "動かしたテストが $count 件ではない"
}

# PHP が途中で終わる場合。memory_limit は PHP 独自のメモリ管理でしか働かないため、有効のまま動かす。
# PHP が片付けずに終わる自分のメモリは、その中に入り、漏れとして数えられない。.so のメモリは数えられる
ending() { # 名前 出力に含まれる文 php の引数...
  local name=$1 expected=$2 status=0
  shift 2
  echo "--- PHP の終わり方: $name"
  memcheck php -d display_errors=1 -d log_errors=0 "$@" ci/memory/endings.php "$name" \
    >/tmp/ending 2>/tmp/ending-report || status=$?
  cat /tmp/ending /tmp/ending-report
  grep -qF -- "$expected" /tmp/ending || fail "想定した終わり方をしなかった: $name"
  return "$status"
}

ends_cleanly() { # 終了コード 名前 文 php の引数...
  local expected=$1 status=0
  shift
  ending "$@" || status=$?
  ((status == expected)) || fail "終了コードが $expected ではなく $status: $1"
}

valgrind_endings() {
  ends_cleanly 3 exit ran
  ends_cleanly 255 exception 途中の失敗
  ends_cleanly 255 memory-limit 'Allowed memory size' -d memory_limit=4M
  ends_cleanly 3 exit-in-handler handler
  ends_cleanly 255 time-limit 'Maximum execution time'

  # 避けられない漏れ。受け取る前の結果 1 つだけで、VM と他の物は残らない (README.md)
  if ending time-limit-in-call 'Maximum execution time' \
    -d disable_functions=set_time_limit -d max_execution_time=100; then
    fail '漏れが見つからない。直ったのなら、README.md とこの検査を直す'
  fi
  # 結果の本体 1 つと、メタデータ、stdout、stderr の 3 つ
  if ! grep -qE 'definitely lost: [0-9,]+ bytes in 1 blocks' /tmp/ending-report ||
    ! grep -qE 'indirectly lost: [0-9,]+ bytes in 3 blocks' /tmp/ending-report ||
    ! grep -q 'ERROR SUMMARY: 4 errors' /tmp/ending-report ||
    (($(grep -c ': sandbox_exec ' /tmp/ending-report) != 4)); then
    fail '想定と違う漏れがある'
  fi
}

# ---- 検査そのものの確認

detects() { # 道具 欠陥 報告に含まれる文 コマンド...
  local tool=$1 defect=$2 expected=$3
  shift 3
  if "$@" >/tmp/report 2>&1; then
    fail "$tool が ${defect} を見逃した"
  fi
  # ビルドの失敗や他の誤りを、見つけたことにしない。場所が分かるように、.so の公開関数の名前も出るはず
  if ! grep -F -m 1 -- "$expected" /tmp/report || ! grep -q ' sandbox_[a-z_]* ' /tmp/report; then
    cat /tmp/report >&2
    fail "$tool が ${defect} とは違う理由で失敗した"
  fi
  echo "OK: $tool が ${defect} を見つけた"
}

defects() {
  local defect asan memcheck
  target=/tmp/target-defects
  mkdir -p "$target/release"
  cp /tmp/target/release/php-linux-worker "$target/release/"
  while IFS='|' read -r defect asan memcheck; do
    echo "--- 欠陥: $defect"
    copy_tree "/tmp/$defect"
    cp -R "$tree/vendor" "/tmp/$defect/"
    cd "/tmp/$defect"
    patch --strip=1 --fuzz=0 <"ci/memory/defects/$defect.patch"
    [[ -z $asan ]] ||
      detects ASan "$defect" "$asan" asan --package sandbox-ffi --test vm large_binary_data_survives
    build_release --package sandbox-ffi
    CARGO_TARGET_DIR=$target ./install.sh lib
    # --track-origins は、初期化していない値がどこで確保されたかを出す。遅いため、普段は使わない
    VALGRIND_OPTS=--track-origins=yes detects Valgrind "$defect" "$memcheck" phpunit --filter 'ExecTest::testBinaryDataSurvives$'
  done <<'LIST'
leak|LeakSanitizer: detected memory leaks|are definitely lost
double-free|attempting double-free|Invalid free()
use-after-free|heap-use-after-free|Invalid read
out-of-bounds|heap-buffer-overflow|Invalid read
uninitialized||uninitialised value
LIST
}

# ----

copy_tree "$tree"
cd "$tree"
build_release --package sandbox-ffi --package sandbox-worker
what=${1-all}
if [[ $what != asan ]]; then
  CARGO_TARGET_DIR=$target ./install.sh lib
  composer install --no-interaction --no-progress
fi
[[ $what != all && $what != asan ]] || asan --package sandbox-ffi --package sandbox-proto
if [[ $what == all || $what == valgrind ]]; then
  valgrind_tests
  valgrind_endings
fi
[[ $what != all && $what != defects ]] || defects
echo "メモリ検査 ($what): 問題なし"
