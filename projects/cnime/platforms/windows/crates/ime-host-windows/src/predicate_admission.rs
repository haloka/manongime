//! Reject a short homophonic predicate only with contrasting object-use evidence.
use super::{
    ProductDecodeCandidate, QuantitySyntax, exact_source_ranking::explicit_reference, interval,
};
use ime_lexicon::{Candidate, CandidateResolution, CandidateResolutionKind, CandidateScoreKind};
use serde::Deserialize;
use std::collections::HashMap;
use std::io;

#[derive(Deserialize)]
pub(super) struct Data {
    schema: String,
    noun_tags: Vec<u16>,
    ending_tags: Vec<u16>,
    profiles: HashMap<String, [u64; 2]>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_lexicon::{DecodedLexicalCoverage, LexiconLayerRole};

    fn fixture() -> (
        QuantitySyntax,
        PredicateAdmission,
        CandidateResolution,
        Vec<ProductDecodeCandidate>,
    ) {
        let mut syntax = super::super::tests::model();
        for (word, tag) in [("甲", 2), ("乙", 2), ("丙", 5), ("名", 6), ("名词", 6)] {
            syntax.words.insert(word.into(), Some((-1.0, tag)));
        }
        let model = PredicateAdmission::from_data(Data {
            schema: "cnime-predicate-admission-v1".into(),
            noun_tags: vec![6],
            ending_tags: vec![2, 5],
            profiles: HashMap::from([("甲乙".into(), [676, 127]), ("甲丙".into(), [57, 1])]),
        })
        .unwrap();
        let paths = ["甲乙", "甲丙"]
            .into_iter()
            .map(|head| {
                let term = format!("{head}名词");
                Candidate {
                    stable_id: ime_lexicon::stable_candidate_id(&term, "jia yi ming ci"),
                    term,
                    pinyin: "jia yi ming ci".into(),
                    weight: 12.0,
                    score_kind: CandidateScoreKind::DecoderLogScore,
                    source_role: LexiconLayerRole::Trusted,
                    lexical_coverage: DecodedLexicalCoverage {
                        covered_syllables: 4,
                        total_syllables: 4,
                    },
                    terms: vec![head.into(), "名词".into()],
                    term_pinyin: vec!["jia yi".into(), "ming ci".into()],
                }
            })
            .collect::<Vec<_>>();
        let choices = paths
            .iter()
            .map(|c| ProductDecodeCandidate {
                candidate: c.clone(),
                consumed_input_bytes: 11,
            })
            .collect();
        let resolution = CandidateResolution {
            candidates: paths,
            consumed_input_bytes: 11,
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_count: 0,
            correction_cost: 0,
        };
        (syntax, model, resolution, choices)
    }

    #[test]
    fn noun_object_evidence_rejects_only_complete_bad_head() {
        let (syntax, model, resolution, mut choices) = fixture();
        let winner = choices[0].candidate.clone();
        let mut partial = choices[1].clone();
        partial.consumed_input_bytes = 5;
        choices.push(partial);
        assert_eq!(
            model.admit(&syntax, &mut choices, &resolution, "jiayimingci", ""),
            1
        );
        assert_eq!(choices[0].candidate, winner);
        assert_eq!(choices[1].consumed_input_bytes, 5);
    }

    #[test]
    fn literal_unknown_and_supported_resultatives_are_preserved() {
        for scenario in [
            "literal",
            "unknown",
            "supported",
            "weak-positive",
            "direct-word",
            "different-tail",
            "correction",
        ] {
            let (syntax, mut model, mut resolution, mut choices) = fixture();
            let mut context = "";
            match scenario {
                "literal" => context = "请照录“甲丙名词”。",
                "unknown" => {
                    model.0.profiles.remove("甲丙");
                }
                "supported" => {
                    model.0.profiles.insert("甲丙".into(), [100, 25]);
                }
                "weak-positive" => {
                    model.0.profiles.insert("甲乙".into(), [100, 7]);
                }
                "direct-word" => {
                    choices[1].candidate.score_kind = CandidateScoreKind::LexiconFrequency
                }
                "different-tail" => choices[1].candidate.term = "甲丙名次".into(),
                "correction" => resolution.correction_count = 1,
                _ => (),
            }
            assert_eq!(
                model.admit(&syntax, &mut choices, &resolution, "jiayimingci", context),
                0,
                "{scenario}"
            );
        }
    }

    #[test]
    fn malformed_statistics_fail_closed() {
        for counts in [[31, 0], [100, 101], [100_000_001, 1]] {
            assert!(
                PredicateAdmission::from_data(Data {
                    schema: "cnime-predicate-admission-v1".into(),
                    noun_tags: vec![6],
                    ending_tags: vec![2, 5],
                    profiles: HashMap::from([("甲乙".into(), counts)])
                })
                .is_err()
            );
        }
    }
}

pub(super) struct PredicateAdmission(Data);

impl PredicateAdmission {
    pub(super) fn from_data(data: Data) -> io::Result<Self> {
        if data.schema != "cnime-predicate-admission-v1"
            || data.profiles.len() > 20_000
            || data.noun_tags.is_empty()
            || data.noun_tags.len() > 32
            || data.ending_tags.is_empty()
            || data.ending_tags.len() > 32
            || data
                .noun_tags
                .iter()
                .chain(&data.ending_tags)
                .any(|t| *t >= 128)
            || data.profiles.iter().any(|(word, [n, k])| {
                word.chars().count() != 2 || *n < 32 || *n > 100_000_000 || k > n
            })
        {
            return Err(io::Error::other("invalid predicate admission evidence"));
        }
        Ok(Self(data))
    }

    fn dominates(&self, good: &str, weak: &str) -> bool {
        let (Some([n, k]), Some([other_n, other_k])) =
            (self.0.profiles.get(good), self.0.profiles.get(weak))
        else {
            return false;
        };
        let lower = interval(*k, *n, 1.96).0;
        let upper = interval(*other_k, *other_n, 1.96).1;
        *k >= 8 && upper < 0.1 && lower > upper
    }

    fn parts<'a>(
        &self,
        syntax: &QuantitySyntax,
        candidate: &'a Candidate,
    ) -> Option<(&'a str, &'a str)> {
        if candidate.score_kind != CandidateScoreKind::DecoderLogScore
            || !candidate.source_role.is_trusted()
            || !candidate.base_log_score().is_finite()
            || !(3..=8).contains(&candidate.term.chars().count())
            || candidate.terms.concat() != candidate.term
            || candidate.term_pinyin.join(" ") != candidate.pinyin
            || candidate.pinyin.split_ascii_whitespace().count() != candidate.term.chars().count()
        {
            return None;
        }
        let split = candidate.term.char_indices().nth(2)?.0;
        let (head, tail) = candidate.term.split_at(split);
        let mut chars = head.chars();
        let tag = |c: char| {
            syntax
                .words
                .get(&c.to_string())
                .and_then(|v| *v)
                .map(|(_, t)| t)
        };
        if !tag(chars.next()?).is_some_and(|t| syntax.roles.verbs.contains(&t))
            || !tag(chars.next()?).is_some_and(|t| self.0.ending_tags.contains(&t))
        {
            return None;
        }
        let tail_tokens = syntax.tokens(tail);
        if tail_tokens.is_empty()
            || !tail_tokens
                .iter()
                .all(|t| self.0.noun_tags.contains(&t.tag))
        {
            return None;
        }
        Some((head, tail))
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
            || resolution.consumed_input_bytes != raw.len()
        {
            return 0;
        }
        let Some(winner) = choices
            .first()
            .filter(|c| c.consumed_input_bytes == raw.len())
            .map(|c| c.candidate.clone())
        else {
            return 0;
        };
        let Some((head, tail)) = self.parts(syntax, &winner) else {
            return 0;
        };
        if !super::super::candidate_reading_matches_raw_pinyin(&winner, raw) {
            return 0;
        }
        let before = choices.len();
        choices.retain(|choice| {
            let other = &choice.candidate;
            if choice.consumed_input_bytes != raw.len()
                || other.stable_id == winner.stable_id
                || other.pinyin != winner.pinyin
                || explicit_reference(context, &other.term)
            {
                return true;
            }
            let Some((other_head, other_tail)) = self.parts(syntax, other) else {
                return true;
            };
            other_tail != tail
                || head.chars().next() != other_head.chars().next()
                || !self.dominates(head, other_head)
        });
        before - choices.len()
    }
}
