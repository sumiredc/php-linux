#!/usr/bin/env bash
# README の「始め方」を、何もない Ubuntu の中で、書いてあるとおりに動かす。Docker が要る。
#   ci/readme.sh        動かす。コミットしていない変更は入らない
#   ci/readme.sh print  動かす物を表示するだけ
# コンテナの中で別の Docker を動かすため、特権を付ける。手元のイメージやキャッシュは使わない。
# README と違うのは、ログインし直す代わりに新しいシェルを使う所、systemd の代わりに自分で dockerd を起動する所、
# GitHub の代わりに今のコミットを clone する所だけ。
# 「始め方」の中の、次の見出し (### も含む) までが対象。
set -euo pipefail
export LC_ALL=C # macOS の awk は、日本語の違う見出しを同じと見なすことがある
cd "$(dirname "$0")/.."

# 1 つ目の sh のブロック (道具を入れる) だけか、残りを取り出す。php のブロックは app.php に保存する
blocks() { # first か rest
  awk -v want="$1" '
    /^##+ / { inside = ($0 == "## 始め方") }
    !inside { next }
    /^```(sh|php)$/ {
      kind = substr($0, 4); n++
      if (kind == "php" && want == "rest") print "cat >app.php <<\"END_OF_README\""
      next
    }
    /^```$/ { if (kind == "php" && want == "rest") print "END_OF_README"; kind = ""; next }
    kind != "" && (n == 1) == (want == "first") { print }
  ' README.md
}
first=$(blocks first)
rest=$(blocks rest)
# 見出しや形を変えて、何も確かめなくなることを防ぐ
[[ $first == *'apt-get install'* && $rest == *'kernel/build.sh'* && $rest == *'Sandbox::open'* && $rest == *'php app.php'* ]] ||
  { echo 'README の「始め方」から、手順を取り出せない' >&2; exit 1; }
if [[ ${1-} == print ]]; then
  printf '%s\n\n# --- ログインし直す ---\n%s\n' "$first" "$rest"
  exit
fi

container=$(docker run --detach --rm --init --privileged --cpus 4 --volume /var/lib/docker \
  ubuntu:24.04 sleep infinity)
log=$(mktemp)
trap 'docker rm --force --volumes "$container" >/dev/null; rm -f "$log"' EXIT

root() { docker exec --interactive "$container" bash -euo pipefail -c "$1"; }
user() { docker exec --interactive "$container" su - user -c 'bash -exo pipefail -c "$(cat)"'; }

# 普通の PC にはある sudo と、一般ユーザー
root 'apt-get update -qq && apt-get install -y -qq sudo >/dev/null
  useradd --create-home --shell /bin/bash user
  echo "user ALL=(ALL) NOPASSWD: ALL" >/etc/sudoers.d/user'

user <<<"$first"

# cgroup v2 では、プロセスのいる cgroup の下に、制限のある cgroup を作れない
# shellcheck disable=SC2016 # コンテナの中で展開する
root 'mkdir /sys/fs/cgroup/init
  xargs -rn1 <"/sys/fs/cgroup/cgroup.procs" sh -c "echo \$0 >/sys/fs/cgroup/init/cgroup.procs || true" 2>/dev/null
  sed "s/ / +/g; s/^/+/" </sys/fs/cgroup/cgroup.controllers >/sys/fs/cgroup/cgroup.subtree_control'
# container は、コンテナの中では AppArmor の設定をしないように知らせる (docker:dind と同じ)
docker exec --detach --env container=docker "$container" sh -c 'exec dockerd >/var/log/dockerd.log 2>&1'
root 'for _ in {1..30}; do docker info >/dev/null 2>&1 && exit; sleep 1; done; tail -20 /var/log/dockerd.log >&2; exit 1'

git archive HEAD | docker exec --interactive --user user "$container" sh -ec '
  mkdir /tmp/source && cd /tmp/source && tar x
  git init --quiet --initial-branch main && git add --force .
  git -c user.name=ci -c user.email=ci@example.invalid commit --quiet --message source'
root 'git config --system url.file:///tmp/source.insteadOf https://github.com/sumiredc/php-linux.git'

user <<<"$rest" | tee "$log"

# コード例の、始め、途中、終わり
for line in '^Linux ' '^not_found$' '^start$' '^uid=1000(user)'; do
  grep -q "$line" "$log" || { echo "コード例の出力に $line がない" >&2; exit 1; }
done
# README の容量の目安と比べる
root 'du -sh /home/user/php-linux /home/user/.cargo /home/user/.rustup; docker system df'
echo 'README の「始め方」: OK'
