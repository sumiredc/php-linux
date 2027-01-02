use super::*;

const CPUS: [Cpu; 2] = [Cpu::X86_64, Cpu::Aarch64];

/// 普段は少しだけ動かす。`VERIFY_ROUNDS` で増やす
fn rounds(light: usize) -> usize {
    let times = std::env::var("VERIFY_ROUNDS").map_or(1, |value| value.parse().unwrap());
    light * times
}

/// カバレッジを見ずに、変異だけで作る入力の列。時々、始めからやり直す
fn generated(cpu: Cpu, seed: u64) -> impl Iterator<Item = Vec<u8>> {
    let mut rng = Rng(seed);
    let mut data = vec![0; MAX_LEN];
    let mut size = 0;
    std::iter::repeat_with(move || {
        if rng.below(12) == 0 {
            size = 0;
        }
        let seed = rng.next() as u32;
        size = mutate(cpu, &mut data, size, MAX_LEN, seed, |_, size, _| size);
        data[..size].to_vec()
    })
}

/// 変換器の作った物は、そのまま通り、解釈器でも決まりを破らない。解釈器の誤りにも、ここで気づく
#[test]
fn translated_blocks_run_safely() {
    for cpu in CPUS {
        let mut rng = Rng(1);
        let inputs = std::iter::repeat_with(|| translated(cpu, &mut rng)).flatten();
        for input in inputs.take(rounds(300)) {
            let data = input.write().unwrap();
            assert_eq!(Input::read(&data), input);
            assert!(input.passes(cpu), "{input:x?}");
            let program = Program::new(cpu, &input.translation, input.first_slot.into());
            assert_eq!(program.finish(), input.translation);
            if let Err(reason) = judge(cpu, &input) {
                panic!("{cpu:?}: {reason}\n{input:x?}");
            }
        }
    }
}

/// 変異で作った物の、意味のある割合が検証器を通る
#[test]
fn many_changed_blocks_pass() {
    for cpu in CPUS {
        let count = rounds(600);
        let mut passed = 0;
        for data in generated(cpu, 2).take(count) {
            let input = Input::read(&data);
            if input.passes(cpu) {
                passed += 1;
                if let Err(reason) = judge(cpu, &input) {
                    panic!("{cpu:?}: {reason}\n{input:x?}");
                }
            }
        }
        println!("{cpu:?}: {count} 個のうち {passed} 個が通った");
        assert!(passed > count / 4 && passed < count * 95 / 100);
    }
}

/// 決まった形の命令を、正しいブロックのどこかに入れた物。通るかは、検証器が決める
fn with_one(cpu: Cpu, frame: &Input, rng: &mut Rng) -> Input {
    let mut program = Program::new(cpu, &frame.translation, frame.first_slot.into());
    let prepared = rng.below(4) != 0;
    // 始めの 2 つは、課金とその分岐
    let at = if prepared {
        2.min(program.len())
    } else {
        rng.below(program.len())
    };
    let bytes = match cpu {
        Cpu::X86_64 => x86_bytes(rng),
        Cpu::Aarch64 => a64_word(rng).to_le_bytes().to_vec(),
    };
    program.insert_code(at, bytes);
    if prepared {
        prepare(cpu, &mut program, at);
    }
    Input {
        translation: program.finish(),
        ..frame.clone()
    }
}

/// `at` の前に、0〜2 番のレジスタへ値を入れる命令を足す。決まった値のレジスタだけが読める
fn prepare(cpu: Cpu, program: &mut Program, at: usize) {
    let clears: &[&[u8]] = match cpu {
        // XOR と XORPS
        Cpu::X86_64 => &[
            &[0x31, 0xc0],
            &[0x31, 0xc9],
            &[0x31, 0xd2],
            &[0x0f, 0x57, 0xc0],
            &[0x0f, 0x57, 0xc9],
            &[0x0f, 0x57, 0xd2],
        ],
        // FMOV D0〜D2, XZR
        Cpu::Aarch64 => &[
            &[0xe0, 0x03, 0x67, 0x9e],
            &[0xe1, 0x03, 0x67, 0x9e],
            &[0xe2, 0x03, 0x67, 0x9e],
        ],
    };
    for bytes in clears {
        program.insert_code(at, bytes.to_vec());
    }
}

/// 接頭辞、命令の番号、ModRM を選んだ 1 命令。長さだけは iced-x86 に聞く
fn x86_bytes(rng: &mut Rng) -> Vec<u8> {
    let mut bytes = Vec::new();
    let opcode = rng.next() as u8;
    if rng.below(8) == 0 {
        // VEX
        let map = rng.pick(&[1, 2, 3]);
        let random = rng.next() as u8;
        let rest = rng.pick(&[0x79, 0x79, random]);
        bytes.extend([0xc4, rng.pick(&[0xe0, 0x40, 0xc0]) | map, rest, opcode]);
    } else {
        bytes.extend(rng.pick::<&[u8]>(&[&[], &[], &[0x66], &[0xf2], &[0xf3]]));
        let any = 0x40 | rng.below(16) as u8;
        bytes.extend(rng.pick(&[None, None, Some(0x48), Some(any)]));
        bytes.extend(rng.pick::<&[u8]>(&[&[], &[0x0f], &[0x0f], &[0x0f, 0x38], &[0x0f, 0x3a]]));
        bytes.push(opcode);
    }
    // 値を入れたレジスタだけの形か、任意
    let [reg, rm] = [(); 2].map(|()| rng.below(3) as u8);
    bytes.push(if rng.below(4) == 0 {
        rng.next() as u8
    } else {
        0xc0 | reg << 3 | rm
    });
    bytes.extend(rng.next().to_le_bytes().map(|byte| byte & 0x15));
    let mut decoder = iced_x86::Decoder::new(64, &bytes, iced_x86::DecoderOptions::NONE);
    let length = decoder.decode().len();
    bytes.truncate(length.max(1));
    bytes
}

/// 解釈器の表の行に合う語か、任意の語
fn a64_word(rng: &mut Rng) -> u32 {
    let random = rng.next() as u32;
    // 検証器が書くことを許すレジスタに寄せる
    let registers = random >> 5 & 3 | (random >> 7 & 3) << 5 | (random >> 9 & 3) << 16;
    let word = match rng.below(3) {
        // 値を入れた 0〜2 番
        0 => random & !(0x3ff | 0x1f << 16) | registers,
        _ => random & !0x1f | rng.pick(&[random & 7, 16, 17, 24, 27]),
    };
    match rng.below(8) {
        0 => return word,
        // 浮動小数点と SIMD。表の行にない物も試す
        1 | 2 => return word & !0x1f_0318 | 0x0e00_0000,
        _ => {}
    }
    let (value, mask) = a64::pattern(rng);
    word & !mask | value
}

/// 検証器の許す命令と、解釈器の知る命令が同じ。解釈器が知らない物を検証器が通せば失敗し、
/// 解釈器だけが知る物が残っても失敗する
#[test]
fn the_known_instructions_are_the_allowed_ones() {
    let mut all_unused = Vec::new();
    for cpu in CPUS {
        let mut rng = Rng(3);
        let mut used = std::collections::BTreeSet::new();
        let known = match cpu {
            Cpu::X86_64 => x86::known(),
            Cpu::Aarch64 => a64::known(),
        };
        let mut accepted = 0;
        for round in 0..rounds(3000) {
            // 珍しい命令まで全て出れば、それ以上は `VERIFY_ROUNDS` を増やしたときだけ試す
            if round >= rounds(300) && used == known {
                break;
            }
            let Some(frame) = translated(cpu, &mut rng) else {
                continue;
            };
            let mut inputs = vec![frame.clone()];
            // ほとんどが復号の所で断られ、すぐに終わる
            let count = if cpu == Cpu::X86_64 { 300 } else { 60 };
            inputs.extend((0..count).map(|_| with_one(cpu, &frame, &mut rng)));
            for input in inputs {
                if !input.passes(cpu) {
                    continue;
                }
                accepted += 1;
                let missing = input.missing.into();
                match Decoded::new(cpu, &input.translation, missing) {
                    Ok(decoded) => used.extend(decoded.names()),
                    Err(reason) => panic!("{cpu:?} {round}: {reason}\n{input:x?}"),
                }
            }
        }
        println!("{cpu:?}: {accepted} 個が通った");
        all_unused.extend(known.difference(&used).cloned());
    }
    assert!(all_unused.is_empty(), "検証器が許さない {all_unused:?}");
}

/// 解釈器の命令の意味は、実際の CPU と同じ。この CPU 用だけを比べる
#[test]
fn the_interpreter_agrees_with_the_processor() {
    #[cfg(target_arch = "x86_64")]
    let (cpu, mut checker) = (Cpu::X86_64, x86::native::Checker::new());
    #[cfg(target_arch = "aarch64")]
    let (cpu, mut checker) = (Cpu::Aarch64, a64::native::Checker::new());
    let mut rng = Rng(5);
    let mut compared = std::collections::BTreeMap::<String, usize>::new();
    // aarch64 は、別の CPU の模擬 (qemu) でも終わる数にする
    let frames = if cpu == Cpu::X86_64 { 500 } else { 30 };
    for _ in 0..rounds(frames) {
        let Some(frame) = translated(cpu, &mut rng) else {
            continue;
        };
        let mut inputs = vec![frame.clone()];
        inputs.extend((0..40).map(|_| with_one(cpu, &frame, &mut rng)));
        inputs.retain(|input| input.passes(cpu));
        for input in inputs {
            let code = &input.translation.code;
            match Decoded::new(cpu, &input.translation, input.missing.into()) {
                #[cfg(target_arch = "x86_64")]
                Ok(Decoded::X86(program)) => {
                    for name in checker.compare(&program, code) {
                        *compared.entry(name).or_default() += 1;
                    }
                }
                #[cfg(target_arch = "aarch64")]
                Ok(Decoded::A64(program)) => {
                    for name in checker.compare(&program, code) {
                        *compared.entry(name).or_default() += 1;
                    }
                }
                Ok(_) => unreachable!(),
                Err(reason) => panic!("{reason}\n{input:x?}"),
            }
        }
    }
    println!("比べた命令: {compared:?}");
    assert!(compared.len() > 40, "{compared:?}");
}

/// 値を入れた後に `length` バイトの空きがある、小さなブロックと、空きの位置
fn with_hole(cpu: Cpu, length: usize) -> (Input, usize) {
    // ADD X0, X0, #1
    let translation = translate(cpu, 0, 0x40_0000, &[0x9100_0400], false, 0).unwrap();
    let mut program = Program::new(cpu, &translation, 0);
    program.insert_code(2, vec![0xf1; length]);
    prepare(cpu, &mut program, 2);
    let translation = program.finish();
    let hole = vec![0xf1; length];
    let at = translation
        .code
        .windows(length)
        .position(|bytes| *bytes == hole);
    let input = Input {
        pc: 0x40_0000,
        translation,
        ..Input::default()
    };
    (input, at.unwrap())
}

/// レジスタの欄の他の、全ての形の命令について、検証器が通す物を解釈器が知っている
#[test]
#[ignore = "時間がかかる。検証器か解釈器の、許す命令を変えたときに動かす"]
fn every_allowed_form_is_known() {
    let mut accepted = 0;
    let mut tried = 0_u64;
    let mut check = |cpu, input: &Input| {
        tried += 1;
        if input.passes(cpu) {
            accepted += 1;
            if let Err(reason) = Decoded::new(cpu, &input.translation, 0) {
                panic!("{cpu:?}: {reason}");
            }
        }
    };
    let (mut input, at) = with_hole(Cpu::Aarch64, 4);
    // 値のある V レジスタ、状態の番地、汎用レジスタ、XZR
    for registers in [1 << 5, 25 << 5 | 16, 3 << 5 | 17, 31 << 5 | 31] {
        for form in 0..1 << 22 {
            let word: u32 = form << 10 | registers;
            input.translation.code[at..at + 4].copy_from_slice(&word.to_le_bytes());
            check(Cpu::Aarch64, &input);
        }
    }
    let mut holes: Vec<_> = (1..=15)
        .map(|length| with_hole(Cpu::X86_64, length))
        .collect();
    let maps: [&[u8]; 4] = [&[], &[0x0f], &[0x0f, 0x38], &[0x0f, 0x3a]];
    let prefixes: [&[u8]; 4] = [&[], &[0x66], &[0xf2], &[0xf3]];
    let mut starts: Vec<Vec<u8>> = Vec::new();
    for prefix in prefixes {
        for rex in [
            &[][..],
            &[0x40],
            &[0x41],
            &[0x44],
            &[0x48],
            &[0x49],
            &[0x4f],
        ] {
            starts.extend(maps.map(|map| [prefix, rex, map].concat()));
        }
    }
    for map in 1..4 {
        for rest in [0x79, 0x71, 0x69, 0xf9, 0xf1, 0xe9, 0x7d] {
            starts.push(vec![0xc4, 0xe0 | map, rest]);
        }
    }
    for start in starts {
        for form in 0..1 << 16 {
            let [opcode, modrm] = u16::to_be_bytes(form as u16);
            for last in [0, 4, 0x11] {
                let mut bytes = start.clone();
                bytes.extend([opcode, modrm, last, 0, 0, 0, 0, 0, 0, 0]);
                let options = iced_x86::DecoderOptions::NONE;
                let length = iced_x86::Decoder::new(64, &bytes, options).decode().len();
                // iced-x86 が命令とみなさない物も、検証器に渡す
                let (input, at) = &mut holes[length.clamp(1, 15) - 1];
                let length = length.clamp(1, 15).min(bytes.len());
                input.translation.code[*at..*at + length].copy_from_slice(&bytes[..length]);
                check(Cpu::X86_64, input);
            }
        }
    }
    println!("{tried} 個のうち {accepted} 個が通った");
}

/// [`every_allowed_form_is_known`] の届かない、照合した番地での読み書き。変換器の作った語の、番地とデータのレジスタだけを
/// 保って、他の全てを試す
#[test]
#[ignore = "時間がかかる。検証器か解釈器の、許す命令を変えたときに動かす"]
fn every_form_on_a_checked_address_is_known() {
    let cpu = Cpu::Aarch64;
    // LDR X1, [X0]、STR X1, [X0]、LD1 {V0.16B}, [X0]
    for guest in [0xf940_0001, 0xf900_0001, 0x4c40_7000] {
        let translation = translate(cpu, 0, 0x40_0000, &[guest], false, 0).unwrap();
        let mut input = Input {
            pc: 0x40_0000,
            translation,
            ..Input::default()
        };
        assert!(input.passes(cpu));
        let code = input.translation.code.clone();
        let mut accepted = 0;
        for (at, word) in (0..).step_by(4).zip(code.as_chunks::<4>().0) {
            let word = u32::from_le_bytes(*word);
            // 読み書きで、番地が状態の基準 (X25) でも SP でもない物
            let is_access = word >> 27 & 1 == 1 && word >> 25 & 1 == 0;
            if !is_access || [25, 31].contains(&(word >> 5 & 31)) {
                continue;
            }
            for form in 0..1 << 22 {
                let changed: u32 = form << 10 | word & 0x3ff;
                input.translation.code[at..at + 4].copy_from_slice(&changed.to_le_bytes());
                if input.passes(cpu) {
                    accepted += 1;
                    if let Err(reason) = Decoded::new(cpu, &input.translation, 0) {
                        panic!("{reason}");
                    }
                }
            }
            input.translation.code.copy_from_slice(&code);
        }
        println!("{guest:#010x}: {accepted} 個が通った");
        assert!(accepted > 0);
    }
}

/// タグの比較と、その結果の分岐の間に `word` を入れた、読み出しのブロック
fn between_check_and_branch(word: u32) -> Input {
    let cpu = Cpu::Aarch64;
    // LDR X1, [X0]
    let translation = translate(cpu, 0, 0x40_0000, &[0xf940_0001], false, 0).unwrap();
    // EOR Xd, <タグ>, <番地>, LSR #12
    let mut words = translation.code.as_chunks::<4>().0.iter();
    let compare = words.position(|word| u32::from_le_bytes(*word) & 0xffe0_fc00 == 0xca40_3000);
    let mut program = Program::new(cpu, &translation, 0);
    program.insert_code(compare.unwrap() + 1, word.to_le_bytes().to_vec());
    prepare(cpu, &mut program, 2);
    Input {
        pc: 0x40_0000,
        translation: program.finish(),
        ..Input::default()
    }
}

/// 比較の命令は、Rd の欄が照合の結果のレジスタの番号と同じ値でも、照合を無効にしない
#[test]
fn comparisons_keep_the_checked_page() {
    // FCCMPE D0, D1, #11, HI、FCMPE D0, D1、FCMPE D0, #0、CCMP X0, X1, #15, EQ
    for word in [0x1e61_841b, 0x1e61_2010, 0x1e60_2018, 0xfa41_000f] {
        let mut input = between_check_and_branch(word);
        assert!(input.passes(Cpu::Aarch64), "{word:#x}");
        for seed in 0..100 {
            input.seed = seed;
            if let Err(reason) = judge(Cpu::Aarch64, &input) {
                panic!("{word:#x}: {reason}");
            }
        }
    }
}

/// 照合の結果か、ページを書き換えた物は、検証器が断り、もし通しても解釈器が見つける
#[test]
fn overwriting_the_check_is_unsafe() {
    // MOVZ X27, #0、AND X27, XZR, XZR、MRS X27, NZCV、FMOV X17, D0、FMOV X27, D0、FCVTZS X27, D0、UMOV X27, V0.D[0]
    for word in [
        0xd280_001b,
        0x8a1f_03fb,
        0xd53b_421b,
        0x9e66_0011,
        0x9e66_001b,
        0x9e78_001b,
        0x4e08_3c1b,
    ] {
        let mut input = between_check_and_branch(word);
        assert!(!input.passes(Cpu::Aarch64), "{word:#x}");
        let is_found = |seed| {
            input.seed = seed;
            judge(Cpu::Aarch64, &input).is_err()
        };
        assert!((0..100).any(is_found), "{word:#x}");
    }
}
