//! イメージの登録。`.so` と同じディレクトリの [`FILE_NAME`] に、名前とパスを書く。
//!
//! ```json
//! {
//!   "default": "alpine",
//!   "images": {
//!     "alpine": "alpine.erofs",
//!     "python": "/srv/images/python.erofs"
//!   }
//! }
//! ```
//!
//! 相対パスは、このファイルのあるディレクトリから数える。同じ名前が複数あれば、後の物を使う。ここではイメージを開くだけで、中身はワーカーが
//! 検査する。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::result::{Outcome, Status};

const FILE_NAME: &str = "php-linux-images.json";
const MAX_SIZE: u64 = 1024 * 1024;
const MAX_NAME: usize = 64;
pub(crate) const NAME_RULE: &str =
    "英小文字、数字、. _ - だけの 1 から 64 文字で、先頭は英小文字か数字";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    /// `image` を省略したときに使う名前
    default: String,
    images: BTreeMap<String, PathBuf>,
}

/// パスと紛れないように、使える文字を絞る。
pub(crate) fn is_name(name: &str) -> bool {
    let allowed = |b: u8| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-');
    name.len() <= MAX_NAME
        && name.bytes().all(allowed)
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
}

/// 登録されたイメージを、読み取り専用で開く。`name` がなければ既定のイメージにする。
pub(crate) fn open(dir: &Path, name: Option<&str>) -> Result<File, Outcome> {
    let engine_error = |message| Outcome::failure(Status::EngineError, message);
    let path = dir.join(FILE_NAME);
    let registry = Registry::read(&path).map_err(|reason| {
        engine_error(format!(
            "イメージの設定 {} を使えない: {reason}",
            path.display()
        ))
    })?;
    let name = name.unwrap_or(&registry.default);
    let Some(image) = registry.images.get(name) else {
        return Err(Outcome::failure(
            Status::InvalidRequest,
            format!("image {name:?} は登録されていない"),
        ));
    };
    let image = dir.join(image);
    open_file(&image).map_err(|e| {
        engine_error(format!(
            "イメージ {name:?} のファイル {} を開けない: {e}",
            image.display()
        ))
    })
}

impl Registry {
    fn read(path: &Path) -> Result<Self, String> {
        let mut json = Vec::new();
        open_file(path)
            .and_then(|file| file.take(MAX_SIZE + 1).read_to_end(&mut json))
            .map_err(|e| e.to_string())?;
        if json.len() as u64 > MAX_SIZE {
            return Err(format!("{MAX_SIZE} バイトを超える"));
        }
        let registry: Self = serde_json::from_slice(&json).map_err(|e| e.to_string())?;
        if let Some(name) = registry.images.keys().find(|name| !is_name(name)) {
            return Err(format!("名前 {name:?} が正しくない ({NAME_RULE})"));
        }
        if !registry.images.contains_key(&registry.default) {
            return Err(format!(
                "default の {:?} が images にない",
                registry.default
            ));
        }
        Ok(registry)
    }
}

/// 通常のファイルを開く。パイプなどでも待たされない。close-on-exec は標準ライブラリが付ける。
fn open_file(path: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("通常のファイルではない"));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_be_paths() {
        let longest = "a".repeat(MAX_NAME);
        for name in ["alpine", "python3.13", "0", "a_b-c.", &longest] {
            assert!(is_name(name), "{name:?}");
        }
        let too_long = "a".repeat(MAX_NAME + 1);
        for name in [
            "", ".", "..", "-a", "_a", "/", "a/b", "../a", "./a", "a b", "A", "é", "a\0", "a\n",
            "a\\b", &too_long,
        ] {
            assert!(!is_name(name), "{name:?}");
        }
    }
}
