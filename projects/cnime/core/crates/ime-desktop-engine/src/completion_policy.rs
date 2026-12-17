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
    match completion_added_letters(raw, &choice.candidate.pinyin) {
        Some(0) => InputMatch::Typed,
        Some(added) => InputMatch::Predicted { added },
        None => InputMatch::Unverified,
    }
}

fn completion_added_letters(raw: &str, pinyin: &str) -> Option<usize> {
    let raw_bytes = raw.as_bytes();
    if raw_bytes
        .first()
        .is_some_and(|b| matches!(b, b'\'' | b'-' | b' '))
    {
        return None;
    }
    let total_letters: usize = pinyin.split_ascii_whitespace().map(str::len).sum();
    if total_letters == 0 {
        return None;
    }
    let mut cursor = 0_usize;
    let mut matched_letters = 0_usize;
    for (syl_idx, syllable) in pinyin.split_ascii_whitespace().enumerate() {
        if syl_idx > 0 {
            while cursor < raw_bytes.len() && matches!(raw_bytes[cursor], b'\'' | b'-') {
                cursor += 1;
            }
        }
        if cursor == raw_bytes.len() {
            return Some(total_letters - matched_letters);
        }
        for expected in syllable.bytes() {
            if cursor == raw_bytes.len() {
                return Some(total_letters - matched_letters);
            }
            if !raw_bytes[cursor]
                .to_ascii_lowercase()
                .eq(&expected.to_ascii_lowercase())
            {
                return None;
            }
            cursor += 1;
            matched_letters += 1;
        }
    }
    while cursor < raw_bytes.len() && matches!(raw_bytes[cursor], b'\'' | b'-') {
        cursor += 1;
    }
    (cursor == raw_bytes.len()).then_some(total_letters - matched_letters)
}

const CONTEXT_COMPLETION_LANGUAGE_WEIGHT: f64 = 0.75;
const CONTEXT_COMPLETION_ADDED_COST: f64 = 0.25;
const CONTEXT_COMPLETION_PROMOTE_MARGIN: f64 = 1.5;
const CONTEXT_COMPLETION_MAX_WEIGHT_GAP: f64 = 6.0;
const CONTEXT_COMPLETION_SCAN_LIMIT: usize = 16;

/// Promotes a contextually fitting `LexiconFrequency` direct-word completion to `#1`
/// when `context_has_han_tail` holds and its combined lexical + 4-gram score beats the
/// unconditional head by `CONTEXT_COMPLETION_PROMOTE_MARGIN`, preserving order of rows `1..k`.
pub fn promote_direct_completion_by_context(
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

/// Rule C (docs/132): a predicted reading of the typed `raw` splits a syllable the user typed in
/// full when the syllable that crosses the end of the input, together with the syllable before
/// it, spells a typed span that is itself one syllable (`shuiwenyue` read as `shui wen yu er`).
/// Lengthening the last typed syllable (`jian` -> `jiang`) or appending syllables does not.
pub fn splits_a_typed_syllable(
    raw: &str,
    pinyin: &str,
    is_syllable: impl Fn(&str) -> bool,
) -> bool {
    let raw_bytes = raw.as_bytes();
    let mut previous = None;
    let mut cursor = 0_usize;
    for (syl_idx, syllable) in pinyin.split_ascii_whitespace().enumerate() {
        let mut had_separator = false;
        if syl_idx > 0 {
            while cursor < raw_bytes.len() && matches!(raw_bytes[cursor], b'\'' | b'-') {
                cursor += 1;
                had_separator = true;
            }
        }
        let end = cursor + syllable.len();
        if end > raw.len() {
            return !had_separator
                && cursor < raw.len()
                && raw.get(cursor..).is_some_and(|typed| syllable.starts_with(typed))
                && previous.is_some_and(|previous: usize| {
                    raw.get(previous..).is_some_and(|span| {
                        !span.contains(['\'', '-'])
                            && span.len() <= MAX_PINYIN_SYLLABLE_BYTES
                            && is_syllable(span)
                    })
                });
        }
        if raw.get(cursor..end) != Some(syllable) {
            return false;
        }
        previous = Some(cursor);
        cursor = end;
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
        // Explicit apostrophe boundaries earlier in input still catch a split at the tail,
        // while an explicit apostrophe at the tail boundary means the user separated it manually.
        assert!(splits_a_typed_syllable(
            "shui'wenyue",
            "shui wen yu er",
            is_syllable
        ));
        assert!(!splits_a_typed_syllable(
            "shuiwenyu'e",
            "shui wen yu er",
            is_syllable
        ));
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
            subtitle: None,
        };
        assert_eq!(
            input_match("jiay", &choice),
            InputMatch::Predicted { added: 1 }
        );
        choice.consumed_input_bytes = 5;
        assert_eq!(
            input_match("jia'y", &choice),
            InputMatch::Predicted { added: 1 }
        );
        choice.consumed_input_bytes = 6;
        assert_eq!(input_match("jia'yi", &choice), InputMatch::Typed);
        assert_eq!(input_match("ji'ayi", &choice), InputMatch::Unverified);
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
            subtitle: None,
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
