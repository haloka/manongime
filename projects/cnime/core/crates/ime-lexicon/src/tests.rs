use super::*;

#[test]
fn pending_frontier_preserves_reserved_families_and_equal_score_order() {
    let mut seed = 43_u64;
    for limit in [1, 2, 8, 32, 64, 128] {
        let mut states = Vec::new();
        for i in 0..350 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let length = 1 + (seed >> 32) as usize % 5;
            let ids = (0..length)
                .map(|j| ((i / (j + 2)) % 8) as u64)
                .collect::<Vec<_>>();
            states.push(BeamState {
                score: (seed % 13) as f32,
                terms: ids.iter().map(|id| Arc::from(format!("字{id}"))).collect(),
                term_pinyin: (0..length)
                    .map(|j| Arc::from(if (i + j) % 3 == 0 { "jia yi" } else { "jia" }))
                    .collect(),
                ids,
                covered_syllables: i % 5,
                trusted_covered_syllables: i % 3,
            });
        }
        let mut expected = states.clone();
        retain_diverse_beam_states(&mut expected, limit);
        let actual = select_pending_beam_states(
            states.into_iter().map(PendingBeamState::Ready).collect(),
            limit,
        );
        let snapshot = |state: &BeamState| {
            (
                state.score.to_bits(),
                state.ids.clone(),
                state.terms.clone(),
                state.term_pinyin.clone(),
                state.covered_syllables,
                state.trusted_covered_syllables,
            )
        };
        assert_eq!(
            actual.iter().map(snapshot).collect::<Vec<_>>(),
            expected.iter().map(snapshot).collect::<Vec<_>>()
        );
    }
    assert_ne!(
        beam_boundary_key(["jia", "yi"].into_iter()),
        beam_boundary_key(["jia yi"].into_iter())
    );
    assert_ne!(
        beam_boundary_key(["jia", ""].into_iter()),
        beam_boundary_key(["jia"].into_iter())
    );
    let wide = vec!["jia"; 65];
    assert!(matches!(
        beam_boundary_key(wide.into_iter()),
        BeamBoundaryKey::Wide(_)
    ));
}

#[test]
fn exact_boundary_recovery_uses_its_own_edges_and_rejects_unknown_readings() {
    let entries = [
        ("被", "bei", 1000.0),
        ("开出", "kai chu", 500.0),
        ("账单", "zhang dan", 100.0),
    ]
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    });
    let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
    let terms = ["被", "开出", "账单"].map(str::to_owned);
    let readings = ["bei", "kai chu", "zhang dan"].map(str::to_owned);
    let actual = lexicon
        .compose_exact_path(&terms, &readings)
        .unwrap()
        .unwrap();
    let decoded = lexicon.decode("beikaichuzhangdan", 64, 64).unwrap();
    let expected = decoded.iter().find(|c| c.terms == terms).unwrap();
    assert!((actual.weight - expected.score).abs() < 0.0001);
    assert_eq!(
        actual.stable_id,
        stable_candidate_id("被开出账单", "bei kai chu zhang dan")
    );
    assert_eq!(actual.lexical_coverage.covered_syllables, 4);
    assert_eq!(actual.lexical_coverage.total_syllables, 5);
    assert!(
        lexicon
            .compose_exact_path(&["未知".into()], &["wei zhi".into()])
            .unwrap()
            .is_none()
    );
    assert!(
        lexicon
            .compose_exact_path(
                &terms,
                &["bei".into(), "kai chu".into(), "zhang tan".into()]
            )
            .unwrap()
            .is_none()
    );
}

#[test]
fn exact_boundary_recovery_preserves_ambiguous_syllable_cost() {
    let entries = [("先", "xian"), ("西", "xi"), ("安", "an")].map(|(term, pinyin)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight: 1000.0,
    });
    let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
    let actual = lexicon
        .compose_exact_path(&["西".into(), "安".into()], &["xi".into(), "an".into()])
        .unwrap()
        .unwrap();
    let decoded = lexicon.decode("xian", 64, 64).unwrap();
    let expected = decoded.iter().find(|c| c.text == "西安").unwrap();
    assert!((actual.weight - expected.score).abs() < 0.0001);
}

#[test]
fn completion_beam_keeps_a_frequency_reference_and_shared_frontiers_preserve_scores() {
    struct Association;
    impl WordTransitionModel for Association {
        fn bonus(&self, _: &str, _: &str) -> f32 {
            0.0
        }
        fn supports_completion(&self) -> bool {
            true
        }
        fn completion_bonus(&self, _: &str, next: &str) -> f32 {
            if matches!(next, "乙银" | "乙吟") {
                2.0
            } else {
                0.0
            }
        }
    }
    let entries = [
        ("甲法", "jia fa", 1000.0),
        ("乙音", "yi yin", 1000.0),
        ("乙银", "yi yin", 990.0),
        ("乙吟", "yi yin", 980.0),
        ("乙影", "yi ying", 970.0),
    ]
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    });
    let mut lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
    lexicon.set_word_transition_model(Arc::new(Association));
    let paths = ["jia fa yi yin", "jia fa yi ying"]
        .map(|p| p.split_whitespace().map(str::to_owned).collect::<Vec<_>>());
    let mut decoder = IncrementalDecoder::default();
    let scored = decoder
        .decode_paths_scored(&lexicon, &paths[..1], 2, 2, false, true)
        .unwrap();
    assert!(scored.iter().all(|c| c.text != "甲法乙音"));
    let protected = decoder
        .decode_completion_paths(&lexicon, &paths[..1], 2, 2)
        .unwrap();
    assert_eq!(protected.len(), 2);
    assert!(protected.iter().any(|c| c.text == "甲法乙音"));
    for mode in [true, false, true] {
        let combined = decoder
            .decode_paths_scored(&lexicon, &paths, 8, 8, false, mode)
            .unwrap();
        for path in &paths {
            let independent = IncrementalDecoder::default()
                .decode_paths_scored(&lexicon, std::slice::from_ref(path), 8, 8, false, mode)
                .unwrap();
            for expected in independent {
                let actual = combined
                    .iter()
                    .find(|c| same_decode_path(c, &expected))
                    .unwrap();
                assert_eq!(
                    actual.score, expected.score,
                    "frontier reuse must preserve every path score"
                );
            }
        }
    }
}

#[test]
fn completion_language_is_independent_of_trust_and_preserves_compatible_tail_words() {
    struct CompletionModel;
    impl WordTransitionModel for CompletionModel {
        fn bonus(&self, _: &str, _: &str) -> f32 {
            panic!("ordinary transition path must stay disabled");
        }
        fn minimum_input_bytes(&self) -> usize {
            usize::MAX
        }
        fn supports_completion(&self) -> bool {
            true
        }
        fn completion_bonus(&self, previous: &str, next: &str) -> f32 {
            if previous == "示例词" && next == "拼音" {
                2.0
            } else {
                0.0
            }
        }
    }
    let source = [
        ("示例词", "shi li ci", 121505.0),
        ("聘用", "pin yong", 172420.0),
        ("拼音", "pin yin", 108230.0),
        ("品", "pin", 1000000.0),
        ("拼", "pin", 300000.0),
        ("一", "yi", 20000000.0),
        ("分析", "fen xi", 1000.0),
        ("分享", "fen xiang", 100000000.0),
        ("不", "bu", 10000000.0),
        ("不一", "bu yi", 1000.0),
        ("不应", "bu ying", 1000000000.0),
    ]
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    });
    let mut lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let legacy = IncrementalDecoder::default()
        .resolve(&lexicon, "shilicipinyi", 64, 32)
        .unwrap()
        .unwrap();
    assert!(!legacy.candidates.iter().any(|c| c.term == "示例词拼音"));
    lexicon.set_word_transition_model(Arc::new(CompletionModel));
    let mut decoder = IncrementalDecoder::default();
    for raw in [
        "shilicipiny",
        "shilicipinyi",
        "shilicipinyin",
        "shilicipinyi",
        "shilicipiny",
    ] {
        let result = decoder.resolve(&lexicon, raw, 64, 32).unwrap().unwrap();
        assert!(
            result
                .candidates
                .iter()
                .chain(decoder.compatible_tail_predictions())
                .any(|c| c.term == "示例词拼音"),
            "{raw}: {result:?}"
        );
        assert_eq!(result.consumed_input_bytes, raw.len());
        assert_eq!(result.correction_count, 0);
        if raw == "shilicipinyin" {
            assert_eq!(result.kind, CandidateResolutionKind::Decoded);
            let fresh = lexicon.decode("shi li ci pin yin", 64, 32).unwrap();
            assert_eq!(
                result.candidates[0].weight, fresh[0].score,
                "prediction score must not leak into exact cache"
            );
        } else if raw.ends_with("pinyi") {
            assert_eq!(result.kind, CandidateResolutionKind::Decoded);
            assert!(
                result
                    .candidates
                    .iter()
                    .all(|c| c.pinyin.replace(' ', "") == raw)
            );
            assert!(
                decoder
                    .cached_best_segmentation_candidates()
                    .iter()
                    .all(|c| c.pinyin.replace(' ', "") == raw)
            );
            assert!(
                decoder
                    .compatible_tail_predictions()
                    .iter()
                    .any(|c| c.term == "示例词拼音")
            );
        } else {
            assert_eq!(result.kind, CandidateResolutionKind::Completion);
        }
    }
    let protected = decoder
        .resolve(&lexicon, "shilicifenxi", 64, 32)
        .unwrap()
        .unwrap();
    assert_eq!(
        protected.candidates[0].term, "示例词分析",
        "a complete trusted final word remains intentional input"
    );
    let extended = decoder
        .resolve(&lexicon, "shilicifenxiang", 64, 32)
        .unwrap()
        .unwrap();
    assert_eq!(extended.candidates[0].term, "示例词分享");
    assert!(
        decoder.compatible_tail_predictions().is_empty(),
        "the previous input's predictions must be cleared"
    );
    let protected = decoder
        .resolve(&lexicon, "shilicibuyi", 64, 32)
        .unwrap()
        .unwrap();
    assert_eq!(
        protected.candidates[0].term, "示例词不一",
        "an intact same-surface tail must not be lost behind its fragmented representation"
    );
}
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

fn entries() -> Vec<SourceEntry> {
    [
        ("先进", "xian jin", 300.0),
        ("现金", "xian jin", 200.0),
        ("现今", "xian jin", 100.0),
        ("西安", "xi an", 500.0),
        ("你", "ni", 100.0),
        ("好", "hao", 100.0),
        ("你好", "ni hao", 500.0),
        ("使", "shi", 100.0),
        ("用", "yong", 100.0),
        ("模型", "mo xing", 120.0),
        ("使用", "shi yong", 500.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect()
}

fn lexicon() -> Lexicon {
    Lexicon::from_bytes(encode(&entries()).unwrap()).unwrap()
}

#[test]
fn incremental_cache_is_rebuilt_when_sentence_scoring_becomes_active() {
    struct ScopedModel;
    impl WordTransitionModel for ScopedModel {
        fn minimum_input_bytes(&self) -> usize {
            22
        }
        fn bonus(&self, previous: &str, next: &str) -> f32 {
            if previous == "早上" && next == "一起" {
                1.0
            } else {
                0.0
            }
        }
    }
    let source = [
        ("早上", "zao shang", 1000.0),
        ("一起", "yi qi", 1000.0),
        ("去", "qu", 1000.0),
        ("上学", "shang xue", 1000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let mut lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    lexicon.set_word_transition_model(Arc::new(ScopedModel));
    let raw = "zaoshangyiqiqushangxue";
    let mut incremental = IncrementalDecoder::default();
    for end in 1..=raw.len() {
        let actual = incremental.resolve(&lexicon, &raw[..end], 8, 32).unwrap();
        let expected = IncrementalDecoder::default()
            .resolve(&lexicon, &raw[..end], 8, 32)
            .unwrap();
        assert_eq!(actual, expected, "scoring-cache mismatch at byte {end}");
    }
}

#[test]
fn simile_closure_competes_before_beam_pruning_and_does_not_change_plain_answers() {
    let source = [
        ("就像", "jiu xiang", 1000.0),
        ("老虎", "lao hu", 1000.0),
        ("回答", "hui da", 1000.0),
        ("似的", "shi de", 1000.0),
        ("是的", "shi de", 1200.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    assert_eq!(
        lexicon.decode("jiuxianglaohushide", 8, 32).unwrap()[0].text,
        "就像老虎似的"
    );
    assert_eq!(
        lexicon.decode("huidashide", 8, 32).unwrap()[0].text,
        "回答是的"
    );
    assert_eq!(
        simile_frame_bonus::<String>(&["肖像".into(), "老虎".into(), "似的".into()]),
        0.0
    );
    let mut decoder = IncrementalDecoder::default();
    let raw = "jiuxianglaohushide";
    for end in 1..=raw.len() {
        let result = decoder.resolve(&lexicon, &raw[..end], 8, 32).unwrap();
        if end == raw.len() {
            assert_eq!(result.unwrap().candidates[0].term, "就像老虎似的");
        }
    }
}

#[test]
fn trusted_relations_cross_a_modifier_without_forcing_one_homophone_everywhere() {
    let source = [
        ("收到", "shou dao", 500000.0),
        ("受到", "shou dao", 50000.0),
        ("特别的", "te bie de", 1000.0),
        ("影响", "ying xiang", 1000.0),
        ("礼物", "li wu", 1000.0),
        ("受到影响", "shou dao ying xiang", 85.0),
        ("收到礼物", "shou dao li wu", 85.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    assert_eq!(
        lexicon.decode("shoudaotebiedeyingxiang", 8, 32).unwrap()[0].text,
        "受到特别的影响"
    );
    assert_eq!(
        lexicon.decode("shoudaotebiedeliwu", 8, 32).unwrap()[0].text,
        "收到特别的礼物"
    );
    assert_eq!(lexicon.query("shoudao", 8).unwrap()[0].term, "收到");
}

#[test]
fn composition_transition_model_is_bounded_and_cannot_invent_candidates() {
    struct TableModel;
    impl WordTransitionModel for TableModel {
        fn bonus(&self, previous: &str, next: &str) -> f32 {
            if previous == "茶水" && next == "喝" {
                100.0
            } else {
                0.0
            }
        }
    }
    let source = [
        ("茶水", "cha shui", 1000.0),
        ("喝", "he", 1000.0),
        ("和", "he", 10000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let mut lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let plain = lexicon.decode("chashuihe", 8, 32).unwrap();
    assert_eq!(plain[0].text, "茶水和");
    let before = plain.iter().find(|c| c.text == "茶水喝").unwrap().score;
    lexicon.set_word_transition_model(Arc::new(TableModel));
    let scored = lexicon.decode("chashuihe", 8, 32).unwrap();
    assert_eq!(scored[0].text, "茶水喝");
    assert!((scored[0].score - before - 3.0).abs() < 0.001);
    assert!(
        scored
            .iter()
            .all(|c| matches!(c.text.as_str(), "茶水喝" | "茶水和"))
    );
}

#[test]
fn repeated_progressive_frame_recalls_dictionary_supported_verbs_without_a_phrase_entry() {
    let source = [
        ("刊", "kan", 1_000_000.0),
        ("砍", "kan", 900_000.0),
        ("看", "kan", 100_000.0),
        ("这", "zhe", 1_000_000.0),
        ("着", "zhe", 1_000_000.0),
        ("砍没砍", "kan mei kan", 100.0),
        ("看没看", "kan mei kan", 1_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let resolution = decoder
        .resolve_with_policy(
            &lexicon,
            "kanzhekanzhe",
            16,
            DEFAULT_BEAM_WIDTH,
            TolerancePolicy::disabled(),
        )
        .unwrap()
        .expect("repeated progressive resolution");

    assert_eq!(resolution.candidates[0].term, "看着看着");
    assert!(
        resolution
            .candidates
            .iter()
            .any(|candidate| candidate.term == "砍着砍着")
    );
}

#[test]
fn weighted_missing_letter_fast_path_recalls_a_strong_composed_query() {
    let source = [
        ("后勤部", "hou qin bu", 100_000.0),
        ("后勤", "hou qin", 80_000.0),
        ("的", "de", 100_000.0),
        ("好", "hao", 200_000.0),
        ("勤", "qin", 100_000.0),
        ("部", "bu", 100_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let resolution = decoder
        .resolve_with_policy(
            &lexicon,
            "hoqinbude",
            16,
            DEFAULT_BEAM_WIDTH,
            TolerancePolicy::joint_v1(),
        )
        .unwrap()
        .expect("weighted missing-letter query");

    assert_eq!(resolution.candidates[0].term, "后勤部的");
    assert_eq!(resolution.correction_count, 1);
    assert_eq!(resolution.correction_cost, 110);
    let correction = resolution.correction.expect("missing-letter metadata");
    assert_eq!(correction.kind, CorrectionKind::MissingLetter);
    assert_eq!(correction.typed, "ho");
    assert_eq!(correction.corrected_syllable, "hou");
}

#[test]
fn sparse_exact_pool_appends_bounded_ephemeral_word_combinations() {
    let source = [
        ("一文句吗", "yi wen ju ma", 500.0),
        ("疑问", "yi wen", 400.0),
        ("句", "ju", 300.0),
        ("吗", "ma", 300.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();
    let resolution = decoder
        .resolve_with_policy(
            &lexicon,
            "yiwenjuma",
            16,
            DEFAULT_BEAM_WIDTH,
            TolerancePolicy::joint_v1(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(resolution.candidates[0].term, "一文句吗");
    assert!(
        resolution
            .candidates
            .iter()
            .take(5)
            .any(|candidate| candidate.term == "疑问句吗")
    );
}

#[test]
fn saturated_exact_pool_keeps_composed_alternatives_in_cached_recall() {
    let mut source = [
        "分支时",
        "分治时",
        "分枝时",
        "分指时",
        "分之时",
        "奋志时",
        "粉质时",
        "坟址时",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, term)| SourceEntry {
        term: term.into(),
        pinyin: "fen zhi shi".into(),
        weight: 10_000.0 - index as f32,
    })
    .collect::<Vec<_>>();
    source.extend([
        SourceEntry {
            term: "分支".into(),
            pinyin: "fen zhi".into(),
            weight: 20_000.0,
        },
        SourceEntry {
            term: "是".into(),
            pinyin: "shi".into(),
            weight: 30_000.0,
        },
    ]);
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();
    let resolution = decoder
        .resolve_with_policy(
            &lexicon,
            "fenzhishi",
            8,
            DEFAULT_BEAM_WIDTH,
            TolerancePolicy::disabled(),
        )
        .unwrap()
        .unwrap();

    assert_eq!(resolution.candidates.len(), 8);
    assert!(
        !resolution
            .candidates
            .iter()
            .any(|candidate| candidate.term == "分支是")
    );
    assert!(
        decoder
            .cached_recall_candidates(16)
            .iter()
            .any(|candidate| candidate.term == "分支是")
    );
}

#[test]
fn same_surface_exact_term_retains_productive_suffix_boundaries() {
    let source = [
        ("方向的", "fang xiang de", 100.0),
        ("方向", "fang xiang", 20_000.0),
        ("的", "de", 30_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();
    let resolution = decoder
        .resolve_with_policy(
            &lexicon,
            "fangxiangde",
            8,
            DEFAULT_BEAM_WIDTH,
            TolerancePolicy::disabled(),
        )
        .unwrap()
        .unwrap();
    let direct = resolution
        .candidates
        .iter()
        .find(|candidate| candidate.term == "方向的")
        .unwrap();
    assert_eq!(direct.score_kind, CandidateScoreKind::LexiconFrequency);
    assert_eq!(direct.weight, 100.0);
    assert_eq!(
        lexicon.query("fangxiangde", 8).unwrap()[0].terms,
        ["方向的"]
    );
    assert!(
        decoder
            .cached_recall_candidates(8)
            .iter()
            .any(|candidate| { candidate.term == "方向的" && candidate.terms == ["方向的"] })
    );
    let candidate = decoder
        .cached_recall_candidates(8)
        .into_iter()
        .find(|candidate| candidate.term == "方向的" && candidate.terms.len() == 2)
        .unwrap();

    assert_eq!(candidate.terms, ["方向", "的"]);
    assert_eq!(candidate.term_pinyin, ["fang xiang", "de"]);
}

#[test]
fn cached_recall_pool_widens_without_changing_product_top_k() {
    let source = [
        ("你", "ni", 100.0),
        ("尼", "ni", 90.0),
        ("拟", "ni", 80.0),
        ("泥", "ni", 70.0),
        ("好", "hao", 100.0),
        ("号", "hao", 90.0),
        ("浩", "hao", 80.0),
        ("豪", "hao", 70.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();
    let resolution = decoder
        .resolve_with_policy(
            &lexicon,
            "nihao",
            2,
            DEFAULT_BEAM_WIDTH,
            TolerancePolicy::disabled(),
        )
        .unwrap()
        .unwrap();

    assert_eq!(resolution.candidates.len(), 2);
    let recall = decoder.cached_recall_candidates(16);
    assert!(recall.len() > resolution.candidates.len());
    assert_eq!(recall[0].term, resolution.candidates[0].term);
}

#[test]
fn completion_search_preserves_full_beam_frontiers_and_cold_decode_results() {
    let entries = [
        ("你", "ni"),
        ("尼", "ni"),
        ("好", "hao"),
        ("号", "hao"),
        ("吗", "ma"),
    ]
    .into_iter()
    .map(|(term, pinyin)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight: 100.0,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
    let prefix = vec![vec!["ni".into(), "hao".into()]];
    let complete = vec![vec!["ni".into(), "hao".into(), "ma".into()]];
    let mut decoder = IncrementalDecoder::default();
    decoder
        .decode_paths(&lexicon, &prefix, 16, 32, true)
        .unwrap();
    let prefix_frontier = Arc::clone(&decoder.cache_groups[0].caches[0].states[1]);
    decoder
        .decode_paths(&lexicon, &complete, 8, 8, false)
        .unwrap();
    let warm = decoder
        .decode_paths(&lexicon, &complete, 16, 32, true)
        .unwrap();
    let cold = IncrementalDecoder::default()
        .decode_paths(&lexicon, &complete, 16, 32, true)
        .unwrap();
    assert_eq!(warm, cold);
    assert!(Arc::ptr_eq(
        &prefix_frontier,
        &decoder.cache_groups.last().unwrap().caches[0].states[1]
    ));
    for width in 1..=8 {
        decoder
            .decode_paths(&lexicon, &complete, 8, width, false)
            .unwrap();
    }
    assert!(decoder.cache_groups.len() <= 4);
}

#[test]
fn shared_frontiers_keep_trusted_and_recall_coverage_distinct() {
    let entries = [
        ("你们", "ni men", LexiconLayerRole::RecallOnly),
        ("好", "hao", LexiconLayerRole::Trusted),
        ("吗", "ma", LexiconLayerRole::Trusted),
    ]
    .into_iter()
    .map(|(term, pinyin, role)| LayeredSourceEntry {
        entry: SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight: 100.0,
        },
        role,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode_layered(&entries).unwrap()).unwrap();
    let prefix = vec![vec!["ni".into(), "men".into(), "hao".into()]];
    let full = vec![vec!["ni".into(), "men".into(), "hao".into(), "ma".into()]];
    let mut warm = IncrementalDecoder::default();
    let broad = warm.decode_paths(&lexicon, &prefix, 16, 32, true).unwrap();
    assert_eq!(broad[0].lexical_coverage.covered_syllables, 2);
    let frontier = Arc::clone(&warm.cache_groups[0].caches[0].states[2]);
    let strict = warm.decode_paths(&lexicon, &full, 16, 32, false).unwrap();
    let cold = IncrementalDecoder::default()
        .decode_paths(&lexicon, &full, 16, 32, false)
        .unwrap();
    assert_eq!(strict, cold);
    assert_eq!(strict[0].lexical_coverage.covered_syllables, 0);
    assert!(Arc::ptr_eq(
        &frontier,
        &warm.cache_groups.last().unwrap().caches[0].states[2]
    ));
}

#[test]
fn exact_function_word_prefix_does_not_open_global_pinyin_correction() {
    let mut result = DecodeResult {
        text: "这散列和".into(),
        score: 10.0,
        candidate_ids: vec![1, 2, 3],
        terms: vec!["这".into(), "散列".into(), "和".into()],
        term_pinyin: vec!["zhe".into(), "san lie".into(), "he".into()],
        pinyin: "zhe san lie he".into(),
        lexical_coverage: DecodedLexicalCoverage {
            covered_syllables: 2,
            total_syllables: 4,
        },
        trusted_lexical_coverage: DecodedLexicalCoverage {
            covered_syllables: 0,
            total_syllables: 4,
        },
    };
    assert!(exact_path_has_structural_support(&result));
    result.terms = vec!["者".into(), "散列".into(), "喝".into()];
    assert!(!exact_path_has_structural_support(&result));
    result.lexical_coverage.covered_syllables = 0;
    result.terms = vec!["这".into(), "也是".into(), "的".into()];
    assert!(!exact_path_has_structural_support(&result));
}

#[test]
fn exact_phrase_recall_does_not_mix_an_unrelated_ambiguous_segmentation() {
    let source = [
        ("接下来", "jie xia lai", 10_000.0),
        ("截下来", "jie xia lai", 1_000.0),
        ("接", "jie", 900.0),
        ("解", "jie", 800.0),
        ("下", "xia", 800.0),
        ("来", "lai", 800.0),
        ("饥", "ji", 700.0),
        ("饿", "e", 700.0),
        ("洗", "xi", 700.0),
        ("啊", "a", 700.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();
    let resolution = decoder
        .resolve_with_policy(
            &lexicon,
            "jiexialai",
            16,
            DEFAULT_BEAM_WIDTH,
            TolerancePolicy::joint_v1(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(resolution.candidates[0].term, "接下来");
    assert!(
        resolution
            .candidates
            .iter()
            .all(|candidate| candidate.pinyin == "jie xia lai"),
        "ephemeral combinations must stay on the exact lexical segmentation"
    );

    let singles = lexicon
        .query_leading_single_characters("jiexialai", 2)
        .unwrap();
    assert_eq!(
        singles
            .iter()
            .map(|candidate| candidate.candidate.term.as_str())
            .collect::<Vec<_>>(),
        ["接", "解"]
    );
    assert!(
        singles
            .iter()
            .all(|candidate| candidate.consumed_input_bytes == "jie".len())
    );
}

#[test]
fn decoded_lexical_coverage_separates_real_boundaries_from_word_salad() {
    let source = [
        ("你", "ni", 100.0),
        ("这", "zhe", 100.0),
        ("你这", "ni zhe", 500.0),
        ("些", "xie", 100.0),
        ("洗", "xi", 100.0),
        ("饿", "e", 100.0),
        ("后续", "hou xu", 500.0),
        ("按", "an", 100.0),
        ("候选", "hou xuan", 500.0),
        ("训练", "xun lian", 500.0),
        ("吗", "ma", 100.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();

    assert_eq!(
        lexicon
            .decoded_lexical_coverage("你这洗饿", "ni zhe xi e")
            .unwrap(),
        DecodedLexicalCoverage {
            covered_syllables: 2,
            total_syllables: 4,
        }
    );
    assert_eq!(
        lexicon
            .decoded_lexical_coverage("你这些", "ni zhe xie")
            .unwrap(),
        DecodedLexicalCoverage {
            covered_syllables: 2,
            total_syllables: 3,
        }
    );
    assert_eq!(
        lexicon
            .decoded_lexical_coverage("这候选", "zhe hou xuan")
            .unwrap(),
        DecodedLexicalCoverage {
            covered_syllables: 2,
            total_syllables: 3,
        }
    );
    assert_eq!(
        lexicon
            .decoded_lexical_coverage("训练吗", "xun lian ma")
            .unwrap(),
        DecodedLexicalCoverage {
            covered_syllables: 2,
            total_syllables: 3,
        }
    );
}

#[test]
fn zero_edit_decode_uses_recall_only_words_as_boundary_evidence() {
    let entries = [
        ("那就", "na jiu", 100_000.0, LexiconLayerRole::Trusted),
        ("选一", "xuan yi", 6_000.0, LexiconLayerRole::RecallOnly),
        ("悬疑", "xuan yi", 7_000.0, LexiconLayerRole::RecallOnly),
        ("那", "na", 1_000.0, LexiconLayerRole::Trusted),
        ("就", "jiu", 1_000.0, LexiconLayerRole::Trusted),
        ("选", "xuan", 1_000.0, LexiconLayerRole::Trusted),
        ("一", "yi", 1_000.0, LexiconLayerRole::Trusted),
    ]
    .into_iter()
    .map(|(term, pinyin, weight, role)| LayeredSourceEntry {
        entry: SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        },
        role,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode_layered(&entries).unwrap()).unwrap();

    assert_eq!(
        lexicon
            .decoded_lexical_coverage("那就选一", "na jiu xuan yi")
            .unwrap(),
        DecodedLexicalCoverage {
            covered_syllables: 4,
            total_syllables: 4,
        }
    );

    let mut decoder = IncrementalDecoder::default();
    let resolution = decoder
        .resolve(&lexicon, "najiuxuanyi", 16, DEFAULT_BEAM_WIDTH)
        .unwrap()
        .unwrap();
    let exact_boundary = resolution
        .candidates
        .iter()
        .find(|candidate| {
            candidate.term == "那就选一"
                && candidate.term_pinyin == ["na jiu".to_owned(), "xuan yi".to_owned()]
        })
        .expect("recall-only exact word should remain as a decoded boundary");
    assert_eq!(
        exact_boundary.lexical_coverage,
        DecodedLexicalCoverage {
            covered_syllables: 4,
            total_syllables: 4,
        }
    );
}

#[test]
fn beam_retains_two_semantic_competitors_per_boundary_family() {
    let state = |text: &str, score: f32, term_pinyin: &[&str]| BeamState {
        score,
        ids: vec![stable_candidate_id(text, &term_pinyin.join(" "))],
        terms: vec![Arc::from(text)],
        term_pinyin: term_pinyin.iter().map(|value| Arc::from(*value)).collect(),
        covered_syllables: 4,
        trusted_covered_syllables: 4,
    };
    let mut states = vec![
        state("a1", 100.0, &["na jiu", "xuan yi"]),
        state("b1", 99.0, &["na", "jiu xuan yi"]),
        state("b2", 98.0, &["na", "jiu xuan yi"]),
        state("c1", 97.0, &["na jiu xuan", "yi"]),
        state("c2", 96.0, &["na jiu xuan", "yi"]),
        state("d1", 95.0, &["na", "jiu", "xuan yi"]),
        state("d2", 94.0, &["na", "jiu", "xuan yi"]),
        state("b3", 93.0, &["na", "jiu xuan yi"]),
        state("a2", 50.0, &["na jiu", "xuan yi"]),
    ];

    retain_diverse_beam_states(&mut states, 8);
    assert_eq!(states.len(), 8);
    assert!(
        states
            .iter()
            .any(|candidate| candidate.terms == [Arc::from("a2")]),
        "the second semantic candidate for a retained boundary must survive global score pressure"
    );
    assert!(
        !states
            .iter()
            .any(|candidate| candidate.terms == [Arc::from("b3")])
    );
}

#[test]
fn long_decode_reserves_pairwise_exact_reading_alternates() {
    let source = [
        ("有", "you", 1_000_000.0),
        ("又", "you", 200_000.0),
        ("那", "na", 1_000_000.0),
        ("哪", "na", 100_000.0),
        ("拿", "na", 90_000.0),
        ("机制", "ji zhi", 500_000.0),
        ("极致", "ji zhi", 64_000.0),
        ("几只", "ji zhi", 55_000.0),
        ("机智", "ji zhi", 44_000.0),
        ("极值", "ji zhi", 15_000.0),
        ("寄至", "ji zhi", 14_000.0),
        ("基质", "ji zhi", 13_500.0),
        ("几支", "ji zhi", 12_000.0),
        ("队伍", "dui wu", 500_000.0),
        ("对物", "dui wu", 6_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();
    let resolution = decoder
        .resolve_with_policy(
            &lexicon,
            "younajizhiduiwu",
            MAX_TOP_K,
            DEFAULT_BEAM_WIDTH,
            TolerancePolicy::joint_v1(),
        )
        .unwrap()
        .unwrap();
    let target = resolution
        .candidates
        .iter()
        .find(|candidate| candidate.term == "有哪几支队伍")
        .expect("two adjacent non-primary lexical choices should remain in Recall@64");
    assert_eq!(target.terms, ["有", "哪", "几支", "队伍"]);
    assert!(decoder.is_pairwise_alternate_candidate(target.stable_id));
}

#[test]
fn surface_retention_keeps_score_winner_and_best_lexical_representation() {
    let result =
        |score: f32, covered_syllables: usize, terms: &[&str], readings: &[&str]| DecodeResult {
            text: "那就选一".to_owned(),
            pinyin: "na jiu xuan yi".to_owned(),
            score,
            candidate_ids: terms
                .iter()
                .zip(readings)
                .map(|(term, reading)| stable_candidate_id(term, reading))
                .collect(),
            terms: terms.iter().map(|term| (*term).to_owned()).collect(),
            term_pinyin: readings
                .iter()
                .map(|reading| (*reading).to_owned())
                .collect(),
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables,
                total_syllables: 4,
            },
            trusted_lexical_coverage: DecodedLexicalCoverage {
                covered_syllables,
                total_syllables: 4,
            },
        };
    let mut results = vec![
        result(15.4, 2, &["那就", "选", "一"], &["na jiu", "xuan", "yi"]),
        result(
            14.8,
            0,
            &["那", "就", "选", "一"],
            &["na", "jiu", "xuan", "yi"],
        ),
        result(13.7, 4, &["那就", "选一"], &["na jiu", "xuan yi"]),
    ];

    retain_diverse_decode_results(&mut results, 2);
    assert_eq!(results.len(), 2);
    assert!(results.iter().any(|candidate| candidate.score == 15.4));
    assert!(results.iter().any(|candidate| {
        candidate.term_pinyin == ["na jiu", "xuan yi"]
            && candidate.lexical_coverage.covered_syllables == 4
    }));
}

#[test]
fn complete_raw_decode_resists_weak_or_multi_edit_competition() {
    let candidate = |term: &str, pinyin: &str, weight: f32| Candidate {
        stable_id: stable_candidate_id(term, pinyin),
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
        score_kind: CandidateScoreKind::DecoderLogScore,
        source_role: LexiconLayerRole::Trusted,
        lexical_coverage: whole_lexical_coverage(pinyin),
        terms: vec![term.into()],
        term_pinyin: vec![pinyin.into()],
    };
    let exact = CandidateResolution {
        consumed_input_bytes: 9,
        candidates: vec![candidate("训练吗", "xun lian ma", 13.139)],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let weak_corrected = CandidateResolution {
        consumed_input_bytes: 9,
        candidates: vec![candidate("心里按吗", "xin li an ma", 16.296)],
        kind: CandidateResolutionKind::Decoded,
        correction: Some(PinyinCorrection {
            kind: CorrectionKind::KeyboardNeighbor,
            input_start: 0,
            input_end: 3,
            typed: "xun".into(),
            corrected_syllable: "xin".into(),
            cost: 100,
        }),
        correction_cost: 100,
        correction_count: 1,
    };
    assert!(!corrected_beats_exact(&weak_corrected, &exact));

    let weak_exact_corrected = CandidateResolution {
        candidates: vec![candidate("心里暗骂", "xin li an ma", 5_744.0)],
        kind: CandidateResolutionKind::Exact,
        ..weak_corrected.clone()
    };
    assert!(!corrected_beats_exact(&weak_exact_corrected, &exact));

    let fragmented = CandidateResolution {
        consumed_input_bytes: 7,
        candidates: vec![candidate("为如那", "wei ru na", 11.191_73)],
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    };
    let strong_transposition = CandidateResolution {
        consumed_input_bytes: 7,
        candidates: vec![candidate("微软", "wei ruan", 454_185.0)],
        kind: CandidateResolutionKind::Exact,
        correction: Some(PinyinCorrection {
            kind: CorrectionKind::TransposedLetters,
            input_start: 3,
            input_end: 7,
            typed: "runa".into(),
            corrected_syllable: "ruan".into(),
            cost: 100,
        }),
        correction_cost: 100,
        correction_count: 1,
    };
    assert!(corrected_beats_exact(&strong_transposition, &fragmented));

    let multi_edit_exact = CandidateResolution {
        candidates: vec![candidate("逼着学", "bi zhe xue", 100.0)],
        kind: CandidateResolutionKind::Exact,
        correction_count: 2,
        correction_cost: 200,
        ..weak_corrected
    };
    assert!(!corrected_beats_exact(&multi_edit_exact, &exact));
}

fn temporary_file() -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "ime-lexicon-{}-{}.bin",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

#[test]
fn round_trips_v5_and_queries_ambiguous_reading() {
    let lexicon = lexicon();
    assert_eq!(lexicon.format_version(), FORMAT_VERSION);
    assert_eq!(FORMAT_VERSION, 5);
    assert_eq!(lexicon.entry_count(), entries().len());
    assert_eq!(
        lexicon
            .query("xianjin", 3)
            .unwrap()
            .into_iter()
            .map(|candidate| candidate.term)
            .collect::<Vec<_>>(),
        vec!["先进", "现金", "现今"]
    );
}

#[test]
fn exact_queries_retain_layer_roles_for_product_qualification() {
    let source = [
        LayeredSourceEntry {
            entry: SourceEntry {
                term: "胜利".to_owned(),
                pinyin: "sheng li".to_owned(),
                weight: 100.0,
            },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry {
                term: "生梨".to_owned(),
                pinyin: "sheng li".to_owned(),
                weight: 10.0,
            },
            role: LexiconLayerRole::RecallOnly,
        },
    ];
    let lexicon = Lexicon::from_bytes(encode_layered(&source).unwrap()).unwrap();
    let candidates = lexicon.query("sheng li", 2).unwrap();
    assert_eq!(candidates[0].source_role, LexiconLayerRole::Trusted);
    assert_eq!(candidates[1].source_role, LexiconLayerRole::RecallOnly);
}

#[test]
fn recall_only_duplicate_weights_never_override_trusted_dictionary_weights() {
    let source = [
        ("凭啥", 3_820.0, LexiconLayerRole::Trusted),
        ("凭啥", 7_126.0, LexiconLayerRole::RecallOnly),
        ("平沙", 2.0, LexiconLayerRole::Trusted),
        ("平沙", 7_513.0, LexiconLayerRole::RecallOnly),
    ]
    .map(|(term, weight, role)| LayeredSourceEntry {
        entry: SourceEntry {
            term: term.to_owned(),
            pinyin: "ping sha".to_owned(),
            weight,
        },
        role,
    });
    let lexicon = Lexicon::from_bytes(encode_layered(&source).unwrap()).unwrap();

    let candidates = lexicon.query("pingsha", 2).unwrap();
    assert_eq!(candidates[0].term, "凭啥");
    assert!((candidates[0].weight - 3_820.0).abs() < 1.0);
    assert_eq!(candidates[1].term, "平沙");
    assert_eq!(candidates[1].weight, 2.0);
    assert!(
        candidates
            .iter()
            .all(|candidate| candidate.source_role == LexiconLayerRole::Trusted)
    );
}

#[test]
fn compact_v5_roundtrips_queries_decoding_roles_and_rejects_corruption() {
    let layered = ["胜理", "声力"]
        .into_iter()
        .zip([
            (10.0, LexiconLayerRole::RecallOnly),
            (2.0, LexiconLayerRole::Trusted),
        ])
        .map(|(term, (weight, role))| LayeredSourceEntry {
            entry: SourceEntry {
                term: term.to_owned(),
                pinyin: "sheng li".to_owned(),
                weight,
            },
            role,
        })
        .collect::<Vec<_>>();
    for v5_bytes in [encode_v5(&entries()).unwrap(), encode_layered_v5(&layered).unwrap()] {
        let v5 = Lexicon::from_bytes(v5_bytes.clone()).unwrap();
        assert_eq!(v5.format_version(), COMPACT_V5_FORMAT_VERSION);
        let cands = v5.query("shengli", 8).unwrap_or_default();
        if !cands.is_empty() {
            assert_eq!(cands[0].source_role, LexiconLayerRole::RecallOnly);
            assert_eq!(cands[1].source_role, LexiconLayerRole::Trusted);
        }
        let mut tampered = v5_bytes;
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(Lexicon::from_bytes(tampered).is_err());
    }
}

#[test]
fn lexicon_and_lm_open_from_a_byte_range_inside_a_larger_file() {
    use crate::hybrid_lm::{HybridLanguageModel, HybridLmBuildInput, encode_hybrid_lm};
    use std::io::Write;

    let lex_bytes = encode(&[
        SourceEntry { term: "码".into(), pinyin: "ma".into(), weight: 50.0 },
        SourceEntry { term: "码农".into(), pinyin: "ma nong".into(), weight: 100.0 },
        SourceEntry { term: "马农".into(), pinyin: "ma nong".into(), weight: 10.0 },
    ])
    .unwrap();
    let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
        words: vec![("<unk>".into(), 1e-6, 0.9), ("<s>".into(), 1e-4, 0.9), ("码农".into(), 0.5, 0.5)],
        chars: vec![('\0', 1e-6, 0.9), ('\x01', 1e-4, 0.9), ('码', 0.3, 0.5), ('农', 0.3, 0.5)],
        word_bigrams: Vec::new(),
        word_trigrams: Vec::new(),
        char_bigrams: Vec::new(),
        char_trigrams: Vec::new(),
    })
    .unwrap();

    // Like an uncompressed APK: other bytes around each payload, at unaligned offsets.
    let path = std::env::temp_dir().join(format!("ime-lexicon-range-{}.bin", std::process::id()));
    let mut file = std::fs::File::create(&path).unwrap();
    file.write_all(&[7_u8; 37]).unwrap();
    file.write_all(&lex_bytes).unwrap();
    file.write_all(&[9_u8; 11]).unwrap();
    file.write_all(&lm_bytes).unwrap();
    file.write_all(&[5_u8; 23]).unwrap();
    drop(file);
    let lex_offset = 37_u64;
    let lex_len = lex_bytes.len() as u64;
    let lm_offset = lex_offset + lex_len + 11;
    let lm_len = lm_bytes.len() as u64;
    let total = std::fs::metadata(&path).unwrap().len();
    let open = || std::fs::File::open(&path).unwrap();
    let terms = |lexicon: &Lexicon| {
        lexicon.query("manong", 4).unwrap().into_iter().map(|c| c.term).collect::<Vec<_>>()
    };

    #[allow(unsafe_code)]
    {
        let mapped = unsafe { Lexicon::open_file_range(open(), lex_offset, lex_len) }.unwrap();
        let owned = Lexicon::from_bytes(lex_bytes.clone()).unwrap();
        assert_eq!(terms(&mapped), terms(&owned));
        assert_eq!(terms(&mapped).first().map(String::as_str), Some("码农"));

        let lm = unsafe { HybridLanguageModel::open_file_range(open(), lm_offset, lm_len) }.unwrap();
        let owned_lm = HybridLanguageModel::from_bytes(lm_bytes.clone()).unwrap();
        assert_eq!(lm.word_id("码农"), owned_lm.word_id("码农"));
        assert_ne!(lm.word_id("码农"), 0);

        // Trusted mapping matches verified mapping across single-syllable, multi-syllable, and eviction.
        let trusted_lex =
            unsafe { Lexicon::open_file_range_trusted(open(), lex_offset, lex_len) }.unwrap();
        let trusted_lm =
            unsafe { HybridLanguageModel::open_file_range_trusted(open(), lm_offset, lm_len) }
                .unwrap();
        assert_eq!(terms(&trusted_lex), terms(&owned));
        assert_eq!(
            trusted_lex.query("ma", 4).unwrap().first().map(|c| c.term.as_str()),
            Some("码")
        );
        trusted_lex.clear_caches();
        assert_eq!(
            trusted_lex.query("ma", 4).unwrap().first().map(|c| c.term.as_str()),
            Some("码")
        );
        assert_eq!(trusted_lm.word_id("码农"), owned_lm.word_id("码农"));
        assert_eq!(
            trusted_lm.char_continuation_score("", "码农"),
            owned_lm.char_continuation_score("", "码农")
        );

        // A shifted range fails validation instead of reading garbage.
        assert!(unsafe { Lexicon::open_file_range(open(), lex_offset + 1, lex_len) }.is_err());
        assert!(
            unsafe { Lexicon::open_file_range_trusted(open(), lex_offset + 1, lex_len) }.is_err()
        );
        assert!(
            unsafe { HybridLanguageModel::open_file_range(open(), lm_offset - 1, lm_len) }.is_err()
        );
        assert!(
            unsafe { HybridLanguageModel::open_file_range_trusted(open(), lm_offset - 1, lm_len) }
                .is_err()
        );
        // Empty or overrunning ranges are refused before mapping.
        assert!(unsafe { Lexicon::open_file_range(open(), lex_offset, 0) }.is_err());
        assert!(unsafe { Lexicon::open_file_range(open(), total - 4, 8) }.is_err());
        assert!(unsafe { Lexicon::open_file_range(open(), u64::MAX - 2, 8) }.is_err());
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn hybrid_lm_roundtrips_and_scores_word_and_char_transitions() {
    use crate::hybrid_lm::{HybridLmBuildInput, HybridLanguageModel, encode_hybrid_lm};
    let bytes = encode_hybrid_lm(HybridLmBuildInput {
        words: vec![
            ("<unk>".into(), 1e-6, 0.9),
            ("<s>".into(), 1e-4, 0.9),
            ("建好".into(), 0.01, 0.5),
            ("仓库".into(), 0.02, 0.5),
            ("见".into(), 0.03, 0.5),
            ("好".into(), 0.04, 0.5),
        ],
        chars: vec![
            ('\0', 1e-6, 0.9),
            ('\x01', 1e-4, 0.9),
            ('建', 0.02, 0.5),
            ('好', 0.05, 0.5),
            ('仓', 0.02, 0.5),
            ('库', 0.02, 0.5),
        ],
        word_bigrams: vec![(2, 3, 0.45, 0.4), (5, 3, 0.01, 0.8)],
        word_trigrams: vec![(1, 2, 3, 0.50)],
        char_bigrams: vec![(2, 3, 0.35, 0.4), (3, 4, 0.20, 0.5), (4, 5, 0.80, 0.3)],
        char_trigrams: vec![(2, 3, 4, 0.25)],
    })
    .unwrap();
    let lm = HybridLanguageModel::from_bytes(bytes.clone()).unwrap();
    let s_good = lm.transition_score(Some("<s>"), Some("建好"), "仓库");
    let s_bad = lm.transition_score(Some("见"), Some("好"), "仓库");
    assert!(s_good > s_bad);
    assert!(lm.continuation_log_probability("", "建好仓库") > lm.continuation_log_probability("", "见好仓库"));
    assert_eq!(
        lm.char_continuation_score("", "建好仓库"),
        lm.char_continuation_score("推荐：", "建好仓库")
    );
    let collocation_terms = vec!["建好".to_owned(), "仓库".to_owned()];
    assert!(lm.word_collocation_pmi("", &collocation_terms) > 0.0);
    let mut tampered = bytes;
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    assert!(HybridLanguageModel::from_bytes(tampered).is_err());
}

#[test]
fn decodes_a_whole_sentence_with_bounded_beam() {
    let results = lexicon().decode("shiyongmoxing", 5, 16).unwrap();
    assert_eq!(results[0].text, "使用模型");
    assert_eq!(results[0].terms, vec!["使用", "模型"]);
}

#[test]
fn sentence_decode_retains_same_surface_from_distinct_term_boundaries() {
    let source = [
        ("清晰", "qing xi", 90_000.0),
        ("说", "shuo", 80_000.0),
        ("请", "qing", 70_000.0),
        ("细说", "xi shuo", 60_000.0),
        ("细", "xi", 50_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();

    let results = lexicon.decode("qingxishuo", 16, 32).unwrap();
    let request_paths = results
        .iter()
        .filter(|result| result.text == "请细说")
        .map(|result| result.term_pinyin.clone())
        .collect::<Vec<_>>();

    assert!(request_paths.contains(&vec!["qing".to_owned(), "xi shuo".to_owned()]));
    assert!(request_paths.contains(&vec!["qing".to_owned(), "xi".to_owned(), "shuo".to_owned(),]));
}

#[test]
fn continuous_sentence_prefers_complete_multi_syllable_words() {
    let entries = [
        ("这", "zhe", 17_648_808.0),
        ("此", "ci", 2_725_965.0),
        ("次", "ci", 2_307_457.0),
        ("这次", "zhe ci", 500_739.0),
        ("系统", "xi tong", 777_566.0),
        ("是", "shi", 31_422_712.0),
        ("用", "yong", 3_170_468.0),
        ("使用", "shi yong", 504_528.0),
        ("长", "chang", 3_100_060.0),
        ("巨", "ju", 753_729.0),
        ("举", "ju", 693_503.0),
        ("句", "ju", 254_300.0),
        ("长句", "chang ju", 8_745.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
    let results = lexicon.decode("zhecixitongshiyong", 5, 64).unwrap();
    assert_eq!(results[0].text, "这次系统使用");
    assert_eq!(results[0].terms, vec!["这次", "系统", "使用"]);
    assert!(
        !results[0]
            .text
            .chars()
            .any(|character| character.is_ascii())
    );
    let extended = lexicon.decode("zhecixitongshiyongchangju", 5, 32).unwrap();
    assert_eq!(extended[0].text, "这次系统使用长句");
    assert_eq!(extended[0].terms, vec!["这次", "系统", "使用", "长句"]);
}

#[test]
fn negated_predicate_frame_keeps_real_middle_word_ahead_of_false_long_words() {
    let source = [
        ("不", "bu", 18_000_000.0),
        ("了", "le", 3_400_000.0),
        ("不足", "bu zu", 500_000.0),
        ("装了", "zhuang le", 500_000.0),
        ("组装", "zu zhuang", 114_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let decoded = lexicon
        .decode("buzuzhuangle", 8, DEFAULT_BEAM_WIDTH)
        .unwrap();

    assert_eq!(decoded[0].text, "不组装了");
    assert_eq!(decoded[0].terms, ["不", "组装", "了"]);
    assert!(decoded.iter().any(|candidate| candidate.text == "不足装了"));
}

#[test]
fn terminal_particle_after_a_multi_syllable_predicate_beats_an_embedded_lexical_word() {
    let source = [
        ("全", "quan", 2_085_206.0),
        ("选", "xuan", 3_000_000.0),
        ("选拔", "xuan ba", 235_320.0),
        ("全选", "quan xuan", 30_540.0),
        ("吧", "ba", 2_403_165.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();

    let sentence = lexicon.decode("quanxuanba", 8, DEFAULT_BEAM_WIDTH).unwrap();
    assert_eq!(sentence[0].text, "全选吧");
    assert_eq!(sentence[0].terms, ["全选", "吧"]);

    let lexical_word = lexicon.decode("xuanba", 8, DEFAULT_BEAM_WIDTH).unwrap();
    assert_eq!(lexical_word[0].text, "选拔");
}

#[test]
fn complete_lexical_phrase_beats_high_frequency_fragment_chain() {
    let entries = [
        ("一", "yi", 35_278_860.0),
        ("文具", "wen ju", 85_260.0),
        ("疑问句", "yi wen ju", 7_035.0),
        ("吗", "ma", 9_028_487.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();

    let results = lexicon.decode("yiwenjuma", 5, 32).unwrap();

    assert_eq!(results[0].text, "疑问句吗");
    assert_eq!(results[0].terms, vec!["疑问句", "吗"]);
    assert_eq!(results[1].text, "一文具吗");
}

#[test]
fn intact_syllables_beat_frequency_driven_fragmentation_without_hiding_strong_split_words() {
    let source = [
        ("这", "zhe", 17_648_808.0),
        ("后续", "hou xu", 171_750.0),
        ("按此", "an ci", 70_805.0),
        ("候选词", "hou xuan ci", 215.0),
        ("先人", "xian ren", 100.0),
        ("西安", "xi an", 50_000_000.0),
        ("人", "ren", 10_000_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();

    let intact = lexicon.decode("zhehouxuanci", 8, 32).unwrap();
    assert_eq!(intact[0].text, "这候选词");
    assert_eq!(intact[0].pinyin, "zhe hou xuan ci");

    let split = lexicon.decode("xianren", 8, 32).unwrap();
    assert_eq!(split[0].text, "西安人");
    assert_eq!(split[0].pinyin, "xi an ren");
}

#[test]
fn suggestions_fall_back_to_whole_sentence_decode() {
    let suggestions = lexicon().suggest("shiyongmoxing", 5, 16).unwrap();
    assert_eq!(suggestions[0].term, "使用模型");
    assert_eq!(
        suggestions[0].stable_id,
        stable_candidate_id("使用模型", "shi yong mo xing")
    );
}

#[test]
fn longest_prefix_resolution_reports_exact_or_decoded_provenance() {
    let lexicon = lexicon();
    let exact = lexicon
        .query_or_decode_longest_prefix("xianjin", 5, 16)
        .unwrap()
        .expect("exact reading");
    assert_eq!(exact.kind, CandidateResolutionKind::Exact);

    let decoded = lexicon
        .query_or_decode_longest_prefix("shiyongmoxing", 5, 16)
        .unwrap()
        .expect("decoded sentence");
    assert_eq!(decoded.kind, CandidateResolutionKind::Decoded);
    assert_eq!(decoded.candidates[0].term, "使用模型");
}

#[test]
fn tolerant_resolution_corrects_one_neighbor_or_missing_letter() {
    let lexicon = lexicon();
    let mut decoder = IncrementalDecoder::default();

    let exact = decoder.resolve(&lexicon, "nihao", 8, 16).unwrap().unwrap();
    assert_eq!(exact.consumed_input_bytes, 5);
    assert_eq!(exact.candidates[0].term, "你好");
    assert_eq!(exact.correction, None);

    let neighbor = decoder.resolve(&lexicon, "nihso", 8, 16).unwrap().unwrap();
    assert_eq!(neighbor.consumed_input_bytes, 5);
    assert_eq!(neighbor.candidates[0].term, "你好");
    assert_eq!(
        neighbor.correction.as_ref().unwrap().kind,
        ime_pinyin::CorrectionKind::KeyboardNeighbor
    );

    let missing = decoder.resolve(&lexicon, "niho", 8, 16).unwrap().unwrap();
    assert_eq!(missing.consumed_input_bytes, 4);
    assert_eq!(missing.candidates[0].term, "你好");
    assert_eq!(
        missing.correction.as_ref().unwrap().kind,
        ime_pinyin::CorrectionKind::MissingLetter
    );
}

#[test]
fn whole_word_correction_beats_only_a_weak_exact_character_decode() {
    let source = [
        ("你", "ni", 50.0),
        ("后", "hou", 50.0),
        ("套", "tao", 50.0),
        ("猕猴桃", "mi hou tao", 900.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let corrected = decoder
        .resolve(&lexicon, "nihoutao", 8, 16)
        .unwrap()
        .expect("whole-word correction");
    assert_eq!(corrected.candidates[0].term, "猕猴桃");
    assert_eq!(corrected.candidates[0].pinyin, "mi hou tao");
    assert_eq!(corrected.consumed_input_bytes, "nihoutao".len());
    assert_eq!(
        corrected.correction.as_ref().map(|value| value.kind),
        Some(ime_pinyin::CorrectionKind::KeyboardNeighbor)
    );

    let exact_source = [
        ("你后套", "ni hou tao", 1.0),
        ("猕猴桃", "mi hou tao", 900.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let exact_lexicon = Lexicon::from_bytes(encode(&exact_source).unwrap()).unwrap();
    let exact = decoder
        .resolve(&exact_lexicon, "nihoutao", 8, 16)
        .unwrap()
        .expect("exact dictionary phrase");
    assert_eq!(exact.candidates[0].term, "你后套");
    assert_eq!(exact.correction, None);
}

#[test]
fn joint_decoder_never_reinterprets_a_complete_direct_dictionary_reading() {
    let source = [("文房", "wen fang", 10.0), ("文档", "wen dang", 1_000.0)]
        .into_iter()
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.to_owned(),
            pinyin: pinyin.to_owned(),
            weight,
        })
        .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let legacy = decoder
        .resolve(&lexicon, "wenfang", 8, 16)
        .unwrap()
        .expect("legacy exact result");
    assert_eq!(legacy.candidates[0].term, "文房");

    let joint = decoder
        .resolve_with_policy(&lexicon, "wenfang", 8, 16, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("joint exact result");
    assert_eq!(joint.candidates[0].term, "文房");
    assert!(
        joint
            .candidates
            .iter()
            .all(|candidate| candidate.pinyin == "wen fang"),
        "a complete direct reading must not expose a different corrected reading"
    );
    assert_eq!(joint.correction, None);
    assert_eq!(joint.correction_count, 0);
    assert_eq!(joint.correction_cost, 0);
}

#[test]
fn joint_decoder_preserves_a_strong_exact_phrase() {
    let source = [("文房", "wen fang", 1_000.0), ("文档", "wen dang", 1_000.0)]
        .into_iter()
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.to_owned(),
            pinyin: pinyin.to_owned(),
            weight,
        })
        .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(&lexicon, "wenfang", 8, 16, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("strong exact result");
    assert_eq!(result.candidates[0].term, "文房");
    assert_eq!(result.correction, None);
}

#[test]
fn joint_decoder_does_not_trade_a_valid_proper_noun_for_a_moderate_frequency_gain() {
    let source = [("谷歌", "gu ge", 29_145.0), ("规格", "gui ge", 500_588.0)]
        .into_iter()
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.to_owned(),
            pinyin: pinyin.to_owned(),
            weight,
        })
        .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(&lexicon, "guge", 8, 16, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("proper-noun exact result");
    assert_eq!(result.candidates[0].term, "谷歌");
    assert_eq!(result.correction, None);
}

#[test]
fn joint_decoder_keeps_a_valid_world_place_name_ahead_of_unrelated_corrections() {
    let source = [
        ("神户", "shen hu", 10_665.0),
        ("身后", "shen hou", 256_555.0),
        ("审计", "shen ji", 500_294.0),
        ("审议", "shen yi", 293_670.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(&lexicon, "shenhu", 8, 16, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("valid place-name result");

    assert_eq!(result.candidates[0].term, "神户");
    assert_eq!(result.correction, None);
    assert!(
        result
            .candidates
            .iter()
            .all(|candidate| candidate.pinyin == "shen hu")
    );
}

#[test]
fn joint_decoder_keeps_long_exact_phrases_off_the_competing_lattice() {
    let source = [
        ("你猴桃", "ni hou tao", 1.0),
        ("猕猴桃", "mi hou tao", 50_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(&lexicon, "nihoutao", 8, 16, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("long exact phrase");
    assert_eq!(result.candidates[0].term, "你猴桃");
    assert_eq!(result.correction, None);
}

#[test]
fn joint_decoder_resolves_two_independent_neighbor_errors() {
    let source = [("猕猴桃", "mi hou tao", 900.0)]
        .into_iter()
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.to_owned(),
            pinyin: pinyin.to_owned(),
            weight,
        })
        .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(&lexicon, "nihoutso", 8, 16, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("two-edit corrected result");
    assert_eq!(result.candidates[0].term, "猕猴桃");
    assert_eq!(result.correction_count, 2);
    assert_eq!(result.correction_cost, 200);
}

#[test]
fn joint_decoder_does_not_open_multiple_corrections_for_a_complete_exact_reading() {
    let source = [
        ("删改", "shan gai", 11_515.0),
        ("上海", "shang hai", 502_185.0),
        ("障碍", "zhang ai", 500_317.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(&lexicon, "shangai", 8, 16, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("joint exact reading");
    assert_eq!(result.candidates[0].term, "删改");
    assert!(
        result
            .candidates
            .iter()
            .all(|candidate| candidate.pinyin == "shan gai")
    );
    assert_eq!(result.correction, None);
}

#[test]
fn joint_decoder_recovers_two_keyboard_errors_inside_one_syllable() {
    let source = [
        ("文", "wen", 100.0),
        ("档", "dang", 100.0),
        ("文档", "wen dang", 10_000.0),
        ("报告", "bao gao", 9_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let document = decoder
        .resolve_with_policy(&lexicon, "wenfsng", 8, 16, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("document correction");
    assert_eq!(document.candidates[0].term, "文档");
    assert_eq!(document.correction_count, 2);

    let report = decoder
        .resolve_with_policy(&lexicon, "baogsp", 8, 16, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("report correction");
    assert_eq!(report.candidates[0].term, "报告");
    assert_eq!(report.correction_count, 2);
}

#[test]
fn joint_decoder_does_not_correct_valid_exact_pinyin_even_when_an_alternative_is_frequent() {
    let source = [
        ("隐含", "yin han", 48_395.0),
        ("阴寒", "yin han", 6_240.0),
        ("银行", "yin hang", 500_769.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(&lexicon, "yinhan", 8, 16, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("valid exact without correction");
    assert_eq!(result.candidates[0].term, "隐含");
    assert_eq!(result.correction, None);
    assert!(
        result
            .candidates
            .iter()
            .all(|candidate| candidate.pinyin == "yin han")
    );
}

#[test]
fn joint_decoder_competes_when_two_of_three_syllables_are_only_a_partial_phrase() {
    let source = [
        ("爆发", "bao fa", 80_000.0),
        ("哦", "o", 20_000.0),
        ("报告", "bao gao", 500_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(&lexicon, "baofao", 8, 32, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("neighbor correction behind a partial phrase");
    assert_eq!(result.candidates[0].term, "报告");
    assert_eq!(
        result.correction.as_ref().map(|value| value.kind),
        Some(ime_pinyin::CorrectionKind::KeyboardNeighbor)
    );
    assert!(
        result
            .candidates
            .iter()
            .any(|candidate| candidate.term == "爆发哦")
    );
}

#[test]
fn final_missing_letter_competes_with_a_three_of_four_syllable_phrase() {
    let source = [
        ("北京市", "bei jing shi", 200_000.0),
        ("家", "jia", 80_000.0),
        ("北京时间", "bei jing shi jian", 500_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(
            &lexicon,
            "beijingshijia",
            8,
            32,
            TolerancePolicy::joint_v1(),
        )
        .unwrap()
        .expect("missing final letter behind a partial phrase");
    assert_eq!(result.candidates[0].term, "北京时间");
    assert_eq!(
        result.correction.as_ref().map(|value| value.kind),
        Some(ime_pinyin::CorrectionKind::MissingLetter)
    );
}

#[test]
fn final_missing_letter_is_not_hidden_by_a_lower_rank_full_coverage_decode() {
    let source = [
        ("清华", "qing hua", 220_000.0),
        ("大", "da", 500_000.0),
        ("许", "xu", 500_000.0),
        ("大虚", "da xu", 100.0),
        ("清华大学", "qing hua da xue", 220_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(&lexicon, "qinghuadaxu", 16, 32, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("missing final letter behind a lower full-coverage decode");

    assert_eq!(result.candidates[0].term, "清华大学");
    assert_eq!(
        result.correction.as_ref().map(|value| value.kind),
        Some(ime_pinyin::CorrectionKind::MissingLetter)
    );
}

#[test]
fn competing_lattice_unions_final_completion_and_general_transposition_paths() {
    let source = [
        ("为", "wei", 80_000.0),
        ("如", "ru", 80_000.0),
        ("那", "na", 80_000.0),
        ("微软", "wei ruan", 500_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(&lexicon, "weiruna", 8, 32, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("general transposition survives final-completion paths");
    assert_eq!(result.candidates[0].term, "微软");
    assert_eq!(
        result.correction.as_ref().map(|value| value.kind),
        Some(ime_pinyin::CorrectionKind::TransposedLetters)
    );
}

#[test]
fn tolerant_decoding_retains_candidates_from_distinct_corrected_paths() {
    let source = [
        ("一", "yi", 35_278_860.0),
        ("文具", "wen ju", 85_260.0),
        ("疑问句", "yi wen ju", 7_035.0),
        ("吗", "ma", 9_028_487.0),
        ("牛", "niu", 800_000.0),
        ("马", "ma", 700_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(&lexicon, "yiwennjuma", 8, 32, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("repeated-letter correction");
    assert!(
        result
            .candidates
            .iter()
            .any(|candidate| candidate.term == "疑问句吗"),
        "the desired corrected reading must not be discarded with another reading"
    );
}

#[test]
fn joint_decoder_corrects_a_fragmented_sentence_to_stronger_words() {
    let source = [
        ("本地", "ben di", 500_000.0),
        ("模型", "mo xing", 500_000.0),
        ("魔", "mo", 100_000.0),
        ("新", "xin", 100_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(&lexicon, "bendimoxin", 8, 32, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("fragmented sentence correction");
    assert_eq!(result.candidates[0].term, "本地模型");
    assert_eq!(result.kind, CandidateResolutionKind::Decoded);
    assert_eq!(result.correction_count, 1);
}

#[test]
fn disabled_policy_preserves_m06_and_product_completes_one_byte_tail() {
    let lexicon = lexicon();
    let mut decoder = IncrementalDecoder::default();
    let disabled = decoder
        .resolve_with_policy(&lexicon, "nihso", 8, 16, TolerancePolicy::disabled())
        .unwrap()
        .unwrap();
    assert_eq!(disabled.consumed_input_bytes, 2);
    assert_eq!(disabled.candidates[0].term, "你");
    assert_eq!(disabled.correction, None);

    let disabled_tail = decoder
        .resolve_with_policy(&lexicon, "nih", 8, 16, TolerancePolicy::disabled())
        .unwrap()
        .unwrap();
    assert_eq!(disabled_tail.consumed_input_bytes, 2);
    assert_eq!(disabled_tail.kind, CandidateResolutionKind::Exact);

    let completion = decoder.resolve(&lexicon, "nih", 8, 16).unwrap().unwrap();
    assert_eq!(completion.consumed_input_bytes, 3);
    assert_eq!(completion.kind, CandidateResolutionKind::Completion);
    assert_eq!(
        completion
            .candidates
            .iter()
            .map(|candidate| candidate.term.as_str())
            .collect::<Vec<_>>(),
        vec!["你好"]
    );
    assert_eq!(completion.correction, None);
}

#[test]
fn active_tail_completion_decodes_composed_dictionary_terms_without_typo_lattice() {
    let source = [
        ("免费", "mian fei", 10_000.0),
        ("正", "zheng", 1_000.0),
        ("正式", "zheng shi", 12_000.0),
        ("证书", "zheng shu", 11_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let completion = decoder
        .resolve_with_policy(
            &lexicon,
            "mianfeizhengsh",
            16,
            32,
            TolerancePolicy::joint_v1(),
        )
        .unwrap()
        .expect("composed active-tail completion");

    assert_eq!(completion.kind, CandidateResolutionKind::Completion);
    assert_eq!(completion.consumed_input_bytes, "mianfeizhengsh".len());
    assert_eq!(completion.correction, None);
    assert!(
        completion
            .candidates
            .iter()
            .any(|candidate| candidate.term == "免费证书")
    );

    let exact = decoder
        .resolve_with_policy(
            &lexicon,
            "mianfeizhengshu",
            16,
            32,
            TolerancePolicy::joint_v1(),
        )
        .unwrap()
        .expect("exact composed phrase");
    assert_eq!(exact.kind, CandidateResolutionKind::Decoded);
    assert_eq!(exact.consumed_input_bytes, "mianfeizhengshu".len());
    assert!(
        exact
            .candidates
            .iter()
            .any(|candidate| candidate.term == "免费证书")
    );
}

#[test]
fn valid_short_syllable_uses_direct_extension_before_the_typo_lattice() {
    let source = [
        ("多少", "duo shao", 100_000.0),
        ("皮", "pi", 50_000.0),
        ("劈", "pi", 10_000.0),
        ("多少票", "duo shao piao", 5_580.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let completion = decoder
        .resolve_with_policy(&lexicon, "duoshaopi", 8, 16, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("direct final-syllable extension");

    assert_eq!(completion.kind, CandidateResolutionKind::Completion);
    assert_eq!(completion.candidates[0].term, "多少票");
    assert_eq!(completion.correction, None);
    assert_eq!(completion.correction_count, 0);
}

#[test]
fn zero_edit_final_single_character_tail_blocks_missing_letter_override() {
    let source = [
        ("多少", "duo shao", 100_000.0),
        ("住", "zhu", 50_000.0),
        ("主", "zhu", 40_000.0),
        ("注", "zhu", 30_000.0),
        ("多少桌", "duo shao zhuo", 85.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let exact = decoder
        .resolve_with_policy(&lexicon, "duoshaozhu", 16, 32, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("zero-edit final single-character candidates");
    let terms = exact
        .candidates
        .iter()
        .map(|candidate| candidate.term.as_str())
        .collect::<Vec<_>>();

    assert_eq!(exact.kind, CandidateResolutionKind::Decoded);
    assert_eq!(exact.correction, None);
    assert!(terms.contains(&"多少注"));
    assert!(
        !terms.contains(&"多少桌"),
        "missing-letter completion must not override a zero-edit final-syllable tail"
    );
}

#[test]
fn exact_trusted_final_word_precedes_direct_extension_across_input_edits() {
    for completion_role in [LexiconLayerRole::Trusted, LexiconLayerRole::RecallOnly] {
        let source = [
            ("去", "qu", 100_000.0, LexiconLayerRole::Trusted),
            ("分析", "fen xi", 80_000.0, LexiconLayerRole::Trusted),
            ("去分享", "qu fen xiang", 1_000_000.0, completion_role),
            ("记录", "ji lu", 20_000.0, LexiconLayerRole::Trusted),
            ("信息", "xin xi", 30_000.0, LexiconLayerRole::Trusted),
            ("记录信箱", "ji lu xin xiang", 1_000_000.0, completion_role),
        ]
        .map(|(term, pinyin, weight, role)| LayeredSourceEntry {
            entry: SourceEntry {
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
            },
            role,
        });
        let lexicon = Lexicon::from_bytes(encode_layered(&source).unwrap()).unwrap();
        for (raw, target, extension) in [
            ("qufenxi", "去分析", "qufenxiang"),
            ("jiluxinxi", "记录信息", "jiluxinxiang"),
        ] {
            let mut decoder = IncrementalDecoder::default();
            for length in 1..=raw.len() {
                decoder
                    .resolve_with_policy(
                        &lexicon,
                        &raw[..length],
                        16,
                        32,
                        TolerancePolicy::joint_v1(),
                    )
                    .unwrap();
            }
            let exact = decoder
                .resolve_with_policy(&lexicon, raw, 16, 32, TolerancePolicy::joint_v1())
                .unwrap()
                .unwrap();
            assert_eq!(exact.kind, CandidateResolutionKind::Decoded);
            assert_eq!(exact.candidates[0].term, target);
            assert_eq!(exact.consumed_input_bytes, raw.len());
            assert_eq!(exact.correction_count, 0);
            let stable_id = exact.candidates[0].stable_id;
            let extended = decoder
                .resolve_with_policy(&lexicon, extension, 16, 32, TolerancePolicy::joint_v1())
                .unwrap()
                .unwrap();
            assert_eq!(extended.kind, CandidateResolutionKind::Exact);
            assert_eq!(extended.candidates[0].pinyin.replace(' ', ""), extension);
            for length in (raw.len()..extension.len()).rev() {
                decoder
                    .resolve_with_policy(
                        &lexicon,
                        &extension[..length],
                        16,
                        32,
                        TolerancePolicy::joint_v1(),
                    )
                    .unwrap();
            }
            let restored = decoder
                .resolve_with_policy(&lexicon, raw, 16, 32, TolerancePolicy::joint_v1())
                .unwrap()
                .unwrap();
            assert_eq!(restored.candidates[0].stable_id, stable_id);
            assert_eq!(restored.kind, CandidateResolutionKind::Decoded);
        }
    }
}

#[test]
fn candidate_score_units_match_direct_beam_scores_and_survive_representation_merges() {
    let lexicon = Lexicon::from_bytes(
        encode(&[SourceEntry {
            term: "参考词".into(),
            pinyin: "can kao ci".into(),
            weight: 5000.0,
        }])
        .unwrap(),
    )
    .unwrap();
    let direct = lexicon.query("cankaoci", 1).unwrap().remove(0);
    let beam = lexicon.decode("cankaoci", 1, 16).unwrap().remove(0);
    assert!((direct.base_log_score() - f64::from(beam.score)).abs() < 0.00001);
    let mut composed = direct.clone();
    composed.weight = beam.score + 1.0;
    composed.score_kind = CandidateScoreKind::DecoderLogScore;
    assert!(composed.weight < direct.weight);
    let expected_score = composed.base_log_score();
    composed.retain_stronger_score(&direct);
    assert_eq!(composed.base_log_score(), expected_score);
    let mut restored = direct;
    restored.retain_stronger_score(&composed);
    assert_eq!(restored.score_kind, CandidateScoreKind::DecoderLogScore);
    assert_eq!(restored.base_log_score(), expected_score);
}

#[test]
fn coherent_full_decode_is_not_replaced_by_a_different_word_completion() {
    let source = [
        ("请", "qing", 1_200.0),
        ("轻", "qing", 800.0),
        ("改造", "gai zao", 2_000.0),
        ("请盖章", "qing gai zhang", 20_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let result = decoder
        .resolve_with_policy(&lexicon, "qinggaizao", 8, 32, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("coherent full decode");
    assert_eq!(result.kind, CandidateResolutionKind::Decoded);
    assert_eq!(result.consumed_input_bytes, "qinggaizao".len());
    assert_eq!(result.candidates[0].term, "请改造");
    assert!(
        result
            .candidates
            .iter()
            .all(|candidate| candidate.term != "请盖章")
    );
}

#[test]
fn weak_coherent_tail_does_not_hide_final_missing_letter_completion() {
    let source = [
        ("请", "qing", 1_000.0),
        ("改", "gai", 1_000.0),
        ("咋", "za", 1_000.0),
        ("请改", "qing gai", 0.0001),
        ("请改造", "qing gai zao", 900.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    let corrected = decoder
        .resolve_with_policy(&lexicon, "qinggaiza", 8, 16, TolerancePolicy::joint_v1())
        .unwrap()
        .expect("bounded final missing-letter completion");
    assert_eq!(corrected.candidates[0].term, "请改造");
    assert_eq!(
        corrected.correction.as_ref().map(|value| value.kind),
        Some(ime_pinyin::CorrectionKind::MissingLetter)
    );
    assert!(
        corrected
            .candidates
            .iter()
            .any(|candidate| candidate.term == "请改咋"),
        "the literal fragmented path remains selectable"
    );
}

#[test]
fn fuzzy_resolution_requires_an_explicit_rule_group() {
    let source = [("中文", "zhong wen", 500.0)]
        .into_iter()
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.to_owned(),
            pinyin: pinyin.to_owned(),
            weight,
        })
        .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();
    assert!(
        decoder
            .resolve_with_policy(&lexicon, "zongwen", 8, 16, TolerancePolicy::disabled(),)
            .unwrap()
            .is_none()
    );
    let fuzzy = decoder
        .resolve_with_policy(
            &lexicon,
            "zongwen",
            8,
            16,
            TolerancePolicy::disabled().with_fuzzy(true, false),
        )
        .unwrap()
        .unwrap();
    assert_eq!(fuzzy.candidates[0].term, "中文");
    assert_eq!(
        fuzzy.correction.unwrap().kind,
        ime_pinyin::CorrectionKind::FuzzyInitial
    );
}

#[test]
fn fuzzy_resolution_competes_with_rare_exact_dictionary_entries_when_opted_in() {
    let source = [
        ("宗文", "zong wen", 20.0),
        ("中文", "zhong wen", 50_000.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();

    // Without fuzzy pinyin enabled, exact dictionary reading wins untouched.
    let strict = decoder
        .resolve_with_policy(&lexicon, "zongwen", 8, 16, TolerancePolicy::joint_v1())
        .unwrap()
        .unwrap();
    assert_eq!(strict.candidates[0].term, "宗文");
    assert!(strict.candidates.iter().all(|c| c.term != "中文"));

    // With fuzzy initials opted in, high-frequency `中文` is recalled alongside exact `宗文`.
    decoder.reset();
    let fuzzy = decoder
        .resolve_with_policy(
            &lexicon,
            "zongwen",
            8,
            16,
            TolerancePolicy::joint_v1().with_fuzzy(true, false),
        )
        .unwrap()
        .unwrap();
    assert!(
        fuzzy.candidates.iter().any(|c| c.term == "中文"),
        "expected 中文 alongside 宗文: {:?}",
        fuzzy.candidates
    );
    assert!(
        fuzzy.candidates.iter().any(|c| c.term == "宗文"),
        "exact candidate 宗文 should remain reachable: {:?}",
        fuzzy.candidates
    );
}

#[test]
fn long_phrase_completes_one_bounded_multi_byte_tail_without_typo_lattice() {
    let source = [
        ("中国科学院", "zhong guo ke xue yuan", 100_000.0),
        ("中国", "zhong guo", 80_000.0),
        ("科", "ke", 50_000.0),
        ("学", "xue", 50_000.0),
    ]
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    });
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();
    let completion = decoder
        .resolve_with_policy(
            &lexicon,
            "zhongguokexueyua",
            8,
            16,
            TolerancePolicy::joint_v1(),
        )
        .unwrap()
        .expect("bounded final-syllable completion");
    assert_eq!(completion.kind, CandidateResolutionKind::Completion);
    assert_eq!(completion.candidates[0].term, "中国科学院");
    assert_eq!(completion.correction_count, 0);
}

#[test]
fn repeated_letter_repair_precedes_a_valid_shorter_exact_prefix() {
    let source = [
        ("就", "jiu", 100_000.0),
        ("就是这样", "jiu shi zhe yang", 90_000.0),
    ]
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    });
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();
    let resolution = decoder
        .resolve_with_policy(
            &lexicon,
            "jiuushizheyang",
            8,
            16,
            TolerancePolicy::joint_v1(),
        )
        .unwrap()
        .expect("repeated-letter sentence repair");

    assert_eq!(resolution.consumed_input_bytes, "jiuushizheyang".len());
    assert_eq!(resolution.candidates[0].term, "就是这样");
    assert_eq!(resolution.correction_count, 1);
    assert_eq!(
        resolution.correction.unwrap().kind,
        ime_pinyin::CorrectionKind::ExtraLetter
    );
}

#[test]
fn tolerant_decode_uses_the_corrected_path_without_exposing_other_readings() {
    let source = [("你", "ni", 100.0), ("好", "hao", 100.0)]
        .into_iter()
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.to_owned(),
            pinyin: pinyin.to_owned(),
            weight,
        })
        .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();
    let corrected = decoder.resolve(&lexicon, "nihso", 8, 16).unwrap().unwrap();
    assert_eq!(corrected.kind, CandidateResolutionKind::Decoded);
    assert_eq!(corrected.candidates[0].term, "你好");
    assert_eq!(corrected.candidates[0].pinyin, "ni hao");
    assert_eq!(corrected.candidates.len(), 1);
    assert!(corrected.correction.is_some());
}

#[test]
fn repeated_key_active_tail_completes_without_editing_following_letters() {
    let source = [
        ("他", "ta", 1000.0),
        ("写出", "xie chu", 2000.0),
        ("一", "yi", 10_000.0),
        ("一份", "yi fen", 2000.0),
        ("一个", "yi ge", 100_000.0),
        ("的", "de", 100_000.0),
    ]
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    });
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let mut decoder = IncrementalDecoder::default();
    for raw in [
        "taxiechuyy",
        "taxiechuyyife",
        "taxiechuyyifen",
        "taxiechuyyife",
        "taxiechuyyifen",
    ] {
        let result = decoder
            .resolve_with_policy(&lexicon, raw, 64, 32, TolerancePolicy::joint_v1())
            .unwrap()
            .unwrap();
        assert_eq!(result.consumed_input_bytes, raw.len(), "{raw}");
        assert_eq!(result.correction_count, 1, "{raw}");
        assert_eq!(
            result.correction_cost,
            CorrectionKind::ExtraLetter.cost(),
            "{raw}"
        );
        if !raw.ends_with("fen") {
            assert_eq!(result.kind, CandidateResolutionKind::Completion, "{raw}");
        }
        let correction = result.correction.as_ref().unwrap();
        assert_eq!(
            &raw[correction.input_start..correction.input_end],
            correction.typed
        );
        let canonical = raw.replacen("yy", "y", 1);
        assert!(
            result
                .candidates
                .iter()
                .all(|candidate| candidate.pinyin.replace(' ', "").starts_with(&canonical)),
            "{raw}: {result:?}"
        );
        if raw.ends_with("fe") || raw.ends_with("fen") {
            assert!(
                result
                    .candidates
                    .iter()
                    .any(|candidate| candidate.term == "他写出一份"),
                "{raw}"
            );
            assert!(
                result
                    .candidates
                    .iter()
                    .all(|candidate| !candidate.pinyin.ends_with("ge")
                        && !candidate.pinyin.ends_with("de")),
                "typed fe must not be rewritten: {raw}"
            );
        }
    }
    for policy in [
        TolerancePolicy::disabled(),
        TolerancePolicy {
            active_completion: false,
            ..TolerancePolicy::joint_v1()
        },
        TolerancePolicy {
            max_extra_letters: 0,
            ..TolerancePolicy::joint_v1()
        },
    ] {
        assert!(
            decoder
                .resolve_repeated_letter_active_completion(
                    &lexicon,
                    "taxiechuyyife",
                    64,
                    32,
                    policy
                )
                .unwrap()
                .is_none()
        );
    }
    assert!(
        decoder
            .resolve_repeated_letter_active_completion(
                &lexicon,
                "taxiechuyyifx",
                64,
                32,
                TolerancePolicy::joint_v1()
            )
            .unwrap()
            .is_none()
    );
}

#[test]
fn decoded_prefix_terms_are_exact_dictionary_words_not_beam_paths() {
    let source = [
        ("使用", "shi yong", 500.0),
        ("是用", "shi yong", 1.0),
        ("模型", "mo xing", 120.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let terms = lexicon
        .query_decoded_prefix_terms("使用模型", "shi yong mo xing", MAX_PREFIX_WORD_SYLLABLES, 4)
        .unwrap();
    assert_eq!(terms.len(), 1);
    assert_eq!(terms[0].candidate.term, "使用");
    assert_eq!(terms[0].candidate.pinyin, "shi yong");
    assert_eq!(terms[0].consumed_input_bytes, 7);
    assert!(
        lexicon
            .query_decoded_prefix_terms("使用", "shi yong", 4, 4)
            .unwrap()
            .is_empty(),
        "a prefix tier must not duplicate a whole-input candidate"
    );
}

#[test]
fn decoded_prefix_terms_prefer_the_longest_aligned_dictionary_prefix() {
    let source = [
        ("不同", "bu tong", 500.0),
        ("不通", "bu tong", 50.0),
        ("不同的", "bu tong de", 499.0),
        ("不通的", "bu tong de", 10.0),
        ("毛", "mao", 100.0),
    ]
    .into_iter()
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.to_owned(),
        pinyin: pinyin.to_owned(),
        weight,
    })
    .collect::<Vec<_>>();
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let terms = lexicon
        .query_decoded_prefix_terms("不同的毛", "bu tong de mao", MAX_PREFIX_WORD_SYLLABLES, 4)
        .unwrap();

    assert_eq!(
        terms
            .iter()
            .map(|prefix| prefix.candidate.term.as_str())
            .collect::<Vec<_>>(),
        vec!["不同的", "不同", "不通的", "不通"]
    );
    assert_eq!(terms[0].consumed_input_bytes, "butongde".len());
    assert_eq!(terms[1].consumed_input_bytes, "butong".len());
}

#[test]
fn incremental_decoder_matches_stateless_append_and_backspace() {
    let lexicon = lexicon();
    let mut decoder = IncrementalDecoder::default();
    let input = "shiyongmoxing";
    let prefixes = (1..=input.len())
        .chain((1..input.len()).rev())
        .map(|length| &input[..length])
        .collect::<Vec<_>>();
    for prefix in prefixes {
        let incremental = decoder
            .resolve_with_policy(&lexicon, prefix, 8, 16, TolerancePolicy::disabled())
            .unwrap();
        let stateless = lexicon
            .query_or_decode_longest_prefix(prefix, 8, 16)
            .unwrap();
        assert_eq!(
            incremental, stateless,
            "incremental result differs at {prefix}"
        );
    }
}

#[test]
fn reports_offline_term_and_reading_length_distributions() {
    let statistics = lexicon().statistics().unwrap();
    assert_eq!(statistics.entries, 11);
    assert_eq!(statistics.keys, 9);
    assert_eq!(statistics.syllables, 10);
    assert_eq!(
        statistics.term_character_counts,
        BTreeMap::from([(1, 4), (2, 7)])
    );
    assert_eq!(
        statistics.pinyin_syllable_counts,
        BTreeMap::from([(1, 4), (2, 7)])
    );
}

#[test]
fn audits_direct_term_membership_without_treating_compositions_as_lexical_hits() {
    let wanted = BTreeSet::from(["你好".to_owned(), "不存在".to_owned()]);
    assert_eq!(
        lexicon().existing_terms(&wanted).unwrap(),
        BTreeSet::from(["你好".to_owned()])
    );
}

#[test]
fn mapped_file_remains_read_only_and_queryable() {
    let path = temporary_file();
    write(&path, &entries()).unwrap();
    {
        let lexicon = Lexicon::open(&path).unwrap();
        assert!(lexicon.is_memory_mapped());
        assert_eq!(lexicon.query("nihao", 1).unwrap()[0].term, "你好");
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn corruption_truncation_and_crc_mismatch_are_rejected() {
    let original = encode(&entries()).unwrap();
    for length in [0, 1, 63, original.len() - 1] {
        assert!(Lexicon::from_bytes(original[..length].to_vec()).is_err());
    }

    let mut checksum_corruption = original;
    let last = checksum_corruption.len() - 1;
    checksum_corruption[last] ^= 1;
    assert!(
        Lexicon::from_bytes(checksum_corruption)
            .unwrap_err()
            .to_string()
            .contains("CRC32")
    );
}

#[test]
fn corruption_matrix_rejects_structural_and_semantic_damage() {
    let original = encode(&entries()).unwrap();
    for length in 0..original.len() {
        assert!(
            Lexicon::from_bytes(original[..length].to_vec()).is_err(),
            "truncation at {length} bytes was accepted"
        );
    }

    fn with_u32(original: &[u8], offset: usize, value: u32) -> Vec<u8> {
        let mut damaged = original.to_vec();
        damaged[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        damaged
    }
    fn with_u64(original: &[u8], offset: usize, value: u64) -> Vec<u8> {
        let mut damaged = original.to_vec();
        damaged[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        damaged
    }
    fn rechecksum(damaged: &mut [u8]) {
        let checksum = format_v5::crc32(&damaged[64..]);
        damaged[24..28].copy_from_slice(&checksum.to_le_bytes());
    }

    let mut cases = vec![
        ("magic", {
            let mut value = original.clone();
            value[0] ^= 1;
            value
        }),
        ("version", with_u32(&original, 8, FORMAT_VERSION + 1)),
        ("header-length", with_u32(&original, 12, 63)),
        (
            "declared-file-length",
            with_u64(&original, 16, original.len() as u64 + 1),
        ),
        ("entry-count-zero", with_u32(&original, 28, 0)),
        ("key-count-over-limit", with_u32(&original, 32, u32::MAX)),
        ("syllable-count-zero", with_u32(&original, 36, 0)),
        ("block-count-zero", with_u32(&original, 44, 0)),
        ("syllables-offset", with_u32(&original, 48, 65)),
        ("huffman-offset", with_u32(&original, 52, 64)),
        ("blocks-offset", with_u32(&original, 56, 64)),
        ("block-dir-offset", with_u32(&original, 60, 64)),
        ("trailing-byte", {
            let mut value = original.clone();
            value.push(0);
            value
        }),
    ];

    let huffman_off = u32::from_le_bytes(original[52..56].try_into().unwrap()) as usize;
    let block_dir_off = u32::from_le_bytes(original[60..64].try_into().unwrap()) as usize;
    let mut payload_cases = vec![
        ("invalid-utf8-syllable", {
            let mut value = original.clone();
            value[65] = 0xff;
            value
        }),
        ("huffman-overflow-count", with_u32(&original, huffman_off, 9999)),
        ("block-dir-bad-offset", with_u32(&original, block_dir_off, 999_999)),
    ];
    for (_, value) in &mut payload_cases {
        rechecksum(value);
    }
    cases.extend(payload_cases);

    for (name, damaged) in cases {
        assert!(
            Lexicon::from_bytes(damaged).is_err(),
            "corruption case {name} was accepted"
        );
    }
}

#[test]
fn deterministic_random_bad_inputs_never_panic_or_validate() {
    let mut state = 0x4d59_5df4_d0f3_3173_u64;
    for length in (0..=4096).step_by(17) {
        let mut bytes = vec![0_u8; length];
        for byte in &mut bytes {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            *byte = (state >> 32) as u8;
        }
        assert!(Lexicon::from_bytes(bytes).is_err());
    }
}

#[test]
fn invalid_limits_and_unknown_pinyin_do_not_allocate_unbounded_results() {
    let lexicon = lexicon();
    assert!(lexicon.query("nihao", 0).is_err());
    assert!(lexicon.query("xyz", 5).is_err());
    assert!(lexicon.decode("nihao", 5, MAX_BEAM_WIDTH + 1).is_err());
}

#[test]
fn duplicate_source_rows_keep_the_highest_weight_deterministically() {
    let mut source = entries();
    source.push(SourceEntry {
        term: "先进".to_owned(),
        pinyin: "XIAN-JIN".to_owned(),
        weight: 900.0,
    });
    let lexicon = Lexicon::from_bytes(encode(&source).unwrap()).unwrap();
    let candidate = lexicon
        .query("xianjin", 5)
        .unwrap()
        .into_iter()
        .find(|candidate| candidate.term == "先进")
        .unwrap();
    assert_eq!(candidate.weight, 900.0);
}

#[test]
fn language_guided_recall_keeps_lexical_scores_and_follows_continuations() {
    struct Columns {
        histories: std::cell::RefCell<Vec<String>>,
    }
    impl ContinuationScorer for Columns {
        fn continuation_log_probability(&self, history: &str, text: &str) -> f32 {
            self.histories.borrow_mut().push(history.to_owned());
            match text {
                "列" if history.ends_with('三') => -0.5,
                "散列" => -12.0,
                _ => -2.0 * text.chars().count() as f32,
            }
        }
        fn history_characters(&self) -> usize {
            3
        }
    }
    let entries = [
        ("三", "san", 3_000_000.0),
        ("散", "san", 400_000.0),
        ("散列", "san lie", 5_000.0),
        ("列", "lie", 200_000.0),
        ("汇总", "hui zong", 800.0),
    ]
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    });
    let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
    let plain = lexicon.decode("sanliehuizong", 64, 64).unwrap();
    assert_eq!(plain[0].text, "散列汇总");
    let syllables = ["san", "lie", "hui", "zong"].map(str::to_owned);
    let scorer = Columns {
        histories: std::cell::RefCell::new(Vec::new()),
    };
    let options = LanguageGuidedOptions {
        beam_width: 8,
        edge_limit: 8,
        language_weight: 1.0,
        top_k: 8,
    };
    let guided = lexicon
        .decode_language_guided(&syllables, "把数据的", &scorer, options)
        .unwrap();
    assert_eq!(guided[0].text, "三列汇总");
    let texts = guided
        .iter()
        .map(|r| r.text.clone())
        .collect::<BTreeSet<_>>();
    assert_eq!(texts.len(), guided.len());
    for result in &guided {
        let own = lexicon
            .path_lexical_score(&result.terms, &result.term_pinyin, syllables.len())
            .unwrap()
            .unwrap();
        assert!((own - result.score).abs() < 1e-4, "{}", result.text);
        if let Some(exact) = plain
            .iter()
            .find(|p| p.text == result.text && p.term_pinyin == result.term_pinyin)
        {
            assert!((exact.score - result.score).abs() < 1e-4, "{}", result.text);
        }
    }
    {
        let histories = scorer.histories.borrow();
        assert!(histories.iter().all(|h| h.chars().count() <= 3));
        assert!(histories.iter().any(|h| h == "数据的"));
        assert!(histories.iter().any(|h| h == "据的三"));
    }
    // A zero language weight is the lexical order of the same bounded search.
    let lexical_only = lexicon
        .decode_language_guided(
            &syllables,
            "",
            &scorer,
            LanguageGuidedOptions {
                language_weight: 0.0,
                ..options
            },
        )
        .unwrap();
    assert_eq!(lexical_only[0].text, "散列汇总");
    assert!(
        lexicon
            .path_lexical_score(&["未知".into()], &["wei zhi".into()], 2)
            .unwrap()
            .is_none()
    );
}

#[test]
fn the_standalone_extension_adds_out_of_reach_characters_without_touching_the_ordinary_recall() {
    struct Flat;
    impl ContinuationScorer for Flat {
        fn continuation_log_probability(&self, _history: &str, text: &str) -> f32 {
            -2.0 * text.chars().count() as f32
        }
        fn history_characters(&self) -> usize {
            3
        }
    }
    let entries = [
        ("催化", "cui hua", 49_000.0),
        ("没", "mei", 7_000_000.0),
        ("美", "mei", 1_000_000.0),
        ("梅", "mei", 200_000.0),
        ("酶", "mei", 1_600.0),
        ("没", "mo", 90_000.0),
        ("末", "mo", 80_000.0),
        ("膜", "mo", 5_000.0),
    ]
    .map(|(term, pinyin, weight)| SourceEntry {
        term: term.into(),
        pinyin: pinyin.into(),
        weight,
    });
    let mut lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
    let syllables = ["cui", "hua", "mei"].map(str::to_owned);
    let options = LanguageGuidedOptions {
        beam_width: 8,
        edge_limit: 2,
        language_weight: 1.0,
        top_k: 8,
    };
    let path = |lexicon: &Lexicon, last: &str| {
        lexicon
            .path_lexical_score(&["催化".into(), last.into()], &["cui hua".into(), "mei".into()], 3)
            .unwrap()
            .unwrap()
    };
    let alone = |lexicon: &Lexicon| {
        lexicon
            .path_lexical_score(&["酶".into()], &["mei".into()], 1)
            .unwrap()
            .unwrap()
    };
    let recall = |lexicon: &Lexicon, options: LanguageGuidedOptions| {
        lexicon
            .decode_language_guided(&syllables, "", &Flat, options)
            .unwrap()
            .into_iter()
            .map(|result| (result.text, result.score))
            .collect::<Vec<_>>()
    };
    let texts = |results: &[(String, f32)]| {
        results.iter().map(|(text, _)| text.clone()).collect::<Vec<_>>()
    };
    // As stored: the two heaviest characters of the syllable are the edges; 酶 is out of reach.
    let ordinary = recall(&lexicon, options);
    assert_eq!(texts(&ordinary), ["催化没", "催化美"]);
    let before = ["没", "美", "梅", "酶"].map(|last| path(&lexicon, last));
    let before_alone = alone(&lexicon);

    let character = |weight: f32, change: f32| StandaloneCharacter {
        change,
        weight_ln: weight.ln(),
    };
    let extension = |characters: HashMap<char, StandaloneCharacter>| StandaloneExtension {
        characters,
        reach: 2,
        edges: 1,
        results: 4,
    };
    // 酶 stands alone far more often than its weight says, 梅 a little; 没 has a change too, but it
    // is within reach under `mei`, and what was measured is that entry, not 没 as `mo`.
    lexicon.set_standalone_extension(Some(extension(HashMap::from([
        ('酶', character(1_600.0, 7.0)),
        ('梅', character(200_000.0, 1.0)),
        ('没', character(7_000_000.0, 3.0)),
    ]))));
    let extended = recall(&lexicon, options);
    // The ordinary results are what they were, scores included; the one added edge of the key
    // (the best by changed weight) follows them, weighed with its change.
    assert_eq!(extended[..2], ordinary[..]);
    assert_eq!(texts(&extended), ["催化没", "催化美", "催化酶"]);
    let after = ["没", "美", "梅", "酶"].map(|last| path(&lexicon, last));
    assert_eq!(after[..3], before[..3]);
    assert!((after[3] - before[3] - 7.0).abs() < 1e-4);
    assert!((extended[2].1 - after[3]).abs() < 1e-4);
    // The character as a whole path keeps its weight.
    assert!((alone(&lexicon) - before_alone).abs() < 1e-6);
    // When the ordinary results fill `top_k`, an added path follows them only if it orders above
    // the last of them: with a change of 7 酶 outweighs 美, with a change of 1 it does not.
    let two = LanguageGuidedOptions { top_k: 2, ..options };
    assert_eq!(texts(&recall(&lexicon, two)), ["催化没", "催化美", "催化酶"]);
    lexicon.set_standalone_extension(Some(extension(HashMap::from([(
        '酶',
        character(1_600.0, 1.0),
    )]))));
    assert_eq!(texts(&recall(&lexicon, two)), ["催化没", "催化美"]);
    assert_eq!(texts(&recall(&lexicon, options)), ["催化没", "催化美", "催化酶"]);
    // 没 as `mo` is beyond no reach here, and with a third `mo` entry within reach it still is
    // not the measured entry.
    let mo = lexicon
        .path_lexical_score(&["催化".into(), "膜".into()], &["cui hua".into(), "mo".into()], 3)
        .unwrap()
        .unwrap();
    lexicon.set_standalone_extension(Some(extension(HashMap::from([
        ('膜', character(5_000.0, 3.0)),
        ('没', character(7_000_000.0, 3.0)),
    ]))));
    let with_mo = lexicon
        .path_lexical_score(&["催化".into(), "膜".into()], &["cui hua".into(), "mo".into()], 3)
        .unwrap()
        .unwrap();
    assert!((with_mo - mo - 3.0).abs() < 1e-4);

    // A recall with another edge limit than the extension's reach leaves the extension out.
    let wider = LanguageGuidedOptions {
        edge_limit: 3,
        ..options
    };
    assert_eq!(texts(&recall(&lexicon, wider)), ["催化没", "催化美", "催化梅"]);
    // An entry whose weight is not the one the change was measured against is not added.
    lexicon.set_standalone_extension(Some(extension(HashMap::from([(
        '酶',
        character(1_000_000.0, 7.0),
    )]))));
    assert_eq!(recall(&lexicon, options), ordinary);
    assert_eq!(path(&lexicon, "酶"), before[3]);
    lexicon.set_standalone_extension(None);
    assert_eq!(recall(&lexicon, options), ordinary);
}

#[test]
fn final_syllable_extension_counts_letters_rather_than_apostrophe_bytes() {
    let bytes = encode(&[
        SourceEntry {
            term: "先改装".into(),
            pinyin: "xian gai zhuang".into(),
            weight: 50_000.0,
        },
        SourceEntry {
            term: "先改".into(),
            pinyin: "xian gai".into(),
            weight: 8_000.0,
        },
        SourceEntry {
            term: "猪".into(),
            pinyin: "zhu".into(),
            weight: 500.0,
        },
        SourceEntry {
            term: "相爱".into(),
            pinyin: "xiang ai".into(),
            weight: 60_000.0,
        },
    ])
    .unwrap();
    let lexicon = Lexicon::from_bytes(bytes).unwrap();
    let mut decoder = IncrementalDecoder::default();
    let res = decoder
        .resolve_with_policy(
            &lexicon,
            "xian'gaizhu",
            8,
            8,
            TolerancePolicy::product_default(),
        )
        .unwrap()
        .expect("completion resolution");
    assert_eq!(res.consumed_input_bytes, "xian'gaizhu".len());
    assert_eq!(res.candidates[0].term, "先改装");
}

#[test]
fn t9_resolve_recalls_competing_readings_caozuoxitong_jianpin_and_locked_syllables() {
    let entries = vec![
        SourceEntry { term: "你".into(), pinyin: "ni".into(), weight: 9_500.0 },
        SourceEntry { term: "米".into(), pinyin: "mi".into(), weight: 6_500.0 },
        SourceEntry { term: "好".into(), pinyin: "hao".into(), weight: 9_500.0 },
        SourceEntry { term: "糕".into(), pinyin: "gao".into(), weight: 4_000.0 },
        SourceEntry { term: "你好".into(), pinyin: "ni hao".into(), weight: 90_000.0 },
        SourceEntry { term: "米糕".into(), pinyin: "mi gao".into(), weight: 40_000.0 },
        SourceEntry { term: "世".into(), pinyin: "shi".into(), weight: 8_000.0 },
        SourceEntry { term: "界".into(), pinyin: "jie".into(), weight: 8_000.0 },
        SourceEntry { term: "世界".into(), pinyin: "shi jie".into(), weight: 85_000.0 },
        SourceEntry { term: "操".into(), pinyin: "cao".into(), weight: 4_000.0 },
        SourceEntry { term: "作".into(), pinyin: "zuo".into(), weight: 6_000.0 },
        SourceEntry { term: "系".into(), pinyin: "xi".into(), weight: 5_000.0 },
        SourceEntry { term: "统".into(), pinyin: "tong".into(), weight: 6_000.0 },
        SourceEntry { term: "操作".into(), pinyin: "cao zuo".into(), weight: 60_000.0 },
        SourceEntry { term: "系统".into(), pinyin: "xi tong".into(), weight: 70_000.0 },
        SourceEntry { term: "操作系统".into(), pinyin: "cao zuo xi tong".into(), weight: 95_000.0 },
        // Distractors for 226986948664 (cao=226 -> bao/ban)
        SourceEntry { term: "包".into(), pinyin: "bao".into(), weight: 12_000.0 },
        SourceEntry { term: "半".into(), pinyin: "ban".into(), weight: 11_000.0 },
        SourceEntry { term: "一".into(), pinyin: "yi".into(), weight: 15_000.0 },
        SourceEntry { term: "子".into(), pinyin: "zi".into(), weight: 10_000.0 },
        SourceEntry { term: "输入法".into(), pinyin: "shu ru fa".into(), weight: 80_000.0 },
        SourceEntry { term: "书".into(), pinyin: "shu".into(), weight: 7_000.0 },
        SourceEntry { term: "入".into(), pinyin: "ru".into(), weight: 7_000.0 },
        SourceEntry { term: "法".into(), pinyin: "fa".into(), weight: 8_000.0 },
    ];
    let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
    assert_eq!(
        lexicon
            .v5
            .peek_top_weight(
                lexicon.storage.bytes(),
                &[lexicon.v5.syllable_id("cao").unwrap()],
            )
            .unwrap()
            .map(|(w, _)| w > 3900.0),
        Some(true)
    );

    let w = T9Weights::default();
    let mut decoder = IncrementalDecoder::default();

    // 1) "64426" recalls both 你好 and 米糕 in a single resolve_t9 call, and extends frontier cache.
    let res1 = decoder.resolve_t9(&lexicon, &[], "64426", 16, 16, w).unwrap();
    let cands1 = res1.resolution.as_ref().expect("64426 resolution").candidates.clone();
    assert_eq!(cands1[0].term, "你好");
    assert!(cands1.iter().any(|c| c.term == "米糕"), "{cands1:?}");

    let res_ext = decoder
        .resolve_t9(&lexicon, &[], "64426744543", 16, 16, w)
        .unwrap();
    let cands_ext = res_ext.resolution.as_ref().expect("64426744543").candidates.clone();
    assert_eq!(cands_ext[0].term, "你好世界");
    assert!(!res_ext.prefix_candidates.is_empty());

    // 2) "226986948664" recalls "操作系统" at rank 1 despite higher unigram distractors bao/yi.
    let res_os = decoder
        .resolve_t9(&lexicon, &[], "226986948664", 16, 16, w)
        .unwrap();
    let cands_os = res_os.resolution.as_ref().expect("os resolution").candidates.clone();
    assert_eq!(cands_os[0].term, "操作系统");

    // 3) Jianpin "64" recalls 你/米/你好; "773" recalls 输入法.
    let res_64 = decoder.resolve_t9(&lexicon, &[], "64", 16, 16, w).unwrap();
    let terms_64: Vec<&str> = res_64
        .resolution
        .as_ref()
        .unwrap()
        .candidates
        .iter()
        .map(|c| c.term.as_str())
        .collect();
    assert!(terms_64.contains(&"你"), "{terms_64:?}");
    assert!(terms_64.contains(&"米"), "{terms_64:?}");
    assert!(terms_64.contains(&"你好"), "{terms_64:?}");

    let res_773 = decoder.resolve_t9(&lexicon, &[], "773", 16, 16, w).unwrap();
    assert_eq!(
        res_773.resolution.as_ref().unwrap().candidates[0].term,
        "输入法"
    );

    // 4) Locked syllable ["mi"] + "426" puts 米糕 #1; ["mi", "gao"] + "" resolves 米糕.
    let res_locked = decoder
        .resolve_t9(&lexicon, &["mi".to_owned()], "426", 16, 16, w)
        .unwrap();
    assert_eq!(
        res_locked.resolution.as_ref().unwrap().candidates[0].term,
        "米糕"
    );
    let res_all_locked = decoder
        .resolve_t9(&lexicon, &["mi".to_owned(), "gao".to_owned()], "", 16, 16, w)
        .unwrap();
    assert_eq!(
        res_all_locked.resolution.as_ref().unwrap().candidates[0].term,
        "米糕"
    );
}

#[test]
fn format_v5_rejects_negative_zero_and_hybrid_lm_rejects_corrupt_vocab_bounds() {
    let bad_entries = vec![SourceEntry {
        term: "测".into(),
        pinyin: "ce".into(),
        weight: -0.0_f32,
    }];
    assert!(encode(&bad_entries).is_err());

    let mut bad_lm = vec![0_u8; 64];
    bad_lm[0..8].copy_from_slice(b"CNIMELM1");
    bad_lm[8..12].copy_from_slice(&1_u32.to_le_bytes());
    bad_lm[12..16].copy_from_slice(&64_u32.to_le_bytes());
    bad_lm[24..28].copy_from_slice(&100_000_u32.to_le_bytes()); // exceeds 65_536 vocab cap
    assert!(crate::hybrid_lm::HybridLanguageModel::from_bytes(bad_lm).is_err());
}

#[test]
fn decode_abbreviation_penalizes_repeated_single_char_fragments() {
    let entries = vec![
        SourceEntry { term: "啊".into(), pinyin: "a".into(), weight: 1_000.0 },
        SourceEntry { term: "在".into(), pinyin: "zai".into(), weight: 19_000_000.0 },
        SourceEntry { term: "是".into(), pinyin: "shi".into(), weight: 31_000_000.0 },
        SourceEntry { term: "只是".into(), pinyin: "zhi shi".into(), weight: 400_000.0 },
        SourceEntry { term: "再试试".into(), pinyin: "zai shi shi".into(), weight: 50_000.0 },
    ];
    let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
    let abbr_entries = lex.abbreviation_entries(8, 512, 100.0).unwrap();
    let abbr_lex = Lexicon::from_bytes(encode_v5(&abbr_entries).unwrap()).unwrap();
    let res = abbr_lex.decode_abbreviation("zss", 10, 16).unwrap();
    let zss_pos = res.iter().position(|r| r.text == "再试试").unwrap();
    let bad_pos = res.iter().position(|r| r.text == "在是是").unwrap_or(usize::MAX);
    assert!(
        zss_pos < bad_pos,
        "whole phrase 再试试 must outrank repeated single-char noise 在是是: {res:?}"
    );
}

#[test]
fn monotonic_construction_bonus_covers_all_frames_guards_anti_examples_and_is_prefix_monotonic() {
    let score = |terms: &[&str], readings: &[&str]| {
        monotonic_construction_bonus(terms, readings)
    };

    // Positive frames (F1a..F1d, F2a..F2d, F3)
    assert!((score(&["连", "他", "都", "知道"], &["lian", "ta", "dou", "zhi dao"]) - 4.5).abs() < 1e-6);
    assert!((score(&["非", "去", "不可"], &["fei", "qu", "bu ke"]) - 5.0).abs() < 1e-6);
    assert!((score(&["非得", "去", "不可"], &["fei dei", "qu", "bu ke"]) - 5.0).abs() < 1e-6);
    assert!((score(&["一", "看", "就", "懂", "了"], &["yi", "kan", "jiu", "dong", "le"]) - 3.5).abs() < 1e-6);
    assert!((score(&["越", "说", "越", "离谱"], &["yue", "shuo", "yue", "li pu"]) - 4.5).abs() < 1e-6);
    assert!((score(&["拿", "他", "当", "傻子"], &["na", "ta", "dang", "sha zi"]) - 4.5).abs() < 1e-6);
    assert!((score(&["拿", "我", "开涮"], &["na", "wo", "kai shuan"]) - 4.5).abs() < 1e-6);
    assert!((score(&["把", "门", "关", "上"], &["ba", "men", "guan", "shang"]) - 3.2).abs() < 1e-6);
    assert!((score(&["把", "土", "压实"], &["ba", "tu", "ya shi"]) - 3.2).abs() < 1e-6);
    assert!((score(&["给", "我", "看看"], &["gei", "wo", "kan kan"]) - 2.8).abs() < 1e-6);
    assert!((score(&["往", "桌子", "上", "放"], &["wang", "zhuo zi", "shang", "fang"]) - 3.4).abs() < 1e-6);
    assert!((score(&["好好", "儿"], &["hao hao", "er"]) - 5.8).abs() < 1e-6);
    assert!((score(&["一点", "儿"], &["yi dian", "er"]) - 1.2).abs() < 1e-6);

    // Formal/technical anti-examples MUST score 0.0 (zero false hijacks & G3/SA-04 guards)
    let anti_examples: &[(&[&str], &[&str])] = &[
        (&["那", "我", "先", "走了"], &["na", "wo", "xian", "zou le"]),
        (&["拿", "我", "先", "走了"], &["na", "wo", "xian", "zou le"]),
        (&["拿", "点", "事", "说"], &["na", "dian", "shi", "shuo"]),
        (&["拿", "个", "地方", "开"], &["na", "ge", "di fang", "kai"]),
        (&["那", "个人", "是", "谁"], &["na", "ge ren", "shi", "shei"]),
        (&["那天", "很好"], &["na tian", "hen hao"]),
        (&["跟", "但", "终止", "原因"], &["gen", "dan", "zhong zhi", "yuan yin"]),
        (&["跟单", "终止", "原因"], &["gen dan", "zhong zhi", "yuan yin"]),
        (&["替代", "方案"], &["ti dai", "fang an"]),
        (&["送给", "你", "朋友", "吧"], &["song gei", "ni", "peng you", "ba"]),
        (&["送", "给", "大家", "吧"], &["song", "gei", "da jia", "ba"]),
        (&["过去", "帮", "把", "手", "吧"], &["guo qu", "bang", "ba", "shou", "ba"]),
        (&["过去", "帮", "把", "手", "把"], &["guo qu", "bang", "ba", "shou", "ba"]),
        (&["一", "把", "手", "的"], &["yi", "ba", "shou", "de"]),
        (&["把", "我", "核心", "架构"], &["ba", "wo", "he xin", "jia gou"]),
        (&["把", "空", "项目", "风险"], &["ba", "kong", "xiang mu", "feng xian"]),
        (&["把握", "核心", "架构"], &["ba wo", "he xin", "jia gou"]),
        (&["协会", "儿", "把", "咱", "再", "继续"], &["xie hui", "er", "ba", "zan", "zai", "ji xu"]),
        (&["几把", "椅子", "儿", "一"], &["ji ba", "yi zi", "er", "yi"]),
        (&["连接", "都市"], &["lian jie", "du shi"]),
        (&["连夜", "赶工"], &["lian ye", "gan gong"]),
        (&["非常", "不可思议"], &["fei chang", "bu ke si yi"]),
        (&["一", "个", "就", "是"], &["yi", "ge", "jiu", "shi"]),
        (&["一定", "就", "是"], &["yi ding", "jiu", "shi"]),
        (&["一", "会儿", "就", "来"], &["yi", "hui er", "jiu", "lai"]),
        (&["超越", "越南"], &["chao yue", "yue nan"]),
        (&["往往", "会", "导致"], &["wang wang", "hui", "dao zhi"]),
        (&["朝着", "目标"], &["chao zhe", "mu biao"]),
        (&["总而言之"], &["zong er yan zhi"]),
        (&["显而易见"], &["xian er yi jian"]),
        (&["视而不见"], &["shi er bu jian"]),
        (&["一分为二"], &["yi fen wei er"]),
        (&["而且", "还是"], &["er qie", "hai shi"]),
        (&["而是", "这样"], &["er shi", "zhe yang"]),
        (&["然", "儿"], &["ran", "er"]),
        (&["第", "儿"], &["di", "er"]),
    ];
    for (terms, readings) in anti_examples {
        assert_eq!(
            score(terms, readings),
            0.0,
            "formal anti-example must get 0.0: {terms:?}"
        );
    }

    // Strict prefix monotonicity & exact equivalence with zero-alloc `with_tail`
    let sequences: &[(&[&str], &[&str])] = &[
        (&["别", "拿", "他", "当", "傻子", "看"], &["bie", "na", "ta", "dang", "sha zi", "kan"]),
        (&["连", "把", "门", "关", "上", "都", "忘了"], &["lian", "ba", "men", "guan", "shang", "dou", "wang le"]),
        (&["给", "我", "好好", "儿", "看看"], &["gei", "wo", "hao hao", "er", "kan kan"]),
        (&["一", "看", "就", "懂", "了"], &["yi", "kan", "jiu", "dong", "le"]),
    ];
    for (terms, readings) in sequences {
        let mut prev = 0.0_f32;
        for k in 1..=terms.len() {
            let full = monotonic_construction_bonus(&terms[..k], &readings[..k]);
            let tail = monotonic_construction_bonus_with_tail(
                &terms[..k - 1],
                &readings[..k - 1],
                terms[k - 1],
                readings[k - 1],
            );
            assert!(
                (full - tail).abs() < 1e-6,
                "with_tail mismatch at k={k} for {terms:?}: full={full}, tail={tail}"
            );
            assert!(
                full + 1e-6 >= prev,
                "monotonicity violated at k={k} for {terms:?}: prev={prev}, full={full}"
            );
            assert!(full <= 7.5 + 1e-6, "cap exceeded: {full}");
            prev = full;
        }
    }
}

#[test]
fn in_beam_monotonic_construction_preserves_path_lexical_score_and_incremental_cache_identity() {
    struct FlatScorer;
    impl ContinuationScorer for FlatScorer {
        fn continuation_log_probability(&self, _history: &str, text: &str) -> f32 {
            -1.5 * text.chars().count() as f32
        }
        fn history_characters(&self) -> usize {
            2
        }
    }

    let entries = vec![
        LayeredSourceEntry {
            entry: SourceEntry { term: "拿".into(), pinyin: "na".into(), weight: 80_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "那".into(), pinyin: "na".into(), weight: 300_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "他".into(), pinyin: "ta".into(), weight: 500_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "那他".into(), pinyin: "na ta".into(), weight: 12_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "开涮".into(), pinyin: "kai shuan".into(), weight: 15_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "好好".into(), pinyin: "hao hao".into(), weight: 60_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "儿".into(), pinyin: "er".into(), weight: 50_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "而".into(), pinyin: "er".into(), weight: 300_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "干".into(), pinyin: "gan".into(), weight: 40_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "干".into(), pinyin: "gan".into(), weight: 999_999.0 },
            role: LexiconLayerRole::RecallOnly,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "着".into(), pinyin: "zhe".into(), weight: 120_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "着".into(), pinyin: "zhao".into(), weight: 40_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "着".into(), pinyin: "zhuo".into(), weight: 10_000.0 },
            role: LexiconLayerRole::Trusted,
        },
    ];
    let lexicon = Lexicon::from_bytes(encode_layered(&entries).unwrap()).unwrap();

    // O(1) top_trusted_readings_for_char keeps top-2 trusted readings sorted by weight
    let (readings, cnt) = lexicon.top_trusted_readings_for_char('着').unwrap();
    assert_eq!(cnt, 2);
    assert_eq!(readings[0].0, "zhe");
    assert_eq!(readings[1].0, "zhao");
    assert!(readings[0].1 > readings[1].1);

    // peek_top_weight & single_char_entry_weight
    let (top_w, trusted) = lexicon.peek_top_weight("na").unwrap().unwrap();
    assert!(trusted && top_w > 250_000.0);
    let (na_w, na_top) = lexicon.single_char_entry_weight('拿', "na").unwrap().unwrap();
    assert!(na_w < 0.85 * na_top);

    // 5-way score identity (< 1e-6): plain decode, incremental cache (append+backspace),
    // decode_language_guided, compose_exact_path, and path_lexical_score
    let full_input = "natakaishuan";
    let syls: Vec<String> = ["na", "ta", "kai", "shuan"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let plain = lexicon.decode(full_input, 16, 32).unwrap();
    let guided = lexicon
        .decode_language_guided(
            &syls,
            "",
            &FlatScorer,
            LanguageGuidedOptions {
                beam_width: 16,
                edge_limit: 12,
                language_weight: 0.9,
                top_k: 8,
            },
        )
        .unwrap();

    let mut inc = IncrementalDecoder::default();
    let mut last_inc = None;
    for end in 1..=full_input.len() {
        last_inc = inc.resolve(&lexicon, &full_input[..end], 16, 32).unwrap();
    }
    // Append extra then backspace to verify PathDecodeCache prefix reuse
    let _ = inc
        .resolve(&lexicon, "natakaishuaner", 16, 32)
        .unwrap();
    let after_bs = inc.resolve(&lexicon, full_input, 16, 32).unwrap().unwrap();
    let inc_res = last_inc.unwrap();
    assert_eq!(inc_res.candidates.len(), after_bs.candidates.len());

    for res in plain.iter().chain(&guided) {
        let own = lexicon
            .path_lexical_score(&res.terms, &res.term_pinyin, syls.len())
            .unwrap()
            .unwrap();
        assert!(
            (own - res.score).abs() < 1e-6,
            "score identity drift for {}: own={own}, res={}",
            res.text,
            res.score
        );
    }

    let composed = lexicon
        .compose_exact_path(
            &["拿".into(), "他".into(), "开涮".into()],
            &["na".into(), "ta".into(), "kai shuan".into()],
        )
        .unwrap()
        .unwrap();
    let own_composed = lexicon
        .path_lexical_score(&composed.terms, &composed.term_pinyin, syls.len())
        .unwrap()
        .unwrap();
    assert!(
        (composed.weight - own_composed).abs() < 1e-6,
        "compose_exact_path drift: composed={}, own={own_composed}",
        composed.weight
    );
    for (a, b) in inc_res.candidates.iter().zip(&after_bs.candidates) {
        assert_eq!(a.term, b.term);
        assert!((a.weight - b.weight).abs() < 1e-6);
    }

    // Zero-allocation hot-loop latency bound for monotonic_construction_bonus_with_tail
    let pref_t = ["别", "拿", "他", "当", "傻子"];
    let pref_r = ["bie", "na", "ta", "dang", "sha zi"];
    let start = std::time::Instant::now();
    let mut acc = 0.0_f32;
    for _ in 0..2_000 {
        acc += monotonic_construction_bonus_with_tail(&pref_t, &pref_r, "看", "kan");
    }
    let elapsed_ms = start.elapsed().as_secs_f64() * 1_000.0;
    assert!(acc > 0.0);
    assert!(
        elapsed_ms < 50.0,
        "2000 zero-alloc bonus evaluations took too long: {elapsed_ms:.2} ms"
    );
}

#[test]
fn round3_f1d_yue_lexicalized_leg_f2c_role_nouns_and_selectable_recall_only_compose() {
    struct FlatScorer;
    impl ContinuationScorer for FlatScorer {
        fn continuation_log_probability(&self, _history: &str, text: &str) -> f32 {
            -1.5 * text.chars().count() as f32
        }
        fn history_characters(&self) -> usize {
            3
        }
    }

    // A2.2: F1d `越X ... 越` lexicalized leg symmetry + proper-noun guards + monotonicity
    let yue_lex_t = ["越想", "这件事", "越", "憋屈"];
    let yue_lex_r = ["yue xiang", "zhe jian shi", "yue", "bie qu"];
    let mut prev_b = 0.0_f32;
    for end in 1..=yue_lex_t.len() {
        let cur = monotonic_construction_bonus_with_tail(
            &yue_lex_t[..end - 1],
            &yue_lex_r[..end - 1],
            yue_lex_t[end - 1],
            yue_lex_r[end - 1],
        );
        assert!(cur >= prev_b, "F1d lexicalized leg must be prefix-monotonic");
        prev_b = cur;
    }
    assert!((prev_b - 4.5).abs() < 1e-6, "expected symmetric +4.5 for 越想…越, got {prev_b}");

    // Two single-char `越` keeps +4.5
    let yue_single = monotonic_construction_bonus(
        &["越", "想", "越", "憋屈"],
        &["yue", "xiang", "yue", "bie qu"],
    );
    assert!((yue_single - 4.5).abs() < 1e-6);

    // Proper nouns / excluded `越X` compounds must NOT trigger F1d
    for (bad_word, bad_py) in [
        ("越南", "yue nan"),
        ("越剧", "yue ju"),
        ("越狱", "yue yu"),
        ("越野", "yue ye"),
        ("越权", "yue quan"),
        ("越界", "yue jie"),
    ] {
        let b = monotonic_construction_bonus(
            &[bad_word, "后", "越", "慌"],
            &[bad_py, "hou", "yue", "huang"],
        );
        assert_eq!(b, 0.0, "{bad_word} must not trigger F1d");
    }

    // A5.3: F2c human role nouns (`新同事`, `老实人`) trigger +2.8 while homophone `心同时` does not
    assert!(
        (monotonic_construction_bonus(
            &["给", "新同事", "写报告"],
            &["gei", "xin tong shi", "xie bao gao"],
        ) - 2.8)
            .abs()
            < 1e-6
    );
    assert!(
        (monotonic_construction_bonus(
            &["给", "老实人", "安排"],
            &["gei", "lao shi ren", "an pai"],
        ) - 2.8)
            .abs()
            < 1e-6
    );
    assert_eq!(
        monotonic_construction_bonus(
            &["给", "心同时", "写报告"],
            &["gei", "xin tong shi", "xie bao gao"],
        ),
        0.0
    );

    // A3.1: `compose_selectable_path_with_min_syls` admits high-weight RecallOnly multi-syl words
    // while keeping `compose_exact_path` trusted-only and rejecting low-weight/1-syl RecallOnly.
    let entries = vec![
        LayeredSourceEntry {
            entry: SourceEntry { term: "别".into(), pinyin: "bie".into(), weight: 500_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "莫及".into(), pinyin: "mo ji".into(), weight: 3_388.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "磨叽".into(), pinyin: "mo ji".into(), weight: 9_999.0 },
            role: LexiconLayerRole::RecallOnly,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "末级".into(), pinyin: "mo ji".into(), weight: 800.0 },
            role: LexiconLayerRole::RecallOnly,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "叻".into(), pinyin: "le".into(), weight: 99_999.0 },
            role: LexiconLayerRole::RecallOnly,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "了".into(), pinyin: "le".into(), weight: 5_000_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "越想".into(), pinyin: "yue xiang".into(), weight: 30_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "越".into(), pinyin: "yue".into(), weight: 400_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "想".into(), pinyin: "xiang".into(), weight: 800_000.0 },
            role: LexiconLayerRole::Trusted,
        },
        LayeredSourceEntry {
            entry: SourceEntry { term: "憋屈".into(), pinyin: "bie qu".into(), weight: 12_000.0 },
            role: LexiconLayerRole::Trusted,
        },
    ];
    let lexicon = Lexicon::from_bytes(encode_layered(&entries).unwrap()).unwrap();

    // `compose_exact_path` still rejects RecallOnly `"磨叽"`
    assert!(
        lexicon
            .compose_exact_path(
                &["别".into(), "磨叽".into(), "了".into()],
                &["bie".into(), "mo ji".into(), "le".into()],
            )
            .unwrap()
            .is_none()
    );
    // `compose_selectable_path_with_min_syls` accepts `"磨叽"` (`9_999.0 >= 1_500.0`)
    let selectable = lexicon
        .compose_selectable_path_with_min_syls(
            &["别".into(), "磨叽".into(), "了".into()],
            &["bie".into(), "mo ji".into(), "le".into()],
            4,
            1_500.0,
        )
        .unwrap()
        .expect("RecallOnly 2-syl word above floor must be selectable");
    assert_eq!(selectable.term, "别磨叽了");
    assert_eq!(selectable.source_role, LexiconLayerRole::RecallOnly);
    assert_eq!(selectable.lexical_coverage.covered_syllables, 2);

    // Rejects RecallOnly 2-syl word below floor (`800.0 < 1_500.0`)
    assert!(
        lexicon
            .compose_selectable_path_with_min_syls(
                &["别".into(), "末级".into(), "了".into()],
                &["bie".into(), "mo ji".into(), "le".into()],
                4,
                1_500.0,
            )
            .unwrap()
            .is_none()
    );
    // Rejects RecallOnly 1-syl char regardless of weight
    assert!(
        lexicon
            .compose_selectable_path_with_min_syls(
                &["别".into(), "莫及".into(), "叻".into()],
                &["bie".into(), "mo ji".into(), "le".into()],
                4,
                1_500.0,
            )
            .unwrap()
            .is_none()
    );

    // `decode_language_guided` counts selectable RecallOnly multi-syllable words in
    // `lexical_coverage` while preserving `trusted_lexical_coverage` strictly for
    // `trusted_for_correction` entries (docs/170 §5.2 L4 / §8.2 A3).
    let guided_moji = lexicon
        .decode_language_guided(
            &["bie".into(), "mo".into(), "ji".into(), "le".into()],
            "",
            &FlatScorer,
            LanguageGuidedOptions {
                beam_width: 8,
                edge_limit: 8,
                language_weight: 0.9,
                top_k: 4,
            },
        )
        .unwrap();
    let moji_res = guided_moji
        .iter()
        .find(|r| r.text == "别磨叽了")
        .expect("decode_language_guided must recall high-weight RecallOnly word 磨叽");
    assert_eq!(moji_res.lexical_coverage.covered_syllables, 2);
    assert_eq!(moji_res.trusted_lexical_coverage.covered_syllables, 0);

    // P0 #1: F2a must NOT hijack everyday `那<Pron>...` predicates and must differentiate
    // 2-char `拿<Pron>` (+1.2) from single-char `拿` (+4.5) on genuine disposal pivots.
    let f2a_non_disposal_cases: &[(&[&str], &[&str])] = &[
        (&["拿他", "去了"], &["na ta", "qu le"]),
        (&["拿他", "没来"], &["na ta", "mei lai"]),
        (&["拿他", "怎么办"], &["na ta", "zen me ban"]),
        (&["拿他", "怎么了"], &["na ta", "zen me le"]),
        (&["拿他", "无所谓"], &["na ta", "wu suo wei"]),
        (&["拿他", "出来了"], &["na ta", "chu lai le"]),
        (&["拿他", "当然"], &["na ta", "dang ran"]),
        (&["拿他", "开始了"], &["na ta", "kai shi le"]),
        (&["拿我", "办证"], &["na wo", "ban zheng"]),
        (&["拿他", "作业"], &["na ta", "zuo ye"]),
        (&["拿他", "试过", "了"], &["na ta", "shi guo", "le"]),
        (&["拿", "他", "去", "了"], &["na", "ta", "qu", "le"]),
        (&["拿", "他", "当然"], &["na", "ta", "dang ran"]),
    ];
    for (terms, readings) in f2a_non_disposal_cases {
        assert_eq!(
            monotonic_construction_bonus(terms, readings),
            0.0,
            "everyday non-disposal predicate {:?} must get 0.0 F2a bonus",
            terms
        );
    }
    assert!(
        (monotonic_construction_bonus(
            &["拿他", "一点", "办法", "没有"],
            &["na ta", "yi dian", "ban fa", "mei you"],
        ) - 2.8)
            .abs()
            < 1e-6,
        "2-char 拿他 with genuine helplessness frame must receive calibrated +2.8"
    );
    assert!(
        (monotonic_construction_bonus(
            &["拿", "他", "一点", "办法", "没有"],
            &["na", "ta", "yi dian", "ban fa", "mei you"],
        ) - 4.5)
            .abs()
            < 1e-6,
        "1-char 拿 with genuine helplessness frame must receive +4.5"
    );
    assert!(
        (monotonic_construction_bonus(
            &["别", "拿我", "开玩笑"],
            &["bie", "na wo", "kai wan xiao"],
        ) - 2.8)
            .abs()
            < 1e-6,
        "2-char 拿我 with genuine disposal pivot 开玩笑 must receive calibrated +2.8"
    );
    assert!(
        (monotonic_construction_bonus(
            &["拿", "别人", "开涮"],
            &["na", "bie ren", "kai shuan"],
        ) - 4.5)
            .abs()
            < 1e-6,
        "1-char 拿 with genuine disposal pivot 开涮 must receive +4.5"
    );

    // 5-way score identity (< 1e-6) with lexicalized F1d `越想越憋屈`
    let syls: Vec<String> = ["yue", "xiang", "yue", "bie", "qu"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let plain = lexicon.decode("yuexiangyuebiequ", 16, 32).unwrap();
    let guided = lexicon
        .decode_language_guided(
            &syls,
            "",
            &FlatScorer,
            LanguageGuidedOptions {
                beam_width: 16,
                edge_limit: 12,
                language_weight: 0.9,
                top_k: 8,
            },
        )
        .unwrap();
    let mut inc = IncrementalDecoder::default();
    let mut last_inc = None;
    for end in 1..="yuexiangyuebiequ".len() {
        last_inc = inc
            .resolve(&lexicon, &"yuexiangyuebiequ"[..end], 16, 32)
            .unwrap();
    }
    let inc_res = last_inc.unwrap();
    for res in plain.iter().chain(&guided) {
        let own = lexicon
            .path_lexical_score(&res.terms, &res.term_pinyin, syls.len())
            .unwrap()
            .unwrap();
        assert!((own - res.score).abs() < 1e-6, "drift for {}", res.text);
    }
    for cand in &inc_res.candidates {
        let own = lexicon
            .path_lexical_score(&cand.terms, &cand.term_pinyin, syls.len())
            .unwrap()
            .unwrap();
        assert!((own - cand.weight).abs() < 1e-6, "inc drift for {}", cand.term);
    }
}

#[test]
fn round5_s2_s4_s5_erhua_two_char_stems_na_pronoun_f2a_and_lm_helpers() {
    // S2.3: F3 allows general 2-char erhua stems (`聊天儿`, `门口儿`, `歇会儿`) while blocking
    // non-deictic `*X会儿` (`协会儿`, `社会儿`) and `*X子儿` (`椅子儿`).
    assert!(
        (monotonic_construction_bonus(&["聊天", "儿"], &["liao tian", "er"]) - 1.2).abs() < 1e-6
    );
    assert!(
        (monotonic_construction_bonus(&["门口", "儿"], &["men kou", "er"]) - 1.2).abs() < 1e-6
    );
    assert!(
        (monotonic_construction_bonus(&["歇会", "儿"], &["xie hui", "er"]) - 1.2).abs() < 1e-6
    );
    assert_eq!(
        monotonic_construction_bonus(&["协会", "儿"], &["xie hui", "er"]),
        0.0
    );
    assert_eq!(
        monotonic_construction_bonus(&["社会", "儿"], &["she hui", "er"]),
        0.0
    );
    assert_eq!(
        monotonic_construction_bonus(&["椅子", "儿"], &["yi zi", "er"]),
        0.0
    );

    // S5.1: F2a matches 2-char lexicalized `拿<Pron>` (`拿他/拿我`) with prefix monotonicity
    // while keeping formal/non-pivot `那我先走了` / `那咱就这么定` at 0.0.
    let na_t = ["拿他", "一点", "办法", "没有"];
    let na_r = ["na ta", "yi dian", "ban fa", "mei you"];
    let mut prev = 0.0_f32;
    for end in 1..=na_t.len() {
        let cur = monotonic_construction_bonus_with_tail(
            &na_t[..end - 1],
            &na_r[..end - 1],
            na_t[end - 1],
            na_r[end - 1],
        );
        assert!(cur >= prev, "2-char F2a must be prefix-monotonic");
        prev = cur;
    }
    assert!((prev - 2.8).abs() < 1e-6);
    assert!(
        (monotonic_construction_bonus(&["拿我", "开玩笑"], &["na wo", "kai wan xiao"]) - 2.8).abs()
            < 1e-6
    );
    assert_eq!(
        monotonic_construction_bonus(&["那我", "先", "走了"], &["na wo", "xian", "zou le"]),
        0.0
    );
    assert_eq!(
        monotonic_construction_bonus(&["那咱", "就", "这么定"], &["na zan", "jiu", "zhe me ding"]),
        0.0
    );

    // 5-way score identity (< 1e-6) for 2-char `拿他` F2a construction
    struct FlatScorer;
    impl ContinuationScorer for FlatScorer {
        fn continuation_log_probability(&self, _history: &str, text: &str) -> f32 {
            -1.5 * text.chars().count() as f32
        }
        fn history_characters(&self) -> usize {
            3
        }
    }
    let entries = vec![
        SourceEntry { term: "拿他".into(), pinyin: "na ta".into(), weight: 17_115.0 },
        SourceEntry { term: "那他".into(), pinyin: "na ta".into(), weight: 19_850.0 },
        SourceEntry { term: "一点".into(), pinyin: "yi dian".into(), weight: 200_000.0 },
        SourceEntry { term: "办法".into(), pinyin: "ban fa".into(), weight: 180_000.0 },
        SourceEntry { term: "没有".into(), pinyin: "mei you".into(), weight: 400_000.0 },
    ];
    let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
    let syls: Vec<String> = ["na", "ta", "yi", "dian", "ban", "fa", "mei", "you"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let plain = lexicon.decode("natayidianbanfameiyou", 16, 32).unwrap();
    let guided = lexicon
        .decode_language_guided(
            &syls,
            "",
            &FlatScorer,
            LanguageGuidedOptions {
                beam_width: 16,
                edge_limit: 12,
                language_weight: 0.9,
                top_k: 8,
            },
        )
        .unwrap();
    for res in plain.iter().chain(&guided) {
        let own = lexicon
            .path_lexical_score(&res.terms, &res.term_pinyin, syls.len())
            .unwrap()
            .unwrap();
        assert!((own - res.score).abs() < 1e-6, "drift for {}", res.text);
    }
}

#[test]
fn zero_edit_double_consonant_boundary_blocks_extra_letter_hijack_while_preserving_vowel_repeats() {
    let entries = vec![
        // Double-consonant 0-edit boundary (`zhong gou`) vs ExtraLetter trap (`zhong ou`)
        SourceEntry { term: "中".into(), pinyin: "zhong".into(), weight: 500_000.0 },
        SourceEntry { term: "构".into(), pinyin: "gou".into(), weight: 80_000.0 },
        SourceEntry { term: "重".into(), pinyin: "zhong".into(), weight: 300_000.0 },
        SourceEntry { term: "购".into(), pinyin: "gou".into(), weight: 120_000.0 },
        SourceEntry { term: "欧".into(), pinyin: "ou".into(), weight: 60_000.0 },
        SourceEntry { term: "中欧".into(), pinyin: "zhong ou".into(), weight: 18_500.0 },
        // Double-consonant `fan nao` vs `fan ao`
        SourceEntry { term: "烦".into(), pinyin: "fan".into(), weight: 120_000.0 },
        SourceEntry { term: "恼".into(), pinyin: "nao".into(), weight: 90_000.0 },
        SourceEntry { term: "反".into(), pinyin: "fan".into(), weight: 200_000.0 },
        SourceEntry { term: "奥".into(), pinyin: "ao".into(), weight: 90_000.0 },
        SourceEntry { term: "反奥".into(), pinyin: "fan ao".into(), weight: 25_000.0 },
        // Vowel repeat on 0-edit segmentable input (`di|ba|a|tiao` -> `di|ba|tiao`,
        // `zhe|eng|shi|ci` -> `zheng|shi|ci`)
        SourceEntry { term: "第".into(), pinyin: "di".into(), weight: 200_000.0 },
        SourceEntry { term: "八".into(), pinyin: "ba".into(), weight: 200_000.0 },
        SourceEntry { term: "啊".into(), pinyin: "a".into(), weight: 200_000.0 },
        SourceEntry { term: "条".into(), pinyin: "tiao".into(), weight: 200_000.0 },
        SourceEntry { term: "第八".into(), pinyin: "di ba".into(), weight: 300_000.0 },
        SourceEntry { term: "提奥".into(), pinyin: "ti ao".into(), weight: 20_000.0 },
        SourceEntry { term: "第八条".into(), pinyin: "di ba tiao".into(), weight: 255_840.0 },
        SourceEntry { term: "这".into(), pinyin: "zhe".into(), weight: 600_000.0 },
        SourceEntry { term: "嗯".into(), pinyin: "eng".into(), weight: 20_000.0 },
        SourceEntry { term: "是".into(), pinyin: "shi".into(), weight: 500_000.0 },
        SourceEntry { term: "此".into(), pinyin: "ci".into(), weight: 150_000.0 },
        SourceEntry { term: "正是".into(), pinyin: "zheng shi".into(), weight: 350_000.0 },
        // Vowel repeat on non-0-edit input (`jiuushizheyang`, `azhejiuushi`)
        SourceEntry { term: "就是".into(), pinyin: "jiu shi".into(), weight: 800_000.0 },
        SourceEntry { term: "这样".into(), pinyin: "zhe yang".into(), weight: 700_000.0 },
        SourceEntry { term: "就是这样".into(), pinyin: "jiu shi zhe yang".into(), weight: 400_000.0 },
        SourceEntry { term: "啊".into(), pinyin: "a".into(), weight: 200_000.0 },
        SourceEntry { term: "这".into(), pinyin: "zhe".into(), weight: 600_000.0 },
        // Bounded final missing-letter completion (`duoshaopi` -> `多少票`)
        SourceEntry { term: "多少".into(), pinyin: "duo shao".into(), weight: 500_000.0 },
        SourceEntry { term: "票".into(), pinyin: "piao".into(), weight: 150_000.0 },
        SourceEntry { term: "批".into(), pinyin: "pi".into(), weight: 80_000.0 },
        SourceEntry { term: "多少票".into(), pinyin: "duo shao piao".into(), weight: 20_000.0 },
    ];
    let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
    let policy = TolerancePolicy::joint_v1();

    // 1. Positive: `zhonggou` must NOT be hijacked by ExtraLetter `中欧` (`zhong ou`).
    let mut resolver = IncrementalDecoder::default();
    let zhonggou = resolver
        .resolve_with_policy(&lexicon, "zhonggou", 8, 16, policy)
        .unwrap()
        .unwrap();
    assert_eq!(zhonggou.correction_count, 0);
    assert_ne!(zhonggou.candidates[0].term, "中欧");
    assert_eq!(zhonggou.candidates[0].pinyin, "zhong gou");

    // 2. Positive: `fannao` must NOT be hijacked by ExtraLetter `反奥` (`fan ao`).
    let mut resolver_fn = IncrementalDecoder::default();
    let fannao = resolver_fn
        .resolve_with_policy(&lexicon, "fannao", 8, 16, policy)
        .unwrap()
        .unwrap();
    assert_eq!(fannao.correction_count, 0);
    assert_ne!(fannao.candidates[0].term, "反奥");

    // 3. Negative protection: 0-edit vowel repeat `dibaatiao` (`di|ba|a|tiao` -> `di|ba|tiao`) still rescues `第八条`
    //    and `zheengshici` (`zhe|eng|shi|ci` -> `zheng|shi|ci`) rescues `正是此`.
    let mut resolver_vowel = IncrementalDecoder::default();
    let dibaatiao = resolver_vowel
        .resolve_with_policy(&lexicon, "dibaatiao", 8, 16, policy)
        .unwrap()
        .unwrap();
    assert_eq!(dibaatiao.candidates[0].term, "第八条");

    let mut resolver_zsc = IncrementalDecoder::default();
    let zheengshici = resolver_zsc
        .resolve_with_policy(&lexicon, "zheengshici", 8, 16, policy)
        .unwrap()
        .unwrap();
    assert_eq!(zheengshici.candidates[0].term, "正是此");

    // 4. Negative protection: non-0-edit vowel repeat `jiuushizheyang` still rescues `就是这样`.
    let mut resolver_jiu = IncrementalDecoder::default();
    let jiu = resolver_jiu
        .resolve_with_policy(&lexicon, "jiuushizheyang", 8, 16, policy)
        .unwrap()
        .unwrap();
    assert_eq!(jiu.candidates[0].term, "就是这样");

    // 5. Negative protection: bounded final missing-letter (`duoshaopi` -> `多少票`) still works.
    let mut resolver_miss = IncrementalDecoder::default();
    let miss = resolver_miss
        .resolve_with_policy(&lexicon, "duoshaopi", 8, 16, policy)
        .unwrap()
        .unwrap();
    assert_eq!(miss.candidates[0].term, "多少票");

    // 6. Scale alignment: ExtraLetter `(Exact, Decoded)` uses unified `base_log_score()`.
    let exact_decoded = CandidateResolution {
        kind: CandidateResolutionKind::Decoded,
        consumed_input_bytes: 8,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
        candidates: vec![Candidate {
            stable_id: 1,
            term: "中购".into(),
            pinyin: "zhong gou".into(),
            weight: 4.5,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: 0,
                total_syllables: 2,
            },
            terms: vec!["中".into(), "购".into()],
            term_pinyin: vec!["zhong".into(), "gou".into()],
        }],
    };
    let extra_exact = CandidateResolution {
        kind: CandidateResolutionKind::Exact,
        consumed_input_bytes: 8,
        correction: Some(ime_pinyin::PinyinCorrection {
            kind: CorrectionKind::ExtraLetter,
            input_start: 0,
            input_end: 6,
            typed: "zhongg".into(),
            corrected_syllable: "zhong".into(),
            cost: CorrectionKind::ExtraLetter.cost(),
        }),
        correction_cost: CorrectionKind::ExtraLetter.cost(),
        correction_count: 1,
        candidates: vec![Candidate {
            stable_id: 2,
            term: "中欧".into(),
            pinyin: "zhong ou".into(),
            weight: 18_500.0, // base_log_score = ln(18500) + 8 - 12 = 5.825; 5.825 - 1.8 = 4.025 < 4.5 + 0.5
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 2,
            },
            terms: vec!["中欧".into()],
            term_pinyin: vec!["zhong ou".into()],
        }],
    };
    assert!(
        !corrected_beats_exact(&extra_exact, &exact_decoded),
        "ExtraLetter must compare on unified base_log_score scale without 4.0-nat frequency bias"
    );
}

#[test]
fn lattice_suppresses_positive_transition_farming_when_shattering_trusted_two_char_word() {
    struct StaticBoostModel;
    impl WordTransitionModel for StaticBoostModel {
        fn bonus(&self, previous: &str, next: &str) -> f32 {
            match (previous, next) {
                ("方", "案") | ("系", "统") | ("甲", "乙") => 3.0,
                _ => 0.0,
            }
        }
        fn minimum_input_bytes(&self) -> usize {
            1
        }
        fn supports_signed_transition(&self) -> bool {
            true
        }
        fn transition_score(&self, _prev2: Option<&str>, prev1: Option<&str>, next: &str) -> f32 {
            prev1.map_or(0.0, |p| self.bonus(p, next))
        }
    }

    let entries = vec![
        SourceEntry { term: "方".into(), pinyin: "fang".into(), weight: 500_000.0 },
        SourceEntry { term: "案".into(), pinyin: "an".into(), weight: 500_000.0 },
        SourceEntry { term: "方案".into(), pinyin: "fang an".into(), weight: 120_000.0 },
        SourceEntry { term: "系".into(), pinyin: "xi".into(), weight: 500_000.0 },
        SourceEntry { term: "统".into(), pinyin: "tong".into(), weight: 500_000.0 },
        SourceEntry { term: "系统".into(), pinyin: "xi tong".into(), weight: 120_000.0 },
        SourceEntry { term: "甲".into(), pinyin: "jia".into(), weight: 100_000.0 },
        SourceEntry { term: "乙".into(), pinyin: "yi".into(), weight: 100_000.0 },
        SourceEntry { term: "丙".into(), pinyin: "jia".into(), weight: 120_000.0 },
    ];
    let mut lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
    lexicon.set_word_transition_model(Arc::new(StaticBoostModel));

    let mut dec = IncrementalDecoder::default();
    let res = dec
        .resolve(&lexicon, "fanganxitong", 8, 16)
        .expect("resolve")
        .expect("candidates");
    assert_eq!(res.candidates[0].term, "方案系统");
    assert_eq!(
        res.candidates[0].terms,
        vec!["方案", "系统"],
        "intact Trusted 2-char words must beat 1+1 shatter farming"
    );

    // When NO intact Trusted 2-char word exists (`jia yi` has only single chars),
    // positive 1+1 transition bonus remains active (`甲|乙` beats higher-unigram `丙|乙`).
    let mut dec2 = IncrementalDecoder::default();
    let res2 = dec2
        .resolve(&lexicon, "jiayi", 8, 16)
        .expect("resolve")
        .expect("candidates");
    assert_eq!(
        res2.candidates[0].term, "甲乙",
        "1+1 transition bonus must remain active when no intact 2-char Trusted entry exists"
    );
}
