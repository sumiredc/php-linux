use super::*;

const NOP: u32 = 0xd503_201f;
/// MRS X1, ID_AA64ISAR0_EL1。変換しない
const UNTRANSLATED: u32 = 0xd538_0601;
const PC: u64 = 0x40_0000;

/// アトミックと CRC32 も変換するホストか。aarch64 では、まだ kwemu に任せる
const TRANSLATES_EXTENSIONS: bool = cfg!(target_arch = "x86_64");

const ALL: Features = Features::from_bits(u64::MAX);

fn registers() -> [u64; 32] {
    std::array::from_fn(|number| 0x1000 * number as u64)
}

fn count(words: &[u32], extent: Extent) -> u64 {
    let stretch = stretch(PC, words, ALL, extent, &registers(), |_| false);
    assert!(!stretch.changes_code);
    stretch.count
}

/// kwemu に任せるのは、変換できない命令だけ。
#[test]
fn stretches_end_where_translated_code_can_run() {
    use Extent::{Cold, One, Untranslated};
    const CBZ: u32 = 0xb400_0040;
    const B: u32 = 0x1400_0001;
    assert_eq!(count(&[UNTRANSLATED, UNTRANSLATED, NOP], Untranslated), 2);
    assert_eq!(count(&[UNTRANSLATED, UNTRANSLATED, NOP], Cold), 3);
    assert_eq!(count(&[UNTRANSLATED, UNTRANSLATED, NOP], One), 1);
    assert_eq!(count(&[UNTRANSLATED, CBZ, UNTRANSLATED], Untranslated), 1);
    assert_eq!(count(&[UNTRANSLATED, CBZ, UNTRANSLATED], Cold), 2);
    assert_eq!(count(&[NOP, B, UNTRANSLATED], Cold), 2);
    // 行き先の分からない分岐の後には、別のコードがあるかもしれない
    for branch in [0xd61f_0020, 0xd63f_0020, 0xd65f_03c0] {
        assert_eq!(count(&[UNTRANSLATED, branch, UNTRANSLATED], Cold), 2);
    }
    assert_eq!(count(&[NOP], Untranslated), 1);
    assert_eq!(count(&[UNTRANSLATED; 64], Untranslated), 64);
}

/// 書く範囲を求める。求めた番地は、手で計算した物。
#[test]
fn stores_are_located() {
    let at = |address, bytes| {
        Some(Target {
            address,
            bytes,
            write: true,
        })
    };
    for (word, expected) in [
        (0xf900_0441, at(0x2008, 8)),    // str x1, [x2, #8]
        (0xf81f_8c41, at(0x1ff8, 8)),    // str x1, [x2, #-8]!
        (0xa9bf_7bfd, at(0x1_eff0, 16)), // stp x29, x30, [sp, #-16]!
        (0xf823_7841, at(0x1_a000, 8)),  // str x1, [x2, x3, lsl #3]
        (0xad00_0440, at(0x2000, 32)),   // stp q0, q1, [x2]
        (0xd50b_7422, at(0x2000, 64)),   // dc zva, x2
        (0xc89f_fc41, at(0x2000, 8)),    // stlr x1, [x2]
        (0x8805_7c41, at(0x2000, 4)),    // stxr w5, w1, [x2]
        (0x0805_7c41, at(0x2000, 1)),    // stxrb w5, w1, [x2]
        (0xc825_7c41, at(0x2000, 16)),   // stxp w5, x1, xzr, [x2]
        (0x8825_fc41, at(0x2000, 8)),    // stlxp w5, w1, wzr, [x2]
        (0xc805_7fe1, at(0x1_f000, 8)),  // stxr w5, x1, [sp]
        (0x4c00_2040, at(0x2000, 64)),   // st1 {v0.16b-v3.16b}, [x2]
        (0x4c9f_7040, at(0x2000, 16)),   // st1 {v0.16b}, [x2], #16
        (0x4c00_8040, at(0x2000, 32)),   // st2 {v0.16b, v1.16b}, [x2]
        (0x0c83_4040, at(0x2000, 24)),   // st3 {v0.8b-v2.8b}, [x2], x3
        (0x0d00_0040, at(0x2000, 1)),    // st1 {v0.b}[0], [x2]
        (0x4dbf_a7e0, at(0x1_f000, 32)), // st4 {v0.d-v3.d}[1], [sp], #32
        (0x4c40_2040, None),             // ld1 {v0.16b-v3.16b}, [x2]
        (0x4ddf_c840, None),             // ld1r {v0.4s}, [x2], #4
        (0xb823_0041, at(0x2000, 4)),    // ldadd w3, w1, [x2]
        (0x7823_7041, at(0x2000, 2)),    // lduminh w3, w1, [x2]
        (0xf823_8041, at(0x2000, 8)),    // swp x3, x1, [x2]
        (0xc8a3_7c41, at(0x2000, 8)),    // cas x3, x1, [x2]
        (0x08e3_fc41, at(0x2000, 1)),    // casalb w3, w1, [x2]
        (0x4824_7c40, at(0x2000, 16)),   // casp x4, x5, x0, x1, [x2]
        (0x0824_7c40, at(0x2000, 8)),    // casp w4, w5, w0, w1, [x2]
        (0xf940_0441, None),             // ldr x1, [x2, #8]
        (0x885f_7c41, None),             // ldxr w1, [x2]
        (0x4e08_1d60, None),             // mov v0.d[0], x11
        (UNTRANSLATED, None),
        (NOP, None),
    ] {
        for reaches in [false, true] {
            let mut seen = None;
            let stretch = stretch(PC, &[word], ALL, Extent::One, &registers(), |target| {
                seen = Some(target);
                reaches
            });
            assert_eq!(seen, expected, "{word:#x}");
            assert_eq!(stretch.count, 1);
            let changes = reaches && expected.is_some();
            assert_eq!(stretch.changes_code, changes, "{word:#x}");
        }
    }
}

/// 有効でない拡張の命令は解読しない。kwemu が違法な命令にするが、書くとしても届く範囲を見ておく。
#[test]
fn disabled_atomics_are_still_located() {
    // ldadd w3, w1, [x2]; swp x3, x1, [x2]; cas x3, x1, [x2]; casp x4, x5, x0, x1, [x2]
    for word in [0xb823_0041, 0xf823_8041, 0xc8a3_7c41, 0x4824_7c40] {
        assert_eq!(translatable(word, Features::NONE), None);
        assert_eq!(
            translatable(word, Features::LSE).is_some(),
            TRANSLATES_EXTENSIONS
        );
        let mut seen = None;
        let words = [word, NOP];
        let stretch = stretch(
            PC,
            &words,
            Features::NONE,
            Extent::Untranslated,
            &registers(),
            |target| {
                seen = Some(target);
                false
            },
        );
        assert_eq!(stretch.count, 1);
        let expected = Target {
            address: 0x2000,
            bytes: 64,
            write: true,
        };
        assert_eq!(seen, Some(expected), "{word:#x}");
    }
    const CRC32X: u32 = 0x9ac3_4c41; // crc32x w1, w2, x3
    assert_eq!(translatable(CRC32X, Features::LSE), None);
    assert_eq!(
        translatable(CRC32X, Features::CRC32).is_some(),
        TRANSLATES_EXTENSIONS
    );
}

/// 番地の分からない書き込みと、カーネルの書いたコードを見せる命令は、コードを変えると見なす。
#[test]
fn unknown_effects_change_code() {
    for word in [
        0xd50b_7522, // ic ivau, x2
        0xd50b_753f, // ic ivau, xzr
        0x1903_0040, // stlurb w0, [x2, #48]
        0x1904_0440, // cpyfp [x0]!, [x4]!, x2!
        0xd920_0841, // stg x1, [x2]
    ] {
        let words = [UNTRANSLATED, word, UNTRANSLATED, UNTRANSLATED];
        let stretch = stretch(PC, &words, ALL, Extent::Untranslated, &registers(), |_| {
            false
        });
        // 続きの命令は、もう違うかもしれない
        let expected = Stretch {
            count: 2,
            changes_code: true,
        };
        assert_eq!(stretch, expected, "{word:#x}");
    }
}

/// 途中の命令が番地を変えるなら、その書き込みは、次に任せる。
#[test]
fn stores_wait_for_their_addresses() {
    const STORE: u32 = 0xf900_0041; // str x1, [x2]
    const PUSH: u32 = 0xf81f_0fe1; // str x1, [sp, #-16]!
    for (first, store, count) in [
        (0x9100_4042, STORE, 1),       // add x2, x2, #16
        (0x9100_4041, STORE, 2),       // add x1, x2, #16
        (0xf840_8443, STORE, 1),       // ldr x3, [x2], #8
        (0xf940_0043, STORE, 2),       // ldr x3, [x2]
        (0xf940_0062, STORE, 1),       // ldr x2, [x3]
        (0xa940_0861, STORE, 1),       // ldp x1, x2, [x3]
        (0xa940_0861, 0xf823_7841, 1), // 番地の 2 つのレジスタの、1 つ目
        (0x9100_4063, 0xf823_7841, 1), // 2 つ目
        (0x9100_43ff, PUSH, 1),        // add sp, sp, #16
        (0x9100_43e3, PUSH, 2),        // add x3, sp, #16
        (0xf100_407f, PUSH, 2),        // cmp x3, #16
        (PUSH, PUSH, 1),
        (0x4824_7c40, 0xf900_00a1, 1), // casp x4, x5 の後の str x1, [x5]
        (0x4e08_3c02, STORE, 1),       // mov x2, v0.d[0]
        (0xd538_0602, STORE, 1),       // mrs x2, id_aa64isar0_el1
        (NOP, STORE, 2),
        // add x2, x2, #16 の後の、stxr、cas、st1、ldadd、ldxr
        (0x9100_4042, 0x8805_7c41, 1),
        (0x9100_4042, 0xc8a3_7c41, 1),
        (0x9100_4042, 0x4c00_2040, 1),
        (0x9100_4042, 0xb823_0041, 1),
        // 書き戻しは、範囲を変える。書き戻しのない物と、レジスタの増分は変えない
        (0x4c9f_7040, STORE, 1), // st1 {v0.16b}, [x2], #16
        (0x4cc3_7040, STORE, 1), // ld1 {v0.16b}, [x2], x3
        (0x0ddf_0040, STORE, 1), // ld1 {v0.b}[0], [x2], #1
        (0x4cc2_7060, STORE, 2), // ld1 {v0.16b}, [x3], x2
        (0x4c40_7042, STORE, 2), // ld1 {v2.16b}, [x2]
        (0x9100_4042, 0x885f_7c41, 2),
    ] {
        let mut stores = 0;
        let stretch = stretch(PC, &[first, store], ALL, Extent::Cold, &registers(), |_| {
            stores += 1;
            false
        });
        assert_eq!(stretch.count, count, "{first:#x} {store:#x}");
        assert!(stores <= count);
    }
    // 任せた書き込みがコードに届けば、そこで終わる
    let stretch = stretch(
        PC,
        &[NOP, STORE, NOP, NOP],
        ALL,
        Extent::Cold,
        &registers(),
        |_| true,
    );
    assert_eq!((stretch.count, stretch.changes_code), (2, true));
}
