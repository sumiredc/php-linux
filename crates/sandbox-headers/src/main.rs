//! `sandbox-ffi` の `include/` を、その `src/lib.rs` から生成する。
//!
//! `cargo run -p sandbox-headers` で書き換える。コミットした物が古くないかは、テストで確かめる。
//! `sandbox-ffi` と分けるのは、`.so` のビルドとカーネル CI で cbindgen をコンパイルしないため。

use std::fs;
use std::path::Path;

use cbindgen::{Builder, Config, DocumentationStyle, Language, Style};

const FFI_CRATE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../sandbox-ffi");

fn main() {
    for (name, header) in headers() {
        fs::write(path(name), header).unwrap();
    }
}

fn path(name: &str) -> std::path::PathBuf {
    Path::new(FFI_CRATE).join("include").join(name)
}

fn headers() -> [(&'static str, String); 2] {
    [
        ("php_linux_sandbox.h", c_header()),
        ("php_linux_sandbox.ffi.h", ffi_header()),
    ]
}

fn generate(config: Config) -> String {
    let bindings = Builder::new()
        .with_config(Config {
            language: Language::C,
            style: Style::Type,
            documentation_style: DocumentationStyle::C99,
            usize_is_size_t: true,
            no_includes: true,
            ..config
        })
        .with_src(Path::new(FFI_CRATE).join("src/lib.rs"))
        .generate()
        .unwrap();
    let mut header = Vec::new();
    bindings.write(&mut header);
    String::from_utf8(header).unwrap()
}

fn c_header() -> String {
    let notice = "// SPDX-License-Identifier: MIT\n// sandbox-headers が生成した。直接編集しない";
    generate(Config {
        header: Some(notice.into()),
        include_guard: Some("PHP_LINUX_SANDBOX_H".into()),
        sys_includes: vec!["stddef.h".into(), "stdint.h".into()],
        cpp_compat: true,
        ..Config::default()
    })
}

/// PHP の `FFI::load` と preload で使うヘッダー。
///
/// PHP は、先頭の `FFI_SCOPE` と `FFI_LIB` を除き、プリプロセッサの指令を読めない。この 2 つより前には、
/// コメントも置けない。
fn ffi_header() -> String {
    let mut config = Config {
        documentation: false,
        ..Config::default()
    };
    config.export.exclude = vec!["SANDBOX_ABI_VERSION".into()];
    let body = generate(config);

    // PHP は、戻り値の const char* を最初の NUL までの文字列に変えてしまい、バイト列を失う。
    // const を外すと、ポインタのまま受け取れる
    let from = "const char *sandbox_result_";
    assert_eq!(body.matches(from).count(), 3, "{body}");
    let body = body.replace(from, "char *sandbox_result_");
    assert!(!body.contains('#'), "{body}");
    format!(
        "#define FFI_SCOPE \"PHP_LINUX_SANDBOX\"\n#define FFI_LIB \"@FFI_LIB@\"\n\n{}\n",
        body.trim()
    )
}

#[test]
fn committed_headers_are_current() {
    for (name, expected) in headers() {
        let actual = fs::read_to_string(path(name)).unwrap_or_default();
        assert!(
            actual == expected,
            "{name} が古い。cargo run -p sandbox-headers で更新する"
        );
    }
}
