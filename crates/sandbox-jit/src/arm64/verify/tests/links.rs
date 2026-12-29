//! 連結、[`Site`]、1 度に複数の出口を持つブロックの、崩した形。

use super::*;
use crate::state::link_index;

/// `words` の位置 `at` の、番号の MOVZ と MOVK を書き直す
fn renumber(edit: &mut Edit, at: usize, index: u32) {
    let words = super::super::super::asm::link_words(ARGUMENT, index);
    edit.words[at..at + 2].copy_from_slice(&words);
}

/// 前方と、別のページへの 2 つの連結
fn linked() -> (Edit, usize, usize) {
    // cbz x0, .+8192; b .+64
    let edit = Edit::of(&[0xb401_0000, BRANCH | 16], false);
    assert_eq!(edit.links(), 2);
    let [ahead, far] = [0, 1].map(|link| edit.translation.links[link].at / 4);
    assert_eq!(edit.translation.links[0].pc, PC + 68);
    (edit, ahead, far)
}

#[test]
fn links_use_only_the_slots_of_the_block() {
    let (base, ahead, far) = linked();
    let translation = base.finish();
    let within = |slots| verify(PC, &translation, false, slots).map_err(|refusal| refusal.reason);
    assert_eq!(within(0..2), Ok(()));
    assert_eq!(within(0..100), Ok(()));
    for slots in [0..0, 0..1, 1..2, 1..100, 2..100] {
        assert_eq!(within(slots.clone()), Err(Reason::LinkRef), "{slots:?}");
    }
    // 上位の半分も使う番号
    let mut last = base.clone();
    let slot = crate::code::LINKS as u32 - 1;
    renumber(&mut last, ahead, link_index(slot));
    renumber(&mut last, far, link_index(slot - 1));
    let result = verify(PC, &last.finish(), false, slot - 1..slot + 1);
    assert_eq!(result, Ok(()));

    let refused = |name, reason, change: &dyn Fn(&mut Edit)| base.refused(name, reason, change);
    refused(
        "番号が、番地と pc の間を指す",
        Reason::LinkRef,
        &|e| {
            renumber(e, ahead, link_index(0) + 1);
        },
    );
    refused("表の手前", Reason::LinkRef, &|e| {
        renumber(e, ahead, link_index(0) - 2);
    });
    refused("下位だけが正しい番号", Reason::LinkRef, &|e| {
        renumber(e, ahead, link_index(0) + (1 << 16));
    });
    refused("2 つが同じ番号", Reason::LinkRef, &|e| {
        renumber(e, ahead, link_index(1));
    });
    for wrong in [-8_i64, -4, -1, 1, 2, 4, 8, 1 << 40] {
        refused("番号を書き込む場所の嘘", Reason::LinkRef, &|e| {
            let at = &mut e.translation.links[0].at;
            *at = (*at as i64 + wrong) as usize;
        });
    }
    refused("同じ所に 2 つ", Reason::LinkRef, &|e| {
        e.translation.links.push(e.translation.links[0]);
    });
    refused(
        "連結だと言わない番号で飛ぶ",
        Reason::LinkRef,
        &|e| {
            e.translation.links.remove(0);
        },
    );
    refused("多すぎる", Reason::LinkRef, &|e| {
        e.translation.links = vec![e.translation.links[0]; 4];
    });
    for (name, words) in [
        ("別のレジスタ", [0xd280_0010, 0xf2a0_0010]),
        ("32 ビット", [0x5280_0011, 0x72a0_0011]),
        ("MOVN", [0x9280_0011, 0xf2a0_0011]),
        ("別の半分", [0xd280_0011, 0xf2c0_0011]),
        ("MOVZ が 2 つ", [0xd280_0011, 0xd2a0_0011]),
    ] {
        refused(name, Reason::LinkRef, &|e| {
            for (at, form) in (ahead..).zip(words) {
                e.words[at] = e.words[at] & 0xffff << 5 | form;
            }
        });
    }
}

#[test]
fn links_are_followed_in_one_way() {
    let (base, ahead, _) = linked();
    // 番号の 2 語、LDR X16, [X25, X17, LSL #3]、BR X16
    assert_eq!(base.words[ahead + 2..ahead + 4], [0xf871_7b30, 0xd61f_0200]);
    let refused = |name, reason, change: &dyn Fn(&mut Edit)| base.refused(name, reason, change);
    refused("RET で飛ぶ", Reason::IndirectBranch, &|e| {
        e.words[ahead + 3] = 0xd65f_0200;
    });
    refused("BLR で飛ぶ", Reason::IndirectBranch, &|e| {
        e.words[ahead + 3] = 0xd63f_0200;
    });
    refused("ゲストの値へ飛ぶ", Reason::IndirectBranch, &|e| {
        e.words[ahead + 3] = 0xd61f_0000;
    });
    refused("番号へ飛ぶ", Reason::IndirectBranch, &|e| {
        e.words[ahead + 3] = 0xd61f_0220;
    });
    for (name, reason, word) in [
        ("別の番号", Reason::Access, 0xf860_7b30_u32), // ldr x16, [x25, x0, lsl #3]
        ("8 倍しない", Reason::Access, 0xf871_6b30),   // ldr x16, [x25, x17]
        ("半分だけ", Reason::Access, 0xb871_7b30),     // ldr w16, [x25, x17, lsl #2]
        ("表に書く", Reason::Access, 0xf831_7b20),     // str x0, [x25, x17, lsl #3]
        ("ゲストへ読む", Reason::HostValue, 0xf871_7b20), // ldr x0, [x25, x17, lsl #3]
        ("番号を写す", Reason::HostValue, 0xaa11_03e0), // mov x0, x17
        ("番号に足す", Reason::HostValue, 0x9100_0a31), // add x17, x17, #2
        ("番号を消す", Reason::IndirectBranch, 0xf871_7b31), // ldr x17, [x25, x17, lsl #3]
    ] {
        refused(name, reason, &|e| e.words[ahead + 2] = word);
    }
    // 番号の 2 語目だけへ飛び込む
    refused("番号の途中へ", Reason::LinkRef, &|e| {
        let at = 2;
        assert_eq!(e.words[at] >> 24, 0xb4);
        e.put(at, if_zero(true, X0, at, ahead + 1));
    });
    // 番地を読んだ後に、もう片方の連結の番号にする
    refused(
        "番地と番号が合わない",
        Reason::IndirectBranch,
        &|e| {
            e.words[ahead + 3] = copy_word(ARGUMENT, X0);
            // 続きは、投機実行を止める 2 語
            let rest = [0xd61f_0200, SPECULATION_BARRIER[0], SPECULATION_BARRIER[1]];
            e.words.truncate(ahead + 4);
            e.words.extend(rest);
            let end = e.words.len();
            e.words.extend([encode(&address(end, 0)), BRANCH]);
            e.words.extend(SPECULATION_BARRIER);
            e.put(1, if_exhausted(1, end));
            e.put(2, if_zero(true, X0, 2, 3));
            e.translation.links.truncate(1);
            let budget = StubRef {
                at: 4 * (end + 1),
                stub: Stub::Budget,
            };
            e.translation.stubs = vec![budget];
        },
    );
}

fn copy_word(rd: Reg, rm: Reg) -> u32 {
    encode(&copy(rd, rm))
}

/// 前の番地と別のページへは、割り込みを確かめてから進む。
#[test]
fn far_links_check_the_interrupt() {
    let (base, _, far) = linked();
    // LDR X16, [割り込みのワードの番地]、LDR W16, [X16]、CBNZ W16
    let check = far - 1;
    assert_eq!(base.words[check] & 0xff00_001f, 0x3500_0010);
    base.refused("確かめない", Reason::Interrupt, |e| {
        e.words[check] = copy_word(X0, X0);
    });
    base.refused("逆の側で進む", Reason::Interrupt, |e| {
        e.words[check] &= !(1 << 24);
    });
    base.refused("ゲストの値で確かめる", Reason::Interrupt, |e| {
        e.words[check] &= !31;
    });
    // 命令数を戻す所から、番号の始めへ
    base.refused(
        "片方の道だけで確かめる",
        Reason::Interrupt,
        |e| {
            e.put(far - 4, if_zero(true, X0, far - 4, far));
        },
    );
    for (pc, reason) in [
        (PC - 4, Some(Reason::Interrupt)),
        (PC, Some(Reason::Interrupt)),
        (PC + 4096, Some(Reason::Interrupt)),
        (PC | 0xffff << 48, Some(Reason::Interrupt)),
        (PC + 4, None),
        (PC + 0xffc, None),
    ] {
        let mut edit = base.clone();
        edit.translation.links[0].pc = pc;
        let result = edit.check().map_err(|refusal| refusal.reason);
        assert_eq!(result.err(), reason, "{pc:#x}");
    }
}

/// ldr x24, [x2, #8]; str x3, [x4, #16]; add x1, x1, #1; ldr x3, [x5]; svc
fn accesses(metered: bool) -> Edit {
    let words = [0xf940_0458, 0xf900_0883, 0x9100_0421, 0xf940_00a3, SVC];
    Edit::of(&words, metered)
}

#[test]
fn sites_name_the_accesses() {
    for metered in [false, true] {
        let base = accesses(metered);
        let sites = &base.translation.sites;
        assert_eq!(sites.len(), if metered { 8 } else { 3 });
        let refused = |name, reason, change: &dyn Fn(&mut Edit)| base.refused(name, reason, change);
        let miss = base.stub(Stub::Miss) - 1;
        refused("site でない Miss", Reason::StubArgument, &|e| {
            e.put(miss, address(miss, 1));
        });
        refused("定数の Miss", Reason::StubArgument, &|e| {
            e.put(miss, constant(ARGUMENT, 4));
        });
        refused("ホストの値の Miss", Reason::StubArgument, &|e| {
            e.put(miss, load(ARGUMENT, state::COUNTER));
        });
        // 後ろの命令の Miss が、前の命令を指す。戻す数が、課金より多くなりうる
        let last = *base.stubs(Stub::Miss).last().unwrap() - 1;
        let first = sites.iter().find(|site| site.insn == 0).unwrap().at / 4;
        refused("前の命令を指す Miss", Reason::StubArgument, &|e| {
            e.put(last, address(last, first));
        });
        refused("終わりを越える命令", Reason::Site, &|e| {
            e.translation.sites[0].insn = e.translation.insns;
        });
        refused("順が逆", Reason::Site, &|e| {
            e.translation.sites.swap(0, 1)
        });
        refused("同じ所に 2 つ", Reason::Site, &|e| {
            e.translation.sites.insert(0, e.translation.sites[0]);
        });
        for at in [1, 2, usize::MAX, usize::MAX - 3] {
            refused("語でない所", Reason::Site, &|e| {
                e.translation.sites.last_mut().unwrap().at = at;
            });
        }
        // 後ろの命令だと言えば、その後の命令の番号と合わない
        let access = usize::from(metered);
        refused("命令の番号が違う", Reason::StubArgument, &|e| {
            e.translation.sites[access].insn = 2;
        });
        refused(
            "Miss を Unlinked に変える",
            Reason::StubArgument,
            &|e| {
                let stubs = e.translation.stubs.iter_mut();
                stubs
                    .filter(|reference| reference.stub == Stub::Miss)
                    .for_each(|reference| reference.stub = Stub::Unlinked);
            },
        );
        refused("Miss を Budget に変える", Reason::BudgetExit, &|e| {
            let stubs = e.translation.stubs.iter_mut();
            stubs
                .filter(|reference| reference.stub == Stub::Miss)
                .for_each(|reference| reference.stub = Stub::Budget);
        });
        // Step も同じ決まり
        let mut step = base.clone();
        for reference in &mut step.translation.stubs {
            if reference.stub == Stub::Miss {
                reference.stub = Stub::Step;
            }
        }
        assert_eq!(step.check(), Ok(()));
    }
}

/// 払い戻した後に Miss で戻る物も、合計で課金より多くは戻さない。
#[test]
fn a_miss_after_a_refund_does_not_name_a_skipped_instruction() {
    // cbz x0, .+12; ldr x1, [x2]; nop; ldr x1, [x2]; svc
    let base = Edit::of(&[0xb400_0060, 0xf940_0041, NOP, 0xf940_0041, SVC], false);
    let insns: Vec<_> = base
        .translation
        .sites
        .iter()
        .map(|site| site.insn)
        .collect();
    assert_eq!(insns, [1, 3]);
    // 2 つ目の読み込みの site を、飛ばした命令の物だと言う
    base.refused("飛ばした命令の site", Reason::StubArgument, |e| {
        e.translation.sites[1].insn = 1;
    });
}

/// 払い戻した後の site を前の命令の物だと言って、戻せる数を増やすことはできない。
#[test]
fn a_site_does_not_go_back() {
    // cbz x0, .+12; nop; nop; mov x0, x0; ldr x1, [x2]; svc
    let words = [0xb400_0060, NOP, NOP, 0xaa00_03e0, 0xf940_0041, SVC];
    let base = Edit::of(&words, false);
    let moved = base.find(2, words[3]);
    base.refused("前の命令の site を足す", Reason::Site, |e| {
        let sites = &mut e.translation.sites;
        assert_eq!((sites.len(), sites[0].insn), (1, 4));
        sites[0].insn = 1;
        let at = 4 * moved;
        sites.insert(0, Site { at, insn: 1 });
    });
}

/// ブロックは、1 ページの中の、揃った番地から始まる。
#[test]
fn blocks_stay_in_their_page() {
    let good = Edit::of(&[NOP, NOP, SVC], false).finish();
    let reason = |pc| {
        let result = verify(pc, &good, false, 0..0);
        result.map_err(|refusal| refusal.reason)
    };
    for pc in [PC + 1, PC + 2, PC + 0xff8, PC + 0xffc] {
        assert_eq!(reason(pc), Err(Reason::Shape), "{pc:#x}");
    }
    // 形は合うが、SVC の次の pc が違う
    assert_eq!(reason(PC + 0xff4), Err(Reason::StubArgument));
    let end = translate(PC + 0xff4, &decoded(&[NOP, NOP, SVC]), false);
    assert_eq!(verify(PC + 0xff4, &end, false, 0..0), Ok(()));
}

/// 2 つの道で違う物は、どちらの道の値としても使えない。
#[test]
fn joined_paths_keep_only_what_they_share() {
    // SVC の理由。片方の道だけが正しい
    let base = Edit::of(&[NOP, SVC], false);
    let reasons = |[first, second]: [u64; 2]| {
        let skip = Insn::CompareBranch {
            sf: true,
            nonzero: true,
            rt: X0,
            offset: 8,
        };
        let mut edit = base.with(&[constant(REASON, first), skip, constant(REASON, second)]);
        let last = edit.find(5, encode(&constant(REASON, ExitReason::Syscall as u64)));
        edit.put(last, copy(X0, X0));
        edit.check().map_err(|refusal| refusal.reason)
    };
    let right = ExitReason::Syscall as u64;
    assert_eq!(reasons([right, right]), Ok(()));
    for wrong in [[right, right + 1], [right + 1, right]] {
        assert_eq!(reasons(wrong), Err(Reason::StubArgument), "{wrong:?}");
    }
    // mov x0, x0; ldr x1, [x2]; svc。2 つ目の課金を飛ばす道を作る
    let base = Edit::of(&[0xaa00_03e0, 0xf940_0041, SVC], true);
    assert_eq!((base.words[3], base.words[4] >> 24), (base.words[0], 0xb7));
    base.refused(
        "課金していない命令の Miss",
        Reason::StubArgument,
        |e| {
            e.put(2, if_zero(true, X0, 2, 5));
        },
    );
}
