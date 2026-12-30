//! ワーカーの実行ファイル。`.so` が起動する。中身は [`sandbox_worker::worker`]。

#[cfg(feature = "fuzzing")]
compile_error!("機能 fuzzing は、ファジングの入口を公開する。製品には入れない");

/// initramfs と起動引数は、ビルド時に埋め込む。カーネルと必ず同じ版になり、実行時に
/// ファイルを探したり開いたりしなくて済む。
#[cfg(kernel_linked)]
fn main() {
    sandbox_worker::worker::run(
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../kernel/out/cmdline"
        )),
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../kernel/out/initrd"
        )),
    )
}

#[cfg(not(kernel_linked))]
fn main() {
    eprintln!("カーネルなしでビルドされている。kernel/build.sh を実行してビルドし直す");
    std::process::exit(sandbox_proto::exit_status::SETUP);
}
