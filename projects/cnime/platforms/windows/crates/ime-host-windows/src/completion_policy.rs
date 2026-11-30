//! Presentation uses input coverage, prediction and lexical origin as separate facts.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputMatch {
    Typed,
    Predicted { added: usize },
    Partial,
    Unverified,
}

fn input_match(raw: &str, choice: &ProductDecodeCandidate) -> InputMatch {
    if choice.consumed_input_bytes < raw.len() {
        return InputMatch::Partial;
    }
    if choice.consumed_input_bytes != raw.len() {
        return InputMatch::Unverified;
    }
    let reading = choice.candidate.pinyin.replace(' ', "");
    if reading == raw {
        InputMatch::Typed
    } else if reading.starts_with(raw) {
        InputMatch::Predicted {
            added: reading.len() - raw.len(),
        }
    } else {
        InputMatch::Unverified
    }
}

fn intact_tail(candidate: &Candidate) -> bool {
    candidate.source_role.is_trusted()
        && candidate.terms.len() >= 2
        && candidate.terms.len() == candidate.term_pinyin.len()
        && candidate.terms.concat() == candidate.term
        && candidate.term_pinyin.join(" ") == candidate.pinyin
        && candidate
            .term_pinyin
            .last()
            .is_some_and(|p| p.split_ascii_whitespace().count() >= 2)
        && candidate.lexical_coverage.covered_syllables + 1
            >= candidate.lexical_coverage.total_syllables
}

fn trusted_typed_tail(lexicon: &Lexicon, candidate: &Candidate) -> io::Result<bool> {
    if !intact_tail(candidate) {
        return Ok(false);
    }
    let word = candidate.terms.last().expect("intact tail");
    let reading = candidate.term_pinyin.last().expect("intact reading");
    let entries = lexicon.query_dictionary_key(reading, 16)?;
    let trusted = entries
        .iter()
        .any(|entry| entry.term == *word && entry.source_role.is_trusted());
    if std::env::var_os("CNIME_TRACE_DECODE").is_some() {
        eprintln!(
            "trace=completion_typed_anchor word={word} trusted={trusted} role={:?}",
            entries
                .iter()
                .find(|e| e.term == *word)
                .map(|e| e.source_role)
        );
    }
    Ok(trusted)
}

const CONTEXT_COMPLETION_LANGUAGE_WEIGHT: f64 = 0.75;
const CONTEXT_COMPLETION_ADDED_COST: f64 = 0.25;
const CONTEXT_COMPLETION_PROMOTE_MARGIN: f64 = 1.5;
const CONTEXT_COMPLETION_MAX_WEIGHT_GAP: f64 = 6.0;
const CONTEXT_COMPLETION_SCAN_LIMIT: usize = 16;

/// Promotes a contextually fitting `LexiconFrequency` direct-word completion to `#1`
/// when `context_has_han_tail` holds and its combined lexical + 4-gram score beats the
/// unconditional head by `CONTEXT_COMPLETION_PROMOTE_MARGIN`, preserving order of rows `1..k`.
pub(super) fn promote_direct_completion_by_context(
    raw: &str,
    choices: &mut [ProductDecodeCandidate],
    mut score_context: impl FnMut(&str) -> (f64, usize),
) -> bool {
    let complete_count = choices
        .iter()
        .take_while(|c| matches!(input_match(raw, c), InputMatch::Typed | InputMatch::Predicted { .. }))
        .count();
    if complete_count < 2
        || choices[0].candidate.score_kind != ime_lexicon::CandidateScoreKind::LexiconFrequency
        || matches!(input_match(raw, &choices[0]), InputMatch::Typed)
    {
        return false;
    }
    let added_bytes = |c: &ProductDecodeCandidate| match input_match(raw, c) {
        InputMatch::Predicted { added } => added as f64,
        _ => 0.0,
    };
    // A head the model cannot score (史蒂夫·乔布斯) is no weaker for it: the unknown-character
    // floor only keeps comparisons finite (character_language.rs; docs/155 review).
    let (lp0, unk0) = score_context(&choices[0].candidate.term);
    if unk0 > 0 || !lp0.is_finite() {
        return false;
    }
    let base0 = choices[0].candidate.base_log_score();
    let score0 = base0
        + CONTEXT_COMPLETION_LANGUAGE_WEIGHT * lp0
        - CONTEXT_COMPLETION_ADDED_COST * added_bytes(&choices[0]);
    let mut best: Option<(usize, f64)> = None;
    for (idx, choice) in choices
        .iter()
        .enumerate()
        .take(complete_count.min(CONTEXT_COMPLETION_SCAN_LIMIT))
        .skip(1)
    {
        if choice.candidate.score_kind != ime_lexicon::CandidateScoreKind::LexiconFrequency {
            continue;
        }
        let base_j = choice.candidate.base_log_score();
        if base0 - base_j > CONTEXT_COMPLETION_MAX_WEIGHT_GAP {
            continue;
        }
        let (lp_j, unk_j) = score_context(&choice.candidate.term);
        if unk_j > 0 || !lp_j.is_finite() {
            continue;
        }
        let score_j = base_j
            + CONTEXT_COMPLETION_LANGUAGE_WEIGHT * lp_j
            - CONTEXT_COMPLETION_ADDED_COST * added_bytes(choice);
        if score_j - score0 >= CONTEXT_COMPLETION_PROMOTE_MARGIN
            && best.is_none_or(|(_, best_score)| score_j > best_score)
        {
            best = Some((idx, score_j));
        }
    }
    if let Some((best_idx, _)) = best {
        choices[..=best_idx].rotate_right(1);
        true
    } else {
        false
    }
}

#[cfg(test)]
pub(super) fn apply(
    lexicon: &Lexicon,
    raw: &str,
    resolution: &CandidateResolution,
    choices: &mut Vec<ProductDecodeCandidate>,
    tail_predictions: &[Candidate],
    model: &word_associations::WordAssociations,
    limit: usize,
) -> io::Result<bool> {
    apply_with_context(
        lexicon,
        raw,
        resolution,
        choices,
        tail_predictions,
        model,
        limit,
        None,
    )
}

pub(super) type CompletionContextScorer<'a> = &'a mut dyn FnMut(&str) -> (f64, usize);

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_with_context(
    lexicon: &Lexicon,
    raw: &str,
    resolution: &CandidateResolution,
    choices: &mut Vec<ProductDecodeCandidate>,
    tail_predictions: &[Candidate],
    model: &word_associations::WordAssociations,
    limit: usize,
    score_context: Option<CompletionContextScorer<'_>>,
) -> io::Result<bool> {
    if resolution.correction_count != 0 || !raw.bytes().all(|c| c.is_ascii_lowercase()) {
        return Ok(false);
    }
    for candidate in tail_predictions {
        if !choices.iter().any(|c| {
            c.candidate.stable_id == candidate.stable_id || c.candidate.term == candidate.term
        }) && candidate.pinyin.replace(' ', "").starts_with(raw)
        {
            choices.push(ProductDecodeCandidate {
                candidate: candidate.clone(),
                consumed_input_bytes: raw.len(),
            });
        }
    }
    if !choices
        .iter()
        .any(|c| matches!(input_match(raw, c), InputMatch::Predicted { .. }))
    {
        return Ok(false);
    }
    // Genuine dictionary word completion keeps its established lexical ordering and choices.
    let direct_word_completion = choices.first().is_some_and(|c| {
        c.candidate.score_kind == ime_lexicon::CandidateScoreKind::LexiconFrequency
    });
    let mut complete = choices
        .iter()
        .filter(|c| {
            matches!(
                input_match(raw, c),
                InputMatch::Typed | InputMatch::Predicted { .. }
            )
        })
        .cloned()
        .collect::<Vec<_>>();
    let mut partial = choices
        .iter()
        .filter(|c| input_match(raw, c) == InputMatch::Partial)
        .cloned()
        .collect::<Vec<_>>();
    let frequency = |c: &ProductDecodeCandidate| {
        c.candidate.base_log_score()
            - if matches!(input_match(raw, c), InputMatch::Predicted { .. })
                && c.candidate.score_kind == ime_lexicon::CandidateScoreKind::DecoderLogScore
            {
                f64::from(model.candidate_support(&c.candidate))
            } else {
                0.0
            }
    };
    let use_associations = complete
        .iter()
        .max_by(|a, b| frequency(a).total_cmp(&frequency(b)))
        .is_some_and(|reference| model.can_rank_context(&reference.candidate));
    let score = |c: &ProductDecodeCandidate| {
        frequency(c)
            + if use_associations {
                f64::from(model.candidate_support(&c.candidate))
            } else {
                0.0
            }
            - match input_match(raw, c) {
                InputMatch::Predicted { added } if use_associations => {
                    f64::from(ime_lexicon::COMPLETION_ADDED_BYTE_COST) * added as f64
                }
                _ => 0.0,
            }
    };
    let typed_anchor = if let Some(c) = complete
        .first()
        .filter(|c| input_match(raw, c) == InputMatch::Typed)
    {
        c.candidate.score_kind == ime_lexicon::CandidateScoreKind::LexiconFrequency
            || product_candidates::decoded_candidate_has_grammatical_frame(&c.candidate)
            || product_candidates::decoded_candidate_has_productive_suffix_frame(&c.candidate)
            || (resolution
                .candidates
                .first()
                .is_some_and(|original| original.term == c.candidate.term)
                && trusted_typed_tail(lexicon, &c.candidate)?)
    } else {
        false
    };
    if typed_anchor {
        complete.retain(|c| input_match(raw, c) == InputMatch::Typed);
    }
    if !typed_anchor && !direct_word_completion {
        complete.sort_by(|a, b| {
            score(b)
                .total_cmp(&score(a))
                .then_with(|| a.candidate.stable_id.cmp(&b.candidate.stable_id))
        });
    } else if !typed_anchor
        && direct_word_completion
        && let Some(scorer) = score_context
    {
        promote_direct_completion_by_context(raw, &mut complete, |text| scorer(text));
    }
    let Some(winner) = complete.first().cloned() else {
        return Ok(false);
    };
    let supported = use_associations && model.candidate_support(&winner.candidate) >= 0.5;
    let strong_tail = intact_tail(&winner.candidate);
    if !direct_word_completion {
        complete.retain(|candidate| {
            let fragmented_prediction =
                matches!(input_match(raw, candidate), InputMatch::Predicted { .. })
                    && candidate.candidate.terms.len() >= 3
                    && candidate.candidate.terms.first() == winner.candidate.terms.first()
                    && candidate
                        .candidate
                        .term_pinyin
                        .iter()
                        .rev()
                        .take(2)
                        .all(|p| p.split_ascii_whitespace().count() == 1);
            candidate.candidate.stable_id == winner.candidate.stable_id
                || candidate.candidate.score_kind
                    == ime_lexicon::CandidateScoreKind::LexiconFrequency
                || !strong_tail
                || (!supported && !fragmented_prediction)
                || (intact_tail(&candidate.candidate)
                    && (!supported || score(&winner) - score(candidate) <= 1.25))
        });
        complete.truncate(MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES);
    }
    // Query actual lexical prefixes of the selected reading; only already-typed bytes may
    // be consumed. Predicted suffix length never doubles as an input-consumption count.
    let prefixes = lexicon.query_decoded_prefix_terms(
        &winner.candidate.term,
        &winner.candidate.pinyin,
        ime_lexicon::MAX_PREFIX_WORD_SYLLABLES,
        MAX_PRODUCT_PREFIX_CANDIDATES,
    )?;
    let mut ordered_prefixes = Vec::new();
    let word_ends = winner
        .candidate
        .term_pinyin
        .iter()
        .scan(0_usize, |end, word| {
            *end += word.bytes().filter(|b| !b.is_ascii_whitespace()).count();
            Some(*end)
        })
        .collect::<Vec<_>>();
    for prefix in prefixes {
        let reading = prefix.candidate.pinyin.replace(' ', "");
        if prefix.consumed_input_bytes >= raw.len()
            || raw.get(..prefix.consumed_input_bytes) != Some(reading.as_str())
            || !winner.candidate.term.starts_with(&prefix.candidate.term)
            || (prefix.consumed_input_bytes > word_ends.first().copied().unwrap_or(0)
                && !word_ends.contains(&prefix.consumed_input_bytes))
        {
            continue;
        }
        partial.retain(|p| {
            p.candidate.stable_id != prefix.candidate.stable_id
                && p.candidate.term != prefix.candidate.term
        });
        ordered_prefixes.push(ProductDecodeCandidate {
            candidate: prefix.candidate,
            consumed_input_bytes: prefix.consumed_input_bytes,
        });
    }
    ordered_prefixes.extend(partial);
    ordered_prefixes.sort_by_key(|c| {
        let multi = c.candidate.term.chars().count() >= 2;
        let aligned = winner.candidate.term.starts_with(&c.candidate.term);
        (
            if multi && aligned {
                0
            } else if multi {
                1
            } else {
                2
            },
            if multi && aligned {
                usize::MAX - c.consumed_input_bytes
            } else {
                0
            },
        )
    });
    complete.extend(ordered_prefixes);
    complete.truncate(limit);
    *choices = complete;
    Ok(true)
}

pub(super) fn selected_is_prediction(raw: &str, choices: &[ProductDecodeCandidate]) -> bool {
    choices
        .first()
        .is_some_and(|c| matches!(input_match(raw, c), InputMatch::Predicted { .. }))
}

/// Rule C (docs/132): a predicted reading of the typed `raw` splits a syllable the user typed in
/// full when the syllable that crosses the end of the input, together with the syllable before
/// it, spells a typed span that is itself one syllable (`shuiwenyue` read as `shui wen yu er`).
/// Lengthening the last typed syllable (`jian` -> `jiang`) or appending syllables does not.
pub(super) fn splits_a_typed_syllable(
    raw: &str,
    pinyin: &str,
    is_syllable: impl Fn(&str) -> bool,
) -> bool {
    let mut previous = None;
    let mut start = 0;
    for syllable in pinyin.split_ascii_whitespace() {
        let end = start + syllable.len();
        if end > raw.len() {
            return start < raw.len()
                && raw.get(start..).is_some_and(|typed| syllable.starts_with(typed))
                && previous.is_some_and(|previous: usize| {
                    raw.len() - previous <= MAX_PINYIN_SYLLABLE_BYTES
                        && raw.get(previous..).is_some_and(&is_syllable)
                });
        }
        if raw.get(start..end) != Some(syllable) {
            return false;
        }
        previous = Some(start);
        start = end;
    }
    false
}

/// The longest pinyin syllable (`zhuang`).
const MAX_PINYIN_SYLLABLE_BYTES: usize = 6;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prediction_may_lengthen_or_extend_but_not_split_a_typed_syllable() {
        let syllables = [
            "yue", "yu", "e", "er", "jiao", "jia", "ou", "o", "jie", "ji", "jian", "jiang", "ni",
            "niang", "pi", "piao", "ha", "hao", "yi", "yin", "pin", "mie", "mi",
        ];
        let is_syllable = |text: &str| syllables.contains(&text);
        // 水温鱼儿 for shuiwenyue, 含量佳偶 for hanliangjiao: the typed yue/jiao are split.
        assert!(splits_a_typed_syllable("shuiwenyue", "shui wen yu er", is_syllable));
        assert!(splits_a_typed_syllable("hanliangjiao", "han liang jia ou", is_syllable));
        assert!(splits_a_typed_syllable("cumie", "cu mi er", is_syllable));
        // 我浙江, 多少票, 你好: the last typed syllable is lengthened in place.
        assert!(!splits_a_typed_syllable("wozhejian", "wo zhe jiang", is_syllable));
        assert!(!splits_a_typed_syllable("duoshaopi", "duo shao piao", is_syllable));
        assert!(!splits_a_typed_syllable("niha", "ni hao", is_syllable));
        // 输入法拼音 for shurufapin and shurufapinyi: appended, or lengthened.
        assert!(!splits_a_typed_syllable("shurufapin", "shu ru fa pin yin", is_syllable));
        assert!(!splits_a_typed_syllable("shurufapinyi", "shu ru fa pin yin", is_syllable));
        // A reading that is not a prediction of the typed input is left to the other checks.
        assert!(!splits_a_typed_syllable("shuiwenyue", "shui wen yue", is_syllable));
    }
    #[test]
    fn consumed_input_is_distinct_from_predicted_reading() {
        let mut choice = ProductDecodeCandidate {
            candidate: Candidate {
                stable_id: 1,
                term: "甲乙".into(),
                pinyin: "jia yi".into(),
                weight: 1.0,
                score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 2,
                    total_syllables: 2,
                },
                terms: vec!["甲乙".into()],
                term_pinyin: vec!["jia yi".into()],
            },
            consumed_input_bytes: 4,
        };
        assert_eq!(
            input_match("jiay", &choice),
            InputMatch::Predicted { added: 1 }
        );
        choice.consumed_input_bytes = 5;
        assert_eq!(input_match("jiayi", &choice), InputMatch::Typed);
        choice.consumed_input_bytes = 3;
        choice.candidate.term = "甲".into();
        choice.candidate.pinyin = "jia".into();
        choice.candidate.terms = vec!["甲".into()];
        choice.candidate.term_pinyin = vec!["jia".into()];
        assert_eq!(input_match("jiayi", &choice), InputMatch::Partial);
    }
    #[test]
    fn direct_word_completion_keeps_multiple_words_and_adds_real_prefixes() {
        let entries = [
            ("计算机", "ji suan ji"),
            ("计算机系统", "ji suan ji xi tong"),
            ("计算机习题", "ji suan ji xi ti"),
            ("计算机稀土", "ji suan ji xi tu"),
            ("计算机戏台", "ji suan ji xi tai"),
        ]
        .map(|(term, pinyin)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight: 1000.0,
        });
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let raw = "jisuanjixit";
        let mut choices = entries
            .iter()
            .skip(1)
            .map(|entry| ProductDecodeCandidate {
                candidate: lexicon
                    .query_dictionary_key(&entry.pinyin, 1)
                    .unwrap()
                    .remove(0),
                consumed_input_bytes: raw.len(),
            })
            .collect::<Vec<_>>();
        let original = choices
            .iter()
            .map(|c| c.candidate.stable_id)
            .collect::<Vec<_>>();
        let resolution = CandidateResolution {
            kind: CandidateResolutionKind::Completion,
            candidates: choices.iter().map(|c| c.candidate.clone()).collect(),
            consumed_input_bytes: raw.len(),
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let data=serde_json::from_value(serde_json::json!({"schema":"cnime-word-association-v1","words":["甲法","乙文"],"totals":[100,100],"context_tokens":200,"window_tokens":3,"edges":[]})).unwrap();
        let model = word_associations::WordAssociations::from_data(data).unwrap();
        assert!(apply(&lexicon, raw, &resolution, &mut choices, &[], &model, 64).unwrap());
        assert_eq!(
            choices
                .iter()
                .take(4)
                .map(|c| c.candidate.stable_id)
                .collect::<Vec<_>>(),
            original
        );
        assert!(
            choices
                .iter()
                .any(|c| c.candidate.term == "计算机" && c.consumed_input_bytes == 8)
        );
    }
    #[test]
    fn exact_grammatical_interpretation_cannot_be_replaced_by_a_prediction() {
        let entries = [
            ("不", "bu"),
            ("组词", "zu ci"),
            ("了", "le"),
            ("不足", "bu zu"),
            ("此类", "ci lei"),
        ]
        .map(|(term, pinyin)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight: 1000.0,
        });
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let make =
            |id, term: &str, pinyin: &str, words: &[&str], readings: &[&str], score| Candidate {
                stable_id: id,
                term: term.into(),
                pinyin: pinyin.into(),
                weight: score,
                score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 2,
                    total_syllables: 4,
                },
                terms: words.iter().map(|s| s.to_string()).collect(),
                term_pinyin: readings.iter().map(|s| s.to_string()).collect(),
            };
        let exact = make(
            1,
            "不组词了",
            "bu zu ci le",
            &["不", "组词", "了"],
            &["bu", "zu ci", "le"],
            10.0,
        );
        let predicted = make(
            2,
            "不足此类",
            "bu zu ci lei",
            &["不足", "此类"],
            &["bu zu", "ci lei"],
            1000.0,
        );
        let resolution = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            candidates: vec![exact.clone()],
            consumed_input_bytes: 8,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let mut choices = vec![ProductDecodeCandidate {
            candidate: exact,
            consumed_input_bytes: 8,
        }];
        let data=serde_json::from_value(serde_json::json!({"schema":"cnime-word-association-v1","words":["甲法","乙文"],"totals":[100,100],"context_tokens":200,"window_tokens":3,"edges":[]})).unwrap();
        let model = word_associations::WordAssociations::from_data(data).unwrap();
        assert!(
            apply(
                &lexicon,
                "buzucile",
                &resolution,
                &mut choices,
                &[predicted],
                &model,
                64
            )
            .unwrap()
        );
        assert_eq!(choices[0].candidate.term, "不组词了");
        assert!(!choices.iter().any(|c| c.candidate.term == "不足此类"));
    }
    #[test]
    fn topic_affinity_must_back_off_for_a_frequency_supported_negative_tail() {
        let entries =
            [("领域", "ling yu"), ("不得", "bu de"), ("部队", "bu dui")].map(|(term, pinyin)| {
                ime_lexicon::SourceEntry {
                    term: term.into(),
                    pinyin: pinyin.into(),
                    weight: 1000.0,
                }
            });
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let data=serde_json::from_value(serde_json::json!({"schema":"cnime-word-association-v1","words":["领域","不得","部队","其他"],"totals":[100,100,100,10000],"context_tokens":10300,"window_tokens":3,"edges":[[0,2,80]],"noun_contexts":[0,2,3],"content_words":[0,1,2,3]})).unwrap();
        let model = word_associations::WordAssociations::from_data(data).unwrap();
        let make = |id, word: &str, reading: &str, base| {
            let mut c = Candidate {
                stable_id: id,
                term: format!("领域{word}"),
                pinyin: format!("ling yu {reading}"),
                weight: base,
                score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 4,
                    total_syllables: 4,
                },
                terms: vec!["领域".into(), word.into()],
                term_pinyin: vec!["ling yu".into(), reading.into()],
            };
            c.weight += model.candidate_support(&c);
            c
        };
        let negative = make(1, "不得", "bu de", 20.0);
        let topic = make(2, "部队", "bu dui", 19.0);
        assert!(topic.weight > negative.weight);
        let resolution = CandidateResolution {
            kind: CandidateResolutionKind::Completion,
            candidates: vec![topic.clone(), negative.clone()],
            consumed_input_bytes: 9,
            correction: None,
            correction_count: 0,
            correction_cost: 0,
        };
        let mut choices = vec![
            ProductDecodeCandidate {
                candidate: topic,
                consumed_input_bytes: 9,
            },
            ProductDecodeCandidate {
                candidate: negative,
                consumed_input_bytes: 9,
            },
        ];
        assert!(
            apply(
                &lexicon,
                "lingyubud",
                &resolution,
                &mut choices,
                &[],
                &model,
                64
            )
            .unwrap()
        );
        assert_eq!(choices[0].candidate.term, "领域不得");
    }

    #[test]
    fn context_order_promotes_fitting_direct_word_completion_while_preserving_tail_order() {
        let lex_cand = |id: u64, term: &str, pinyin: &str, weight: f32| ProductDecodeCandidate {
            candidate: Candidate {
                stable_id: id,
                term: term.into(),
                pinyin: pinyin.into(),
                weight,
                score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 2,
                    total_syllables: 2,
                },
                terms: vec![term.into()],
                term_pinyin: vec![pinyin.into()],
            },
            consumed_input_bytes: "jisuanjixit".len(),
        };
        let mut choices = vec![
            lex_cand(1, "计算机系统", "ji suan ji xi tong", 1_000.0),
            lex_cand(2, "计算机习题", "ji suan ji xi ti", 800.0),
            lex_cand(3, "计算机稀土", "ji suan ji xi tu", 400.0),
        ];
        // Without a strong enough language lead, original #1 keeps top spot.
        let mut tie_choices = choices.clone();
        assert!(!promote_direct_completion_by_context(
            "jisuanjixit",
            &mut tie_choices,
            |term| match term {
                "计算机系统" => (-6.0, 0),
                "计算机习题" => (-5.8, 0),
                _ => (-12.0, 0),
            }
        ));
        assert_eq!(tie_choices[0].candidate.term, "计算机系统");

        // A head the model cannot score keeps its place, however low the floor puts it.
        let mut unscored_head = choices.clone();
        assert!(!promote_direct_completion_by_context(
            "jisuanjixit",
            &mut unscored_head,
            |term| match term {
                "计算机系统" => (-40.0, 1),
                "计算机习题" => (-2.0, 0),
                _ => (-12.0, 0),
            }
        ));
        assert_eq!(unscored_head[0].candidate.term, "计算机系统");

        // When context strongly supports "计算机习题", it becomes #1 while #0 moves to #2 and tail stays ordered.
        assert!(promote_direct_completion_by_context(
            "jisuanjixit",
            &mut choices,
            |term| match term {
                "计算机系统" => (-10.0, 0),
                "计算机习题" => (-2.0, 0),
                _ => (-12.0, 0),
            }
        ));
        let ordered: Vec<&str> = choices.iter().map(|c| c.candidate.term.as_str()).collect();
        assert_eq!(ordered, ["计算机习题", "计算机系统", "计算机稀土"]);
    }
}
