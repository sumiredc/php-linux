//! 設定とリクエストの JSON の検査。仕様は `PRD.md` §5.1。
//!
//! エラーの文言には、値を入れない。環境変数などの秘密が、呼び出し元のログに残るのを防ぐため。

use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::time::Duration;

use sandbox_proto::{Exec, Open};
use serde_json::{Map, Value};

use crate::images;

type Result<T> = std::result::Result<T, String>;

const MEMORY_MB: RangeInclusive<u64> = 64..=2048;
const DEFAULT_MEMORY_MB: u64 = 128;
/// どの期限にも共通の範囲。1 日まで。0 (無期限) は指定できない
const TIMEOUT_MS: RangeInclusive<u64> = 1..=24 * 60 * 60 * 1000;
const DEFAULT_TIMEOUT_MS: u64 = 5000;
const DEFAULT_SESSION_TIMEOUT_MS: u64 = 600_000;
const DEFAULT_IDLE_TIMEOUT_MS: u64 = 120_000;
/// 1 GiB まで。結果は、`.so` と呼び出し元のメモリに置くため
const OUTPUT_LIMIT: RangeInclusive<u64> = 1..=1 << 30;
const DEFAULT_OUTPUT_LIMIT: u64 = 8 << 20;
const DEFAULT_CWD: &str = "/work";
const DEFAULT_USER: &str = "user";
const MAX_USER: usize = 64;
/// Linux の `PATH_MAX` (終端の NUL を除く) と `NAME_MAX`
const MAX_PATH: usize = 4095;
const MAX_NAME: usize = 255;
/// ゲストのセッションプロトコルの OPEN フレームの上限と、その固定部分、項目ごとの見出し。
const MAX_TOTAL: usize = u16::MAX as usize;
const FIXED: usize = 10;
const ITEM: usize = 3;

/// `sandbox_open` の設定。
#[derive(Debug)]
pub(crate) struct Config {
    /// イメージの登録名。形だけを確かめてある。なければ既定のイメージ
    pub(crate) image: Option<String>,
    pub(crate) vm: Open,
    pub(crate) boot_timeout: Duration,
    /// ファイル操作 1 回の期限
    pub(crate) io_timeout: Duration,
}

/// `sandbox_exec` のリクエスト。
#[derive(Debug)]
pub(crate) struct ExecRequest {
    pub(crate) exec: Exec,
    pub(crate) timeout: Duration,
    /// stdout と stderr の合計の上限
    pub(crate) output_limit: usize,
}

pub(crate) fn open(json: &[u8]) -> Result<Config> {
    let mut fields = Fields::parse(json)?;
    let image = match fields.take("image") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if images::is_name(&name) => Some(name),
        Some(Value::String(_)) => {
            return Err(format!("image が登録名ではない ({})", images::NAME_RULE));
        }
        Some(_) => return Err("image が文字列ではない".into()),
    };
    let jit = match fields.take("jit") {
        None => false,
        Some(Value::Bool(jit)) => jit,
        Some(_) => return Err("jit が真偽値ではない".into()),
    };
    let memory_limit_mb = fields.integer("memory_limit_mb", MEMORY_MB, DEFAULT_MEMORY_MB)? as u32;
    let boot_timeout = fields.timeout("boot_timeout_ms")?;
    let io_timeout = fields.timeout("io_timeout_ms")?;
    let session_timeout_ms =
        fields.integer("session_timeout_ms", TIMEOUT_MS, DEFAULT_SESSION_TIMEOUT_MS)?;
    let idle_timeout_ms = fields.integer("idle_timeout_ms", TIMEOUT_MS, DEFAULT_IDLE_TIMEOUT_MS)?;
    fields.finish()?;
    Ok(Config {
        image,
        vm: Open {
            memory_limit_mb,
            session_timeout_ms,
            idle_timeout_ms,
            jit,
        },
        boot_timeout,
        io_timeout,
    })
}

pub(crate) fn exec(json: &[u8]) -> Result<ExecRequest> {
    let mut fields = Fields::parse(json)?;
    let command = match fields.take("command") {
        None => return Err("command がない".into()),
        Some(Value::Array(args)) => args
            .into_iter()
            .map(|arg| string(arg, "command の要素"))
            .collect::<Result<Vec<_>>>()?,
        Some(_) => return Err("command が配列ではない".into()),
    };
    let env = match fields.take("env") {
        None => BTreeMap::new(),
        Some(Value::Object(env)) => env
            .into_iter()
            .map(|(name, value)| Ok((name, string(value, "env の値")?)))
            .collect::<Result<_>>()?,
        Some(_) => return Err("env がオブジェクトではない".into()),
    };
    let mut text = |name, default: &str| match fields.take(name) {
        None => Ok(default.to_owned()),
        Some(value) => string(value, name),
    };
    let exec = Exec {
        command,
        env,
        cwd: text("cwd", DEFAULT_CWD)?,
        user: text("user", DEFAULT_USER)?,
    };
    let timeout = fields.timeout("timeout_ms")?;
    let output_limit =
        fields.integer("output_limit_bytes", OUTPUT_LIMIT, DEFAULT_OUTPUT_LIMIT)? as usize;
    fields.finish()?;
    check(&exec)?;
    Ok(ExecRequest {
        exec,
        timeout,
        output_limit,
    })
}

/// ワーカーの `session::Command` と同じ条件。
fn check(request: &Exec) -> Result<()> {
    if request.command.first().is_none_or(String::is_empty) {
        return Err("command に、実行するプログラムがない".into());
    }
    if request.cwd.is_empty() {
        return Err("cwd が空".into());
    }
    if request.user.is_empty() || request.user.len() > MAX_USER {
        return Err(format!("user が 1 から {MAX_USER} バイトではない"));
    }
    if request
        .env
        .keys()
        .any(|name| name.is_empty() || name.contains('='))
    {
        return Err("env の名前が空か、= を含む".into());
    }
    let mut strings = request
        .command
        .iter()
        .chain(request.env.iter().flat_map(|(name, value)| [name, value]))
        .chain([&request.cwd, &request.user]);
    if strings.any(|value| value.contains('\0')) {
        return Err("command、env、cwd、user のどれかが NUL を含む".into());
    }

    let args = request.command.iter().map(String::len);
    let env = request
        .env
        .iter()
        .map(|(name, value)| name.len() + 1 + value.len());
    // 最後の 0 は、パイプを使うことを表す空の項目
    let rest = [request.cwd.len(), request.user.len(), 0];
    let total = FIXED
        + args
            .chain(env)
            .chain(rest)
            .map(|len| ITEM + len)
            .sum::<usize>();
    if total > MAX_TOTAL {
        return Err(format!(
            "command、env、cwd、user の合計が長すぎる: {total} バイト (上限 {MAX_TOTAL})"
        ));
    }
    Ok(())
}

/// ファイル操作のパス。シンボリックリンクと `..` は、ゲストが解決する。
pub(crate) fn path(path: &[u8]) -> Result<String> {
    let path = str::from_utf8(path).map_err(|_| "path が UTF-8 ではない")?;
    if path.contains('\0') {
        return Err("path が NUL を含む".into());
    }
    if !path.starts_with('/') {
        return Err("path が絶対パスではない".into());
    }
    if path.len() > MAX_PATH || path.split('/').any(|name| name.len() > MAX_NAME) {
        return Err(format!(
            "path が長すぎる (全体は {MAX_PATH} バイト、名前は {MAX_NAME} バイトまで)"
        ));
    }
    if matches!(path.rsplit('/').next(), Some("" | "." | "..")) {
        return Err("path の最後がファイル名ではない".into());
    }
    Ok(path.to_owned())
}

fn string(value: Value, name: &str) -> Result<String> {
    match value {
        Value::String(value) => Ok(value),
        _ => Err(format!("{name} が文字列ではない")),
    }
}

struct Fields(Map<String, Value>);

impl Fields {
    fn parse(json: &[u8]) -> Result<Self> {
        match serde_json::from_slice(json) {
            Ok(Value::Object(fields)) => Ok(Self(fields)),
            Ok(_) => Err("JSON のオブジェクトではない".into()),
            Err(error) => Err(format!(
                "JSON の誤り ({} 行 {} 桁)",
                error.line(),
                error.column()
            )),
        }
    }

    fn take(&mut self, name: &str) -> Option<Value> {
        self.0.remove(name)
    }

    fn integer(&mut self, name: &str, range: RangeInclusive<u64>, default: u64) -> Result<u64> {
        match self.take(name).map(|value| value.as_u64()) {
            None => Ok(default),
            Some(Some(value)) if range.contains(&value) => Ok(value),
            Some(_) => Err(format!(
                "{name} が {} から {} の整数ではない",
                range.start(),
                range.end()
            )),
        }
    }

    fn timeout(&mut self, name: &str) -> Result<Duration> {
        let ms = self.integer(name, TIMEOUT_MS, DEFAULT_TIMEOUT_MS)?;
        Ok(Duration::from_millis(ms))
    }

    /// 残っているフィールドを断る。
    fn finish(self) -> Result<()> {
        match self.0.keys().next() {
            None => Ok(()),
            Some(name) => Err(format!("未知のフィールド: {name:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[track_caller]
    fn refused<T: std::fmt::Debug>(result: Result<T>, expected: &str) {
        let message = result.unwrap_err();
        assert!(message.contains(expected), "{message}");
        assert!(!message.contains("secret"), "{message}");
    }

    #[test]
    fn open_accepts_only_what_is_implemented() {
        let open = |value: Value| open(value.to_string().as_bytes());
        let memory = |value: Value| open(value).unwrap().vm.memory_limit_mb;
        assert_eq!(memory(json!({})), 128);
        assert_eq!(memory(json!({"image": null})), 128);
        assert_eq!(memory(json!({"memory_limit_mb": 64})), 64);
        assert_eq!(memory(json!({"memory_limit_mb": 2048})), 2048);

        for value in [
            json!(63),
            json!(2049),
            json!(-1),
            json!(128.0),
            json!("128"),
            json!(null),
        ] {
            refused(open(json!({"memory_limit_mb": value})), "memory_limit_mb");
        }
        let image = |value: Value| open(json!({"image": value})).unwrap().image;
        assert_eq!(image(json!(null)), None);
        assert_eq!(image(json!("python3.13")).as_deref(), Some("python3.13"));
        for name in ["", "/secret", "../secret", "secret/a", "secret\0"] {
            refused(open(json!({"image": name})), "image が登録名");
        }
        refused(open(json!({"image": 1})), "image が文字列");
        let jit = |value: Value| open(value).unwrap().vm.jit;
        assert!(!jit(json!({})));
        assert!(!jit(json!({"jit": false})));
        assert!(jit(json!({"jit": true})));
        refused(open(json!({"jit": 0})), "jit が真偽値");
        refused(
            open(json!({"memory_mb": 1})),
            "未知のフィールド: \"memory_mb\"",
        );
        refused(open(json!([])), "オブジェクト");
    }

    #[test]
    fn limits_have_defaults_and_ranges() {
        let open = |value: Value| open(value.to_string().as_bytes());
        let exec = |name: &str, value: &Value| {
            exec(
                json!({"command": ["a"], name: value})
                    .to_string()
                    .as_bytes(),
            )
        };
        let config = open(json!({})).unwrap();
        assert_eq!(config.boot_timeout, Duration::from_secs(5));
        assert_eq!(config.io_timeout, Duration::from_secs(5));
        assert_eq!(config.vm.session_timeout_ms, 600_000);
        assert_eq!(config.vm.idle_timeout_ms, 120_000);
        let config = json!({"session_timeout_ms": 86_400_000, "idle_timeout_ms": 1});
        let config = open(config).unwrap();
        assert_eq!(config.vm.session_timeout_ms, 86_400_000);
        assert_eq!(config.vm.idle_timeout_ms, 1);
        let config = open(json!({"boot_timeout_ms": 1, "io_timeout_ms": 86_400_000})).unwrap();
        assert_eq!(config.boot_timeout, Duration::from_millis(1));
        assert_eq!(config.io_timeout, Duration::from_secs(86400));
        let request = exec("timeout_ms", &json!(86_400_000)).unwrap();
        assert_eq!(request.timeout, Duration::from_secs(86400));
        for limit in [1, 1 << 30] {
            let request = exec("output_limit_bytes", &json!(limit)).unwrap();
            assert_eq!(request.output_limit, limit);
        }

        for value in [
            json!(0),
            json!(-1),
            json!(1.0),
            json!("1"),
            json!(null),
            json!(86_400_001),
            json!(u64::MAX),
        ] {
            for name in [
                "boot_timeout_ms",
                "io_timeout_ms",
                "session_timeout_ms",
                "idle_timeout_ms",
            ] {
                let expected = format!("{name} が 1 から 86400000 の整数");
                refused(open(json!({name: value})), &expected);
            }
            refused(exec("timeout_ms", &value), "timeout_ms が 1 から 86400000");
        }
        for value in [json!(0), json!(-1), json!(null), json!((1 << 30) + 1)] {
            let expected = "output_limit_bytes が 1 から 1073741824";
            refused(exec("output_limit_bytes", &value), expected);
        }
    }

    #[test]
    fn malformed_json_is_refused() {
        let deep = "[".repeat(100_000);
        for json in [
            &b""[..],
            b"{",
            b"{}x",
            b"\xff",
            b"{\"a\":\"\xff\"}",
            deep.as_bytes(),
        ] {
            refused(open(json), "JSON の誤り");
            refused(exec(json), "JSON の誤り");
        }
    }

    #[test]
    fn exec_fills_the_defaults() {
        let limits = exec(br#"{"command": ["a"]}"#).unwrap();
        assert_eq!(limits.timeout, Duration::from_secs(5));
        assert_eq!(limits.output_limit, 8 << 20);
        let exec = |json: &[u8]| exec(json).map(|request| request.exec);
        let request = exec(br#"{"command": ["a", ""]}"#).unwrap();
        assert_eq!(request.command, ["a", ""]);
        assert!(request.env.is_empty());
        assert_eq!((&*request.cwd, &*request.user), ("/work", "user"));
        let request =
            exec(br#"{"command": ["a"], "env": {"A": "b=c"}, "cwd": "/", "user": "0"}"#).unwrap();
        assert_eq!(request.env["A"], "b=c");
        assert_eq!((&*request.cwd, &*request.user), ("/", "0"));
        // 同じ名前があれば、最後の物を使う
        let request =
            exec(br#"{"command": ["a"], "command": ["b"], "env": {"A": "1", "A": "2"}}"#).unwrap();
        assert_eq!((&*request.command[0], &*request.env["A"]), ("b", "2"));
    }

    #[test]
    fn exec_refuses_what_the_guest_cannot_take() {
        let exec = |mut value: Value| {
            let fields = value.as_object_mut().unwrap();
            fields.entry("command").or_insert(json!(["a"]));
            exec(value.to_string().as_bytes())
        };
        refused(super::exec(b"{}"), "command がない");
        for command in [json!([]), json!([""])] {
            refused(exec(json!({"command": command})), "プログラムがない");
        }
        refused(exec(json!({"command": "secret"})), "配列");
        refused(exec(json!({"command": ["a", 1]})), "command の要素");
        refused(exec(json!({"env": ["secret"]})), "env がオブジェクト");
        refused(exec(json!({"env": {"A": 1}})), "env の値");
        for name in ["", "A=B"] {
            refused(exec(json!({"env": {name: "secret"}})), "env の名前");
        }
        refused(exec(json!({"cwd": ""})), "cwd が空");
        refused(exec(json!({"cwd": null})), "cwd が文字列");
        refused(exec(json!({"user": ""})), "user が 1 から");
        refused(exec(json!({"user": "u".repeat(65)})), "user が 1 から");
        assert!(exec(json!({"user": "u".repeat(64)})).is_ok());
        for value in [
            json!({"command": ["a", "secret\0"]}),
            json!({"env": {"A\0": ""}}),
            json!({"env": {"A": "\0"}}),
            json!({"cwd": "/\0"}),
            json!({"user": "a\0"}),
        ] {
            refused(exec(value), "NUL");
        }
        refused(
            exec(json!({"stdin": "secret"})),
            "未知のフィールド: \"stdin\"",
        );
    }

    #[test]
    fn only_absolute_paths_of_files_are_accepted() {
        let long = format!("/{}", "x".repeat(255));
        let deep = format!("{}{}", "/x".repeat(2047), "y");
        assert_eq!(deep.len(), 4095);
        for good in [
            "/a",
            "/日本/ -a\n'\"$(b)",
            "/a/../b",
            "//a",
            "/...",
            &long,
            &deep,
        ] {
            assert_eq!(path(good.as_bytes()).as_deref(), Ok(good));
        }
        for (bad, expected) in [
            (&b""[..], "絶対パス"),
            (b"secret", "絶対パス"),
            (b"./secret", "絶対パス"),
            (b"/secret\0", "NUL"),
            (b"/secret\xff", "UTF-8"),
            (b"/", "ファイル名"),
            (b"/secret/", "ファイル名"),
            (b"/secret/.", "ファイル名"),
            (b"/secret/..", "ファイル名"),
            (format!("{long}x/a").as_bytes(), "長すぎる"),
            (format!("{deep}y").as_bytes(), "長すぎる"),
        ] {
            refused(path(bad), expected);
        }
    }

    #[test]
    fn the_total_length_is_limited() {
        let exec = |len| {
            let value = json!({
                "command": ["cat", "x".repeat(len)], "env": {"A": "b"}, "cwd": "/", "user": "root",
            });
            exec(value.to_string().as_bytes())
        };
        // 固定部分、cat、引数、A=b、/、root、空の項目
        let rest = 10 + (3 + 3) + 3 + (3 + 3) + (3 + 1) + (3 + 4) + 3;
        assert!(exec(65535 - rest).is_ok());
        refused(exec(65536 - rest), "65536 バイト");
    }
}
