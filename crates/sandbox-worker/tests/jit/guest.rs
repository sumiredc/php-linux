//! ゲストのプログラムを組み立て、その出力を比べる。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fmt, fs};

/// 始めの何周かは、結果を書き出す (`prelude.S` と同じ値)
pub const WRITTEN_ROUNDS: usize = 4;
const DATA_SIZE: usize = 8192;
const RECORD_SIZE: usize = 816;
const NAME_SIZE: usize = 16;

/// `tests/jit/` の `source` を、ゲストで動く実行ファイルにする。
///
/// 固定した版の rustc が持つアセンブラとリンカだけを使う。どのホストでも同じ物ができ、できた物を
/// リポジトリに置かずに済む。`definitions` は、ソースの前に置くアセンブリ。
pub fn build(name: &str, source: &str, definitions: &str) -> Vec<u8> {
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/jit");
    let output = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("jit-{name}"));
    let wrapper = output.with_extension("rs");
    let include = |file: &str| format!("include_str!({:?})", sources.join(file));
    let text = format!(
        "#![no_std]\n#![no_main]\n\
         #[panic_handler]\nfn panic(_: &core::panic::PanicInfo) -> ! {{ loop {{}} }}\n\
         core::arch::global_asm!({definitions:?}, {}, {}, {}, options(raw));\n",
        include("prelude.S"),
        include(source),
        include("epilogue.S"),
    );
    fs::write(&wrapper, text).unwrap();
    let result = Command::new("rustc")
        .args(["--edition=2024", "--target=aarch64-unknown-none"])
        .args(["-Cpanic=abort", "-Cstrip=symbols", "-o"])
        .args([&output, &wrapper])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{source} を組み立てられない。rustup target add aarch64-unknown-none が要る:\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    fs::read(output).unwrap()
}

/// 結果の違い
#[derive(Debug, PartialEq, Eq)]
pub struct Difference {
    /// 何周目か (1 から)
    pub round: usize,
    /// CHECK の名前と、レジスタかメモリの場所
    pub place: String,
    pub kwemu: String,
    pub jit: String,
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            round,
            place,
            kwemu,
            jit,
        } = self;
        write!(f, "{round} 周目の {place}: kwemu {kwemu}, JIT {jit}")
    }
}

/// 出力が正しい形であることを確かめて、違う所を全て返す。
pub fn compare(kwemu: &[u8], jit: &[u8]) -> Vec<Difference> {
    let round_size = kwemu.len() / WRITTEN_ROUNDS;
    let records = round_size.saturating_sub(DATA_SIZE);
    assert!(
        kwemu.len().is_multiple_of(WRITTEN_ROUNDS)
            && records > 0
            && records.is_multiple_of(RECORD_SIZE),
        "kwemu の出力の大きさが不正: {}",
        kwemu.len()
    );
    let mut differences = Vec::new();
    if kwemu.len() != jit.len() {
        differences.push(Difference {
            round: WRITTEN_ROUNDS,
            place: "出力の大きさ".into(),
            kwemu: kwemu.len().to_string(),
            jit: jit.len().to_string(),
        });
    }
    let hex = |bytes: &[u8]| {
        let digits: String = bytes.iter().rev().map(|b| format!("{b:02x}")).collect();
        format!("0x{digits}")
    };
    // 1 周の中の `range` を比べる
    let mut check = |round: usize, start: usize, len: usize, place: &dyn Fn() -> String| {
        let range = round * round_size + start..round * round_size + start + len;
        // 短い出力は、そこまでを比べる
        if let Some(actual) = jit.get(range.clone())
            && actual != &kwemu[range.clone()]
        {
            differences.push(Difference {
                round: round + 1,
                place: place(),
                kwemu: hex(&kwemu[range]),
                jit: hex(actual),
            });
        }
    };
    for round in 0..WRITTEN_ROUNDS {
        for record in (0..records).step_by(RECORD_SIZE) {
            let start = round * round_size + record;
            let name = kwemu[start..start + NAME_SIZE].trim_ascii_end();
            let name = String::from_utf8_lossy(name)
                .trim_end_matches('\0')
                .to_owned();
            check(round, record, NAME_SIZE, &|| format!("{name} の名前"));
            for (offset, len, register) in registers() {
                let place = || format!("{name} の {register}");
                check(round, record + NAME_SIZE + offset, len, &place);
            }
        }
        for offset in (0..DATA_SIZE).step_by(8) {
            check(round, records + offset, 8, &|| format!("data + {offset}"));
        }
    }
    differences
}

/// `prelude.S` の記録の並び。`kw_emu.h` の `struct kw_regs` と同じ
fn registers() -> impl Iterator<Item = (usize, usize, String)> {
    let general = (0..31).map(|i| (i * 8, 8, format!("x{i}")));
    let special = [
        (248, 8, "sp"),
        (256, 8, "pc"),
        (264, 4, "nzcv"),
        (268, 4, "fpcr"),
        (272, 8, "fpsr"),
    ];
    let special = special.map(|(offset, len, name)| (offset, len, name.to_owned()));
    let vector = (0..32).map(|i| (288 + i * 16, 16, format!("v{i}")));
    general.chain(special).chain(vector)
}
