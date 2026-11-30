//! Reject a competing glued boundary only with independent continuation evidence.
use super::{
    ProductDecodeCandidate, QuantitySyntax, exact_source_ranking::explicit_reference, interval,
};
use ime_lexicon::{Candidate, CandidateResolution, CandidateResolutionKind, CandidateScoreKind};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::io;

#[derive(Deserialize)]
pub(super) struct Profile {
    total: u64,
    de: u64,
    next: HashMap<u16, u64>,
}

#[derive(Deserialize)]
pub(super) struct Data {
    schema: String,
    function_tags: Vec<u16>,
    profiles: HashMap<String, Profile>,
}

pub(super) struct BoundaryAdmission(Data);

impl BoundaryAdmission {
    pub(super) fn from_data(data: Data) -> io::Result<Self> {
        if data.schema != "cnime-boundary-admission-v1"
            || data.function_tags.is_empty()
            || data.function_tags.len() > 32
            || data.function_tags.iter().any(|tag| *tag >= 128)
            || data.profiles.len() > 50_000
            || data
                .profiles
                .values()
                .map(|profile| profile.next.len())
                .sum::<usize>()
                > 1_000_000
            || data.profiles.iter().any(|(word, p)| {
                !(2..=8).contains(&word.chars().count())
                    || !(64..=100_000_000).contains(&p.total)
                    || p.de > p.total
                    || p.next.len() > 128
                    || p.next
                        .iter()
                        .any(|(tag, count)| *tag >= 128 || *count == 0 || *count > p.total)
            })
        {
            return Err(io::Error::other("invalid boundary admission evidence"));
        }
        Ok(Self(data))
    }

    fn valid_path(candidate: &Candidate, raw: &str) -> bool {
        candidate.source_role.is_trusted()
            && candidate.score_kind == CandidateScoreKind::DecoderLogScore
            && candidate.weight.is_finite()
            && candidate.terms.len() == candidate.term_pinyin.len()
            && candidate.terms.concat() == candidate.term
            && candidate.term_pinyin.join(" ") == candidate.pinyin
            && candidate
                .term_pinyin
                .iter()
                .zip(&candidate.terms)
                .all(|(reading, word)| {
                    reading.split_ascii_whitespace().count() == word.chars().count()
                })
            && candidate.lexical_coverage.total_syllables == candidate.term.chars().count()
            && super::super::candidate_reading_matches_raw_pinyin(candidate, raw)
    }

    fn dominates(
        &self,
        syntax: &QuantitySyntax,
        good: &Candidate,
        weak: &Candidate,
        raw: &str,
    ) -> bool {
        if !Self::valid_path(good, raw)
            || !Self::valid_path(weak, raw)
            || good.stable_id == weak.stable_id
            || good.pinyin != weak.pinyin
            || weak.terms.len() != 2
            || good.terms.len() != 3
            || weak.lexical_coverage.covered_syllables != weak.lexical_coverage.total_syllables
            || good.lexical_coverage.covered_syllables + 1 != good.lexical_coverage.total_syllables
            || weak
                .term_pinyin
                .iter()
                .any(|r| r.split_ascii_whitespace().count() < 2)
            || good.terms[1] != "的"
            || good.term_pinyin[1] != "de"
            || !good.terms[0].starts_with(&weak.terms[0])
            || good.terms[0].len() <= weak.terms[0].len()
            || !weak.terms[1].ends_with(&good.terms[2])
            || weak.terms[1].len() <= good.terms[2].len()
            || weak.base_log_score() - good.base_log_score() > 2.5
        {
            return false;
        }
        // Retokenize using the independent corpus tokenizer. Decoder dictionary
        // membership alone cannot certify the grammatical boundary being judged.
        let good_head = syntax.tokens(&good.terms[0]);
        let weak_head = syntax.tokens(&weak.terms[0]);
        let weak_tail = syntax.tokens(&weak.terms[1]);
        if good_head.len() != 2
            || weak_head.len() != 1
            || weak_tail.len() != 2
            || good_head[0].text.chars().count() != 1
            || !self.0.function_tags.contains(&good_head[0].tag)
            || !syntax.roles.verbs.contains(&good_head[1].tag)
            || good_head[1].text.chars().count() < 2
            || weak_head[0].tag >= 128
            || weak_tail.iter().any(|t| t.tag >= 128)
            || weak_tail[0].text.chars().count() < 2
            || weak_tail[1].text != good.terms[2]
        {
            return false;
        }
        let (Some(supported), Some(other)) = (
            self.0.profiles.get(&good_head[1].text),
            self.0.profiles.get(&weak_head[0].text),
        ) else {
            return false;
        };
        let following = other.next.get(&weak_tail[0].tag).copied().unwrap_or(0);
        let upper = interval(following, other.total, 1.96).1;
        let lower = interval(supported.de, supported.total, 1.96).0;
        supported.de >= 8 && upper < 0.1 && lower > upper
    }

    pub(super) fn admit(
        &self,
        syntax: &QuantitySyntax,
        choices: &mut Vec<ProductDecodeCandidate>,
        resolution: &CandidateResolution,
        raw: &str,
        context: &str,
    ) -> usize {
        if resolution.kind != CandidateResolutionKind::Decoded
            || resolution.correction_count != 0
            || resolution.correction_cost != 0
            || resolution.correction.is_some()
            || resolution.consumed_input_bytes != raw.len()
        {
            return 0;
        }
        let mut rejected = HashSet::new();
        for weak in choices
            .iter()
            .filter(|c| c.consumed_input_bytes == raw.len())
        {
            if explicit_reference(context, &weak.candidate.term) {
                continue;
            }
            for good in choices
                .iter()
                .filter(|c| c.consumed_input_bytes == raw.len())
            {
                // A canonicalized surface cannot borrow a fragmented path's score
                // to justify rejecting a different candidate.
                let attested = resolution
                    .candidates
                    .iter()
                    .any(|path| path == &good.candidate);
                if attested && self.dominates(syntax, &good.candidate, &weak.candidate, raw) {
                    rejected.insert(weak.candidate.stable_id);
                    break;
                }
            }
        }
        let before = choices.len();
        choices.retain(|choice| {
            choice.consumed_input_bytes != raw.len()
                || !rejected.contains(&choice.candidate.stable_id)
        });
        before - choices.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_lexicon::{DecodedLexicalCoverage, LexiconLayerRole};

    fn fixture() -> (
        QuantitySyntax,
        BoundaryAdmission,
        CandidateResolution,
        Vec<ProductDecodeCandidate>,
    ) {
        let mut syntax = super::super::tests::model();
        for (word, tag) in [
            ("自", 5),
            ("学习", 2),
            ("自学", 6),
            ("西德", 7),
            ("边界", 6),
        ] {
            for (end, _) in word.char_indices().skip(1) {
                syntax.words.entry(word[..end].into()).or_insert(None);
            }
            syntax.words.insert(word.into(), Some((-1.0, tag)));
        }
        let model = BoundaryAdmission::from_data(Data {
            schema: "cnime-boundary-admission-v1".into(),
            function_tags: vec![5],
            profiles: HashMap::from([
                (
                    "自学".into(),
                    Profile {
                        total: 122,
                        de: 25,
                        next: HashMap::from([(7, 1)]),
                    },
                ),
                (
                    "学习".into(),
                    Profile {
                        total: 3754,
                        de: 303,
                        next: HashMap::new(),
                    },
                ),
            ]),
        })
        .unwrap();
        let path = |terms: &[&str], readings: &[&str], weight, covered_syllables| {
            let term = terms.concat();
            let pinyin = readings.join(" ");
            Candidate {
                stable_id: ime_lexicon::stable_candidate_id(&term, &pinyin),
                term,
                pinyin,
                weight,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables,
                    total_syllables: 6,
                },
                terms: terms.iter().map(|s| (*s).into()).collect(),
                term_pinyin: readings.iter().map(|s| (*s).into()).collect(),
            }
        };
        let candidates = vec![
            path(
                &["自学", "西德边界"],
                &["zi xue", "xi de bian jie"],
                28.28912,
                6,
            ),
            path(
                &["自学习", "的", "边界"],
                &["zi xue xi", "de", "bian jie"],
                25.980133,
                5,
            ),
        ];
        let choices = candidates
            .iter()
            .map(|candidate| ProductDecodeCandidate {
                candidate: candidate.clone(),
                consumed_input_bytes: 16,
            })
            .collect();
        let resolution = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 16,
            candidates,
            correction: None,
            correction_count: 0,
            correction_cost: 0,
        };
        (syntax, model, resolution, choices)
    }

    #[test]
    fn independent_continuations_reject_glued_whole_but_keep_partial_and_real_score() {
        let (syntax, model, resolution, mut choices) = fixture();
        let good = choices[1].candidate.clone();
        let mut partial = choices[0].clone();
        partial.consumed_input_bytes = 5;
        choices.push(partial);
        assert_eq!(
            model.admit(&syntax, &mut choices, &resolution, "zixuexidebianjie", ""),
            1
        );
        assert_eq!(choices[0].candidate, good);
        assert_eq!(choices[1].consumed_input_bytes, 5);
    }

    #[test]
    fn unknown_supported_literal_and_unattested_paths_are_preserved() {
        for scenario in [
            "unknown",
            "supported",
            "weak-positive",
            "literal",
            "correction",
            "borrowed-score",
            "direct-word",
            "different-tail",
        ] {
            let (syntax, mut model, mut resolution, mut choices) = fixture();
            let mut context = "";
            match scenario {
                "unknown" => {
                    model.0.profiles.remove("自学");
                }
                "supported" => {
                    model.0.profiles.get_mut("自学").unwrap().next.insert(7, 40);
                }
                "weak-positive" => model.0.profiles.get_mut("学习").unwrap().de = 7,
                "literal" => context = "请照录“自学西德边界”。",
                "correction" => resolution.correction_count = 1,
                "borrowed-score" => choices[1].candidate.weight += 1.0,
                "direct-word" => {
                    choices[0].candidate.score_kind = CandidateScoreKind::LexiconFrequency
                }
                "different-tail" => choices[1].candidate.term = "自学习的便捷".into(),
                _ => unreachable!(),
            }
            assert_eq!(
                model.admit(
                    &syntax,
                    &mut choices,
                    &resolution,
                    "zixuexidebianjie",
                    context
                ),
                0,
                "{scenario}"
            );
        }
    }

    #[test]
    fn negated_literal_does_not_override_evidence() {
        let (syntax, model, resolution, mut choices) = fixture();
        assert_eq!(
            model.admit(
                &syntax,
                &mut choices,
                &resolution,
                "zixuexidebianjie",
                "不要写成“自学西德边界”。"
            ),
            1
        );
    }

    #[test]
    fn invalid_counts_fail_closed() {
        for (total, de, next) in [(63, 1, 1), (100, 101, 1), (100, 1, 101)] {
            assert!(
                BoundaryAdmission::from_data(Data {
                    schema: "cnime-boundary-admission-v1".into(),
                    function_tags: vec![5],
                    profiles: HashMap::from([(
                        "学习".into(),
                        Profile {
                            total,
                            de,
                            next: HashMap::from([(7, next)])
                        }
                    )])
                })
                .is_err()
            );
        }
    }
}
