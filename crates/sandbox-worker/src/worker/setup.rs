//! 起動した直後のゲストの確認と、`/work` の用意。
//!
//! イメージの中が壊れているか、要件を満たさないと、ゲストの `/init` はエラーにせず、root の基本シェルで
//! 起動する。起動の結果は `/run/kw-base` に残る。
//!
//! 起動のたびに動くため、まとめて 1 つのコマンドにする。この時点では、信頼できないコードはまだ動いて
//! いない。
//!
//! # プロセス数の上限
//!
//! 要求されたコマンドは、セッションサービスが fork して動かす。サービスを、プロセス数に上限のある cgroup に移して
//! おくと、後で動かすコマンドは全てその中に入る。init と、その子も移す。コンソールのログインシェルは `user` で動き、
//! `~/.profile` を読む。シェルやサービスが終わると、init が作り直す。どれかを残すと、そこから上限の外で増やせる。
//!
//! 上限を超えると、カーネルが fork を断ってコンソールに書き、VM の
//! スレッドがそれを見つけて VM を止める (`wasi.rs`)。cgroup はカーネルの initramfs が `/sys/fs/cgroup` に用意する。
//!
//! # メモリの枯渇
//!
//! ゲストのメモリが尽きると、カーネルは実行中のプログラムの内容まで捨て、すぐにイメージから読み直す。この
//! 読み込みのメモリの確保 (`GFP_NOFS`) は、OOM killer を動かさずに、他のプロセスが動かすのを待つ。他が全て
//! 眠っていると、誰も動かさないまま、期限まで止まる。
//!
//! そのため、1 秒ごとにメモリを使ってすぐ返すプロセスを、root で残す。足りていれば、何も起きない。1 MiB 使うのは、
//! 少ないと、捨てては読み直すだけのページで間に合ってしまい、OOM killer が動くまでに何秒もかかるため。自分が
//! 読み込みで止まらないように、捨てられることのない initramfs の BusyBox で動かす。

use crate::session::ExitStatus;

/// ゲストで root として動かす。`$1` は、コマンドのプロセスとスレッドの数の上限。`/run/kw-base` をそのまま stdout に出す。
pub(super) const SCRIPT: &str = r#"set -e
cat /run/kw-base
if [ "$(id -u user)" != 1000 ]; then
    echo 'no "user" with uid 1000' >&2
    exit 1
fi
if [ -L /work ]; then
    echo '/work is a symbolic link' >&2
    exit 1
fi
# ファイルの読み書き (files.rs) で使う
for tool in cat chmod mkdir mktemp mv rm stat; do
    if ! command -v "$tool" >/dev/null; then
        echo "no $tool" >&2
        exit 1
    fi
done
# 上の「メモリの枯渇」。OOM killer には選ばれないようにする。sleep がなければ終わり、空回りしない
(
    echo -1000 >/proc/self/oom_score_adj
    cd /run/kw-lower/bin
    exec ./sh -c 'while ./sleep 1 || [ $? -gt 127 ]; do ./dd bs=1M count=1; done'
) </dev/zero >/dev/null 2>&1 &
# 上の「プロセス数の上限」。親 (kwtty) はこのコマンドだけを受け持つプロセスで、その親がサービス
read -r _pid _name _state service _rest <"/proc/$PPID/stat"
cgroups=/sys/fs/cgroup
if ! echo +pids >"$cgroups/cgroup.subtree_control"; then
    echo "no pids controller in $cgroups" >&2
    exit 1
fi
mkdir "$cgroups/commands"
echo "$1" >"$cgroups/commands/pids.max"
# 後から作られる子は、init と同じ所に入る。そのため、init を移してから、既にある子を調べる
echo 1 >"$cgroups/commands/cgroup.procs"
# 改行で終わらないため、読めても失敗になる
read -r children </proc/1/task/1/children || :
for pid in "$service" $children; do
    # もう終わっていれば失敗する
    echo "$pid" 2>/dev/null >"$cgroups/commands/cgroup.procs" || :
done
read -r group <"/proc/$service/cgroup"
if [ "$group" != 0::/commands ]; then
    echo "the session service is in $group" >&2
    exit 1
fi
exec install -d -o user -m 755 /work"#;

/// 指定したイメージがルートになっていれば、全て含まれる
const EXPECTED: [&str; 3] = ["upper=tmpfs", "dev=/dev/wda", "fstype=erofs"];

/// [`SCRIPT`] の結果を調べる。失敗の理由は、ゲストが作れる文字列を含む。
pub(super) fn check(stdout: &[u8], stderr: &[u8], status: ExitStatus) -> Result<(), String> {
    let base = String::from_utf8_lossy(stdout);
    let has = |expected: &&str| base.lines().any(|line| line == *expected);
    if !EXPECTED.iter().all(has) {
        if !has(&"upper=none") {
            return Err(format!(
                "指定したイメージで起動したことを確かめられない ({status:?}): {}",
                String::from_utf8_lossy(stderr).trim_end()
            ));
        }
        let why = base.lines().find_map(|line| line.strip_prefix("why="));
        return Err(format!(
            "ゲストが、指定したイメージではなく基本シェルで起動した。イメージが壊れているか、要件を満たさない: {}",
            why.unwrap_or("理由は不明")
        ));
    }
    if status != ExitStatus::Code(0) {
        return Err(format!(
            "イメージが要件を満たさないか、/work かプロセス数の上限を用意できない ({status:?}): {}",
            String::from_utf8_lossy(stderr).trim_end()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &[u8] = b"name=alpine\nupper=tmpfs\nwhy=no data disk\ndev=/dev/wda\nfstype=erofs\n";

    #[test]
    fn only_the_registered_image_is_accepted() {
        let ok = ExitStatus::Code(0);
        assert_eq!(check(GOOD, b"", ok), Ok(()));
        let base = b"upper=none\nwhy=broken\ndev=/dev/wda\nfstype=erofs\n";
        assert!(check(base, b"", ok).unwrap_err().ends_with(": broken"));
        let text = String::from_utf8_lossy(GOOD);
        for line in EXPECTED {
            // 行の全体が一致しなければ認めない
            for other in ["", "x", &format!("{line}x"), &format!("x{line}")] {
                assert!(check(text.replace(line, other).as_bytes(), b"", ok).is_err());
            }
        }
        let message = check(b"", b"no cat\n", ExitStatus::Code(127)).unwrap_err();
        assert!(message.ends_with(": no cat"), "{message}");

        for status in [ExitStatus::Code(1), ExitStatus::Signal(9)] {
            let message = check(GOOD, b"no space\n", status).unwrap_err();
            assert!(message.contains("/work"), "{message}");
            assert!(message.ends_with("no space"), "{message}");
        }
    }
}
