//! 起動した直後のゲストの確認と、`/work` の用意。
//!
//! イメージの中が壊れているか、要件を満たさないと、ゲストの `/init` はエラーにせず、root の基本シェルで
//! 起動する。起動の結果は `/run/kw-base` に残る。
//!
//! 起動のたびに動くため、まとめて 1 つのコマンドにする。この時点では、信頼できないコードはまだ動いて
//! いない。

use crate::session::ExitStatus;

/// ゲストで root として動かす。`/run/kw-base` をそのまま stdout に出す。
pub(super) const SCRIPT: &str = r#"set -e
cat /run/kw-base
if ! grep -q '^user:[^:]*:1000:' /etc/passwd; then
    echo 'no "user" with uid 1000' >&2
    exit 1
fi
# ファイルの読み書き (files.rs) で使う
for tool in cat chmod mkdir mktemp mv rm stat; do
    if ! command -v "$tool" >/dev/null; then
        echo "no $tool" >&2
        exit 1
    fi
done
exec install -d -o user -m 755 /work"#;

/// 指定したイメージがルートになっていれば、全て含まれる
const EXPECTED: [&str; 3] = ["upper=tmpfs", "dev=/dev/wda", "fstype=erofs"];

/// [`SCRIPT`] の結果を調べる。失敗の理由は、ゲストが作れる文字列を含む。
pub(super) fn check(stdout: &[u8], stderr: &[u8], status: ExitStatus) -> Result<(), String> {
    let base = String::from_utf8_lossy(stdout);
    let has = |expected: &&str| base.lines().any(|line| line == *expected);
    if !EXPECTED.iter().all(has) {
        let why = base.lines().find_map(|line| line.strip_prefix("why="));
        return Err(format!(
            "ゲストが、指定したイメージではなく基本シェルで起動した。イメージが壊れているか、要件を満たさない: {}",
            why.unwrap_or("理由は不明")
        ));
    }
    if status != ExitStatus::Code(0) {
        return Err(format!(
            "イメージが要件を満たさないか、/work を用意できない ({status:?}): {}",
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
        assert!(check(b"", b"", ok).is_err());

        for status in [ExitStatus::Code(1), ExitStatus::Signal(9)] {
            let message = check(GOOD, b"no space\n", status).unwrap_err();
            assert!(message.contains("/work"), "{message}");
            assert!(message.ends_with("no space"), "{message}");
        }
    }
}
