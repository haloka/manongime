//! Calibrate incomparable source priors for existing complete exact words only.
//! Original lexicon frequencies, decoded paths, candidate IDs and bytes remain intact.
//! Default-list admission is separate from reordering and preserves explicit references.
use super::ProductDecodeCandidate;
use ime_lexicon::{
    Candidate, CandidateResolution, CandidateResolutionKind, CandidateScoreKind, LexiconLayerRole,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::io;

#[derive(Deserialize)]
pub(super) struct Data {
    schema: String,
    source_lexicon_sha256: String,
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    pinyin: String,
    preferred: String,
    previous: String,
    trusted_weight: f64,
    preferred_external_weight: f64,
    previous_external_weight: f64,
    calibrated_previous_weight: f64,
    preferred_observations: u64,
    previous_observations: u64,
}

pub(super) struct ExactSourceRanking {
    source_lexicon_sha256: String,
    entries: HashMap<String, Entry>,
}

impl ExactSourceRanking {
    pub(super) fn from_data(data: Data) -> io::Result<Self> {
        let invalid = || io::Error::other("invalid exact source calibration");
        if data.schema != "cnime-exact-source-calibration-v1"
            || data.entries.len() > 50_000
            || data.source_lexicon_sha256.len() != 64
            || !data
                .source_lexicon_sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid());
        }
        let mut entries = HashMap::new();
        for entry in data.entries {
            let syllables = entry.pinyin.split_ascii_whitespace().count();
            let weights = [
                entry.trusted_weight,
                entry.preferred_external_weight,
                entry.previous_external_weight,
                entry.calibrated_previous_weight,
            ];
            if !(2..=8).contains(&syllables)
                || entry.pinyin.len() > 64
                || entry
                    .pinyin
                    .split_ascii_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    != entry.pinyin
                || entry.preferred.chars().count() != syllables
                || entry.previous.chars().count() != syllables
                || entry.preferred == entry.previous
                || weights.iter().any(|v| !v.is_finite() || *v <= 0.0)
                || entry.trusted_weight <= 1.0
                || entry.previous_external_weight <= entry.trusted_weight
                || entry.preferred_external_weight <= entry.previous_external_weight
                || (entry.previous_external_weight / entry.trusted_weight).ln() > 1.25
                || entry.calibrated_previous_weight >= entry.trusted_weight
                || ((entry.previous_external_weight * entry.trusted_weight
                    / entry.preferred_external_weight)
                    / entry.calibrated_previous_weight
                    - 1.0)
                    .abs()
                    > 1e-8
                || entry.preferred_observations < 8
                || entry.preferred_observations > 100_000_000
                || entry.previous_observations >= entry.preferred_observations
            {
                return Err(invalid());
            }
            if entries.insert(entry.pinyin.clone(), entry).is_some() {
                return Err(invalid());
            }
        }
        Ok(Self {
            entries,
            source_lexicon_sha256: data.source_lexicon_sha256,
        })
    }

    pub(super) fn validate_lexicon(&self, hash: Option<&str>) -> io::Result<()> {
        if !hash.is_some_and(|hash| self.source_lexicon_sha256.eq_ignore_ascii_case(hash)) {
            eprintln!(
                "quantity_syntax.exact_source: lexicon sha256 mismatch (expected {}), continuing",
                self.source_lexicon_sha256
            );
        }
        Ok(())
    }

    pub(super) fn reorder(
        &self,
        choices: &mut Vec<ProductDecodeCandidate>,
        resolution: &CandidateResolution,
        raw: &str,
        context: &str,
    ) -> bool {
        if resolution.kind != CandidateResolutionKind::Exact
            || resolution.correction_count != 0
            || resolution.consumed_input_bytes != raw.len()
        {
            return false;
        }
        let Some(first) = choices.first() else {
            return false;
        };
        let Some(entry) = self.entries.get(&first.candidate.pinyin) else {
            return false;
        };
        if first.consumed_input_bytes != raw.len()
            || first.candidate.term != entry.previous
            || !matches_entry(
                &first.candidate,
                &entry.pinyin,
                entry.previous_external_weight,
                LexiconLayerRole::RecallOnly,
            )
            || !super::super::candidate_reading_matches_raw_pinyin(&first.candidate, raw)
            || explicit_reference(context, &entry.previous)
        {
            return false;
        }
        let Some(index) = choices.iter().position(|choice| {
            choice.consumed_input_bytes == raw.len()
                && choice.candidate.term == entry.preferred
                && matches_entry(
                    &choice.candidate,
                    &entry.pinyin,
                    entry.trusted_weight,
                    LexiconLayerRole::Trusted,
                )
        }) else {
            return false;
        };
        if index == 0 {
            return false;
        }
        let preferred = choices.remove(index);
        choices.insert(0, preferred);
        true
    }

    pub(super) fn admit_default(
        &self,
        choices: &mut Vec<ProductDecodeCandidate>,
        resolution: &CandidateResolution,
        raw: &str,
        context: &str,
        independently_known: impl Fn(&str) -> bool,
    ) -> usize {
        if resolution.kind != CandidateResolutionKind::Exact
            || resolution.correction_count != 0
            || resolution.consumed_input_bytes != raw.len()
        {
            return 0;
        }
        let Some(first) = choices
            .first()
            .filter(|c| c.consumed_input_bytes == raw.len())
        else {
            return 0;
        };
        let Some(entry) = self.entries.get(&first.candidate.pinyin) else {
            return 0;
        };
        // Absence alone is not a rejection rule. Require an existing source-scale
        // certificate, agreement on the trusted winner and separated usage intervals.
        let n = entry.preferred_observations + entry.previous_observations;
        if first.candidate.term != entry.preferred
            || entry.previous_observations >= 8
            || !matches_entry(
                &first.candidate,
                &entry.pinyin,
                entry.trusted_weight,
                LexiconLayerRole::Trusted,
            )
            || !super::super::candidate_reading_matches_raw_pinyin(&first.candidate, raw)
            || independently_known(&entry.previous)
            || explicit_reference(context, &entry.previous)
            || super::interval(entry.preferred_observations, n, 1.96).0
                <= super::interval(entry.previous_observations, n, 1.96).1
        {
            return 0;
        }
        let before = choices.len();
        choices.retain(|c| {
            c.consumed_input_bytes != raw.len()
                || c.candidate.term != entry.previous
                || !matches_entry(
                    &c.candidate,
                    &entry.pinyin,
                    entry.previous_external_weight,
                    LexiconLayerRole::RecallOnly,
                )
        });
        before - choices.len()
    }
}

fn matches_entry(candidate: &Candidate, pinyin: &str, weight: f64, role: LexiconLayerRole) -> bool {
    candidate.source_role == role
        && candidate.score_kind == CandidateScoreKind::LexiconFrequency
        && candidate.pinyin == pinyin
        && candidate.terms == [candidate.term.clone()]
        && candidate.term_pinyin == [candidate.pinyin.clone()]
        && candidate.lexical_coverage.covered_syllables
            == candidate.lexical_coverage.total_syllables
        && candidate.weight.is_finite()
        && ((f64::from(candidate.weight) / weight) - 1.0).abs() < 1e-5
}

pub(super) fn explicit_reference(context: &str, term: &str) -> bool {
    // This is an abstention from source-prior calibration, not a semantic model or a
    // general recency boost. A delimited literal can denote a name or uncommon term.
    context
        .rmatch_indices(term)
        .find_map(|(start, _)| {
            let end = start + term.len();
            let left = &context[..start];
            let right = &context[end..];
            let boundary = |c: char| !c.is_alphanumeric();
            if !left.chars().next_back().is_none_or(boundary)
                || !right.chars().next().is_none_or(boundary)
            {
                return None;
            }
            // A negation in the next clause may reject a different word. Do not let it
            // cancel a positive quoted name in this clause ("A", not "B").
            let clause_boundary = |c: &char| {
                matches!(
                    *c,
                    ',' | '，' | ';' | '；' | '.' | '。' | '!' | '！' | '?' | '？' | '\n' | '\r'
                )
            };
            let nearby = left
                .chars()
                .rev()
                .take_while(|c| !clause_boundary(c))
                .take(8)
                .chain(right.chars().take_while(|c| !clause_boundary(c)).take(8));
            Some(
                !nearby
                    .into_iter()
                    .any(|c| matches!(c, '不' | '没' | '未' | '非' | '别' | '勿' | '无' | '错')),
            )
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (
        ExactSourceRanking,
        CandidateResolution,
        Vec<ProductDecodeCandidate>,
    ) {
        let data:Data=serde_json::from_str(r#"{"schema":"cnime-exact-source-calibration-v1","source_lexicon_sha256":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","entries":[{
            "pinyin":"jia yi","preferred":"甲乙","previous":"甲衣","trusted_weight":3000,
            "preferred_external_weight":5000,"previous_external_weight":4800,"calibrated_previous_weight":2880,
            "preferred_observations":20,"previous_observations":1}]}"#).unwrap();
        let model = ExactSourceRanking::from_data(data).unwrap();
        let candidate = |term: &str, weight, role| Candidate {
            stable_id: ime_lexicon::stable_candidate_id(term, "jia yi"),
            term: term.into(),
            pinyin: "jia yi".into(),
            weight,
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: role,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 2,
            },
            terms: vec![term.into()],
            term_pinyin: vec!["jia yi".into()],
        };
        let paths = vec![
            candidate("甲衣", 4800.0, LexiconLayerRole::RecallOnly),
            candidate("甲乙", 3000.0, LexiconLayerRole::Trusted),
        ];
        let choices = paths
            .iter()
            .map(|c| ProductDecodeCandidate {
                candidate: c.clone(),
                consumed_input_bytes: 5,
            })
            .collect();
        let resolution = CandidateResolution {
            candidates: paths,
            consumed_input_bytes: 5,
            kind: CandidateResolutionKind::Exact,
            correction: None,
            correction_count: 0,
            correction_cost: 0,
        };
        (model, resolution, choices)
    }

    #[test]
    fn calibration_preserves_raw_scores_ids_consumption_and_both_words() {
        let (model, resolution, mut choices) = fixture();
        let before = choices.clone();
        assert!(model.reorder(&mut choices, &resolution, "jiayi", ""));
        assert_eq!(choices[0].candidate, before[1].candidate);
        assert_eq!(choices[1].candidate, before[0].candidate);
        assert!(choices.iter().all(|c| c.consumed_input_bytes == 5));
    }

    #[test]
    fn default_admission_removes_only_certified_weak_import_after_ranking() {
        let (model, resolution, mut choices) = fixture();
        model.reorder(&mut choices, &resolution, "jiayi", "");
        let winner = choices[0].clone();
        let mut partial = choices[1].clone();
        partial.consumed_input_bytes = 3;
        choices.push(partial.clone());
        assert_eq!(
            model.admit_default(&mut choices, &resolution, "jiayi", "", |_| false),
            1
        );
        assert_eq!(choices.len(), 2);
        assert_eq!(choices[0].candidate, winner.candidate);
        assert_eq!(
            choices[1].consumed_input_bytes,
            partial.consumed_input_bytes
        );
    }

    #[test]
    fn independent_words_literal_requests_weak_support_and_stale_values_abstain() {
        for scenario in [
            "dictionary",
            "literal",
            "uncertain",
            "observed",
            "stale",
            "correction",
        ] {
            let (mut model, mut resolution, mut choices) = fixture();
            model.reorder(&mut choices, &resolution, "jiayi", "");
            let mut context = "";
            match scenario {
                "literal" => context = "名称：“甲衣”。再次输入：",
                "uncertain" => {
                    let entry = model.entries.values_mut().next().unwrap();
                    entry.preferred_observations = 8;
                    entry.previous_observations = 7;
                }
                "observed" => {
                    let entry = model.entries.values_mut().next().unwrap();
                    entry.preferred_observations = 200;
                    entry.previous_observations = 8;
                }
                "stale" => choices[1].candidate.weight += 1.0,
                "correction" => resolution.correction_count = 1,
                _ => (),
            }
            assert_eq!(
                model.admit_default(&mut choices, &resolution, "jiayi", context, |_| scenario
                    == "dictionary"),
                0,
                "{scenario}"
            );
            assert_eq!(choices.len(), 2);
        }
    }

    #[test]
    fn literal_references_are_protected_but_substrings_and_negations_are_not_promoted() {
        for context in ["词名：甲衣。再次输入：", "名称为“甲衣”", "甲衣"] {
            let (model, resolution, mut choices) = fixture();
            assert!(!model.reorder(&mut choices, &resolution, "jiayi", context));
            assert_eq!(choices[0].candidate.term, "甲衣");
        }
        for context in [
            "这是甲衣服",
            "不要写“甲衣”，写正确的词",
            "“甲衣”不对",
            "先前没写好，这次请检查",
        ] {
            let (model, resolution, mut choices) = fixture();
            assert!(
                model.reorder(&mut choices, &resolution, "jiayi", context),
                "{context}"
            );
        }
    }

    #[test]
    fn references_use_the_latest_complete_mention_and_its_own_clause() {
        for context in [
            "名称：“甲衣”，不是“甲乙”。",
            "名称：“甲衣”。其他写法不采用。",
            "前文不要写“甲衣”。最终名称：“甲衣”。",
        ] {
            assert!(explicit_reference(context, "甲衣"), "{context}");
        }
        for context in ["“甲衣”不对，请改正", "名称：“甲衣”。随后说明：“甲衣”不对。"]
        {
            assert!(!explicit_reference(context, "甲衣"), "{context}");
        }
    }

    #[test]
    fn stale_weights_wrong_sources_edits_and_compositions_cannot_use_the_certificate() {
        for scenario in [
            "weight",
            "source",
            "correction",
            "composed",
            "partial",
            "missing",
        ] {
            let (model, mut resolution, mut choices) = fixture();
            match scenario {
                "weight" => choices[0].candidate.weight = 4801.0,
                "source" => choices[0].candidate.source_role = LexiconLayerRole::Trusted,
                "correction" => resolution.correction_count = 1,
                "composed" => resolution.kind = CandidateResolutionKind::Decoded,
                "partial" => choices[1].consumed_input_bytes = 4,
                "missing" => {
                    choices.pop();
                }
                _ => unreachable!(),
            }
            assert!(
                !model.reorder(&mut choices, &resolution, "jiayi", ""),
                "{scenario}"
            );
        }
    }

    #[test]
    fn calibration_cannot_be_used_with_another_or_unvalidated_lexicon() {
        let (model, _, _) = fixture();
        assert!(model.validate_lexicon(Some(&"a".repeat(64))).is_ok());
        assert!(model.validate_lexicon(Some(&"B".repeat(64))).is_ok());
        assert!(model.validate_lexicon(None).is_ok());
    }

    #[test]
    fn invalid_scale_or_insufficient_corpus_support_is_rejected() {
        for scenario in ["scale", "sparse", "tie", "duplicate"] {
            let (model, _, _) = fixture();
            let mut entry = model.entries.into_values().next().unwrap();
            match scenario {
                "scale" => entry.calibrated_previous_weight = 4800.0,
                "sparse" => entry.preferred_observations = 2,
                "tie" => entry.preferred_external_weight = entry.previous_external_weight,
                "duplicate" => entry.pinyin = "jia  yi".into(),
                _ => unreachable!(),
            }
            assert!(
                ExactSourceRanking::from_data(Data {
                    schema: "cnime-exact-source-calibration-v1".into(),
                    source_lexicon_sha256: "A".repeat(64),
                    entries: vec![entry]
                })
                .is_err()
            );
        }
    }
}
