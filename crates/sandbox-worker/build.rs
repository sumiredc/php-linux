//! `kernel/out/libkernel.a` があればリンクする。なければ省く (軽量 CI の clippy のため)。
//! 古い物や CPU が違う物は、気付かずに使わないようエラーにする。
//! 環境変数 `SANDBOX_REQUIRE_KERNEL=1` のときは、ない場合もエラーにする。

use std::path::Path;
use std::process::Command;
use std::{env, fs};

fn main() {
    println!("cargo::rustc-check-cfg=cfg(kernel_linked)");
    println!("cargo::rerun-if-env-changed=SANDBOX_REQUIRE_KERNEL");

    let root = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    let kernel = root.join("kernel").canonicalize().unwrap();
    let out = kernel.join("out");
    watch(&kernel);

    if out.exists() {
        if let Err(message) = check_kernel(&kernel, &out) {
            println!("cargo::error={message}。kernel/build.sh を実行する");
            return;
        }
        println!("cargo::rustc-link-search=native={}", out.display());
        println!("cargo::rustc-link-lib=static:-bundle=kernel");
        println!("cargo::rustc-link-lib=m");
        println!("cargo::rustc-cfg=kernel_linked");
        // benches/kw_run.rs が、呼び出しの前後で時間を測る
        println!("cargo::rustc-link-arg-benches=-Wl,--wrap=w2c_kernel_kw_run");
    } else if env::var("SANDBOX_REQUIRE_KERNEL").is_ok_and(|v| v == "1") {
        println!("cargo::error=kernel/out がない。kernel/build.sh を実行する");
        return;
    }

    build_fixture(&kernel);
}

/// `kernel/build` は巨大なので見張らない。`kernel/out` はないときも指定し、できたら再実行させる。
/// (ないパスを指定すると毎回再実行されるが、このスクリプトは軽い)
fn watch(kernel: &Path) {
    println!("cargo::rerun-if-changed={}", kernel.join("out").display());
    for entry in fs::read_dir(kernel).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() != "build" {
            println!("cargo::rerun-if-changed={}", entry.path().display());
        }
    }
}

/// キーには、ビルドしたマシンの CPU も含まれる。
fn check_kernel(kernel: &Path, out: &Path) -> Result<(), String> {
    let target = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    if target != env::consts::ARCH {
        return Err(format!(
            "kernel/out は {} 用で、{target} 用のビルドには使えない",
            env::consts::ARCH
        ));
    }
    let output = Command::new(kernel.join("build.sh"))
        .arg("key")
        .output()
        .map_err(|e| format!("kernel/build.sh key を実行できない: {e}"))?;
    if !output.status.success() {
        return Err("kernel/build.sh key が失敗した".into());
    }
    let actual = fs::read_to_string(out.join("key")).unwrap_or_default();
    if actual.trim() != String::from_utf8_lossy(&output.stdout).trim() {
        return Err("kernel/out が古いか、別の CPU 用".into());
    }
    Ok(())
}

/// 結合テストが呼ぶ C。ワーカー本体には入らない。
fn build_fixture(kernel: &Path) {
    println!("cargo::rerun-if-changed=tests/fixture.c");
    cc::Build::new()
        .file("tests/fixture.c")
        .include(kernel.join("include"))
        .cargo_metadata(false)
        .opt_level(2)
        .std("gnu17")
        // kernel/compile.sh と同じ指定
        .flag("-fstack-clash-protection")
        .flag("--param=stack-clash-protection-guard-size=12")
        // Ubuntu の gcc は既定で有効にし、aarch64 ではリンクに ld.so の記号が必要になる。
        // カーネルを作る Debian の gcc に合わせて外す
        .flag("-fno-stack-protector")
        .compile("fixture");
    println!(
        "cargo::rustc-link-arg-tests={}/libfixture.a",
        env::var("OUT_DIR").unwrap()
    );
}
