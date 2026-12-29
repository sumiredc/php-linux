//! ファイルの読み書き。セッションプロトコルに専用の機能がないため、ゲストのシェルの定型手順で行う。
//!
//! unkernel の `js/core/guest-files.ts` を手本にした (`LICENSE-unkernel-js`)。違いは、
//! 親ディレクトリを作ることと、失敗を種類に分けること。
//!
//! - パスは引数で渡し、スクリプトには埋め込まない。絶対パスなので、オプションにも見えない
//! - 結果は終了コードで伝える。種類が分からない失敗は、コマンドの文言の末尾 (`strerror`) で分ける。
//!   その前にはパスが入りうるため、末尾だけを見る
//! - ゲストは信頼しない。大きさや内容を偽れるため、読み込む量の上限は [`Control`](super::control) も守る

use sandbox_proto::{Exit, FileErrorCode, ReadFile, WriteFile};

use crate::session::{Command, InvalidCommand};

const USER: &str = "user";

const NOT_FOUND: u8 = 65;
const DENIED: u8 = 66;
const NOT_REGULAR: u8 = 67;
const NO_SPACE: u8 = 68;
const TOO_LARGE: u8 = 69;

/// `コマンド || fail 文言 終了コード`。コマンドを動かせなかったときは、その終了コード (126 と 127) のまま終わる。
/// 次に、文言から分かる種類を優先する。
const FAIL: &str = r#"
fail() {
    code=$?
    printf '%s\n' "$1" >&2
    case $code in 126 | 127) exit "$code" ;; esac
    case $1 in
    *': Permission denied' | *': Operation not permitted' | *': Read-only file system') exit 66 ;;
    *': No space left on device') exit 68 ;;
    esac
    exit "$2"
}
"#;

/// 引数はパスと上限。通常のファイルと確かめてから開き、FIFO やデバイスでは待たない。
const READ: &str = r#"
if [ -f "$1" ]; then
    size=$(stat -L -c %s -- "$1" 2>&1) || fail "$size" 65
    [ "$size" -le "$2" ] || exit 69
    { exec cat; } <"$1"
    exit 66 # 開けなかったときだけ、ここに来る
fi
why=$(stat -L -- "$1" 2>&1) && exit 67
fail "$why" 65
"#;

/// 引数はパスと大きさ。同じディレクトリの一時ファイルに書き、量を確かめてから置き換える。
///
/// 移動してから相対パスで扱うのは、一時ファイルのパスが長さの上限を超えないようにするため。
const WRITE: &str = r#"
umask 022
dir=${1%/*}/
[ -d "$dir" ] || why=$(mkdir -p -- "$dir" 2>&1) || fail "$why" 65
cd -P "$dir" || exit 66
dst=./${1##*/}
[ ! -L "$dst" ] || exit 67
mode=644
if [ -f "$dst" ]; then
    [ -w "$dst" ] || exit 66
    mode=$(stat -c %a -- "$dst" 2>&1) || fail "$mode" 67
    mode=$(printf %o "$((0$mode & 0777))")
elif [ -e "$dst" ]; then
    exit 67
fi
tmp=$(mktemp ./.php-linux.XXXXXX 2>&1) || fail "$tmp" 66
trap 'rm -f -- "$tmp"' EXIT
cat >"$tmp" || fail 'cannot write' 68
size=$(stat -c %s -- "$tmp" 2>&1) || fail "$size" 68
[ "$size" = "$2" ] || exit 68
# 他に失敗するのは、マウント先になっているなど、置き換えられない物
why=$(chmod "$mode" "$tmp" 2>&1 && mv -fT -- "$tmp" "$dst" 2>&1) || fail "$why" 67
trap - EXIT
"#;

pub(super) fn read(request: &ReadFile) -> Result<Command, InvalidCommand> {
    // シェルの整数は i64
    command(READ, &request.path, request.max_bytes.min(i64::MAX as u64))
}

pub(super) fn write(request: &WriteFile) -> Result<Command, InvalidCommand> {
    command(WRITE, &request.path, request.size)
}

fn command(script: &str, path: &str, number: u64) -> Result<Command, InvalidCommand> {
    let script = format!("{FAIL}{script}");
    let args = ["sh", "-c", &script, "sh", path, &number.to_string()];
    // 失敗の文言を読むため、翻訳させない
    Command::new(&args, [("LC_ALL", "C")], "/", USER)
}

/// 手順の終わり方を調べる。`None` は、手順がどこかで壊れたことを表す。
pub(super) fn check(exit: Exit, stderr: &str) -> Option<Result<(), FileErrorCode>> {
    let Exit::Code(code) = exit else { return None };
    if code != 0 && is_shortage(stderr) {
        return Some(Err(FileErrorCode::NoSpace));
    }
    Some(Err(match code {
        0 => return Some(Ok(())),
        NOT_FOUND => FileErrorCode::NotFound,
        DENIED => FileErrorCode::PermissionDenied,
        // 1 は、開けたのに読めなかったとき。/sys の一部のような、見かけだけの通常のファイルで起きる
        NOT_REGULAR | 1 => FileErrorCode::NotRegularFile,
        NO_SPACE => FileErrorCode::NoSpace,
        TOO_LARGE => FileErrorCode::TooLarge,
        _ => return None,
    }))
}

/// メモリかプロセスの数が足りないという文言で終わるか。シェルが fork できないと、手順のどこでも起き、終了コード
/// では分からない。VM は壊れておらず、空けば続けられる。プロセスの数は、普通は VM の上限が先に働くため、ゲストの
/// root がカーネルの設定を変えたときだけ。
pub(super) fn is_shortage(message: &str) -> bool {
    // 前から順に、EAGAIN、ENOMEM (glibc と musl)、理由を書かない dash
    [
        ": Resource temporarily unavailable",
        ": Cannot allocate memory",
        ": Out of memory",
        ": Cannot fork",
    ]
    .iter()
    .any(|end| message.trim_end().ends_with(end))
}

pub(super) fn describe(code: FileErrorCode) -> &'static str {
    match code {
        FileErrorCode::NotFound => "ファイルがないか、パスの途中がディレクトリではない",
        FileErrorCode::PermissionDenied => "user に権限がない",
        FileErrorCode::NotRegularFile => "読み書きできる通常のファイルではない",
        FileErrorCode::NoSpace => "ゲストの空き容量かメモリが足りない",
        FileErrorCode::TooLarge => "ファイルが max_bytes より大きい",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_match_the_scripts() {
        let all = format!("{FAIL}{READ}{WRITE}");
        for code in [NOT_FOUND, DENIED, NOT_REGULAR, NO_SPACE, TOO_LARGE] {
            assert!(all.contains(&format!("{code}")), "{code}");
            assert!(matches!(check(Exit::Code(code), ""), Some(Err(_))));
        }
        assert_eq!(check(Exit::Code(0), ""), Some(Ok(())));
        for exit in [Exit::Code(2), Exit::Code(127), Exit::Signal(9)] {
            assert_eq!(check(exit, "sh: syntax error"), None);
        }
    }

    #[test]
    fn a_shortage_is_not_a_broken_procedure() {
        for message in [
            "sh: can't fork: Resource temporarily unavailable\n",
            "sh: 3: Cannot fork",
            "x\nsh: cat: Out of memory",
        ] {
            let expected = Some(Err(FileErrorCode::NoSpace));
            assert_eq!(check(Exit::Code(2), message), expected);
        }
        assert_eq!(check(Exit::Code(2), "Cannot fork: x"), None);
    }
}
