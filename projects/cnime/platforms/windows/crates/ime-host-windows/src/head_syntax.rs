//! Select an observed leading function word using corpus-conditioned evidence.
//! This replaces a pure unigram preference only; no phrase or character gets a fixed bonus.
use super::{ProductDecodeCandidate, QuantitySyntax, interval};
use ime_lexicon::{
    Candidate, CandidateResolution, CandidateResolutionKind, CandidateScoreKind, Lexicon,
    LexiconLayerRole,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::io;

const MIN_CONTEXT_COUNT: u64 = 64;
const MAX_BASE_GAP: f64 = 3.0;

#[derive(Deserialize)]
pub(super) struct HeadSyntaxData {
    schema: String,
    tag_count: u16,
    head_tags: Vec<u16>,
    function_tags: Vec<u16>,
    counts: HashMap<String, HashMap<String, u64>>,
    uncertain_tags: Vec<u16>,
    verb_tag: u16,
    predicate_evidence: HashMap<String, [u64; 3]>,
}

pub(super) struct HeadSyntax {
    data: HeadSyntaxData,
}

impl HeadSyntax {
    pub(super) fn is_function_tag(&self, tag: u16) -> bool {
        self.data.function_tags.contains(&tag)
    }
    pub(super) fn from_data(
        data: HeadSyntaxData,
        words: &HashMap<String, Option<(f64, u16)>>,
    ) -> io::Result<Self> {
        let invalid = || io::Error::other("invalid head syntax evidence");
        if data.schema != "cnime-head-syntax-v1"
            || !(1..=128).contains(&data.tag_count)
            || data.head_tags.is_empty()
            || data.head_tags.len() > 16
            || data.function_tags.len() > 32
            || data
                .head_tags
                .iter()
                .chain(&data.function_tags)
                .any(|tag| *tag >= data.tag_count)
            || data.verb_tag >= data.tag_count
            || data.uncertain_tags.len() > 8
            || data.uncertain_tags.iter().any(|tag| *tag >= data.tag_count)
            || data.predicate_evidence.len() > 50_000
            || data.counts.len() > 512
            || data.counts.values().map(HashMap::len).sum::<usize>() > 500_000
        {
            return Err(invalid());
        }
        for (word, [n, before, after]) in &data.predicate_evidence {
            if !(2..=8).contains(&word.chars().count())
                || *n < 64
                || *n > 100_000_000
                || before > n
                || after > n
                || words
                    .get(word)
                    .and_then(|v| *v)
                    .is_none_or(|(_, tag)| !data.uncertain_tags.contains(&tag))
            {
                return Err(invalid());
            }
        }
        for (head, profile) in &data.counts {
            if head.chars().count() != 1
                || words
                    .get(head)
                    .and_then(|v| *v)
                    .is_none_or(|(_, tag)| !data.head_tags.contains(&tag))
                || profile.len() > 16_384
            {
                return Err(invalid());
            }
            for (key, count) in profile {
                let fields = key.split('/').collect::<Vec<_>>();
                if *count == 0
                    || *count > 100_000_000
                    || key.len() > 64
                    || !(2..=3).contains(&fields.len())
                    || fields[0]
                        .parse::<u16>()
                        .ok()
                        .is_none_or(|t| t >= data.tag_count)
                {
                    return Err(invalid());
                }
                if fields[1] == "*" {
                    if fields.len() != 2 {
                        return Err(invalid());
                    }
                } else {
                    let tag = fields[1].parse::<u16>().map_err(|_| invalid())?;
                    if tag >= data.tag_count || fields.len() != 3 {
                        return Err(invalid());
                    }
                    if !fields[2].is_empty()
                        && (!data.function_tags.contains(&tag)
                            || words
                                .get(fields[2])
                                .and_then(|v| *v)
                                .is_none_or(|(_, t)| t != tag))
                    {
                        return Err(invalid());
                    }
                }
            }
        }
        Ok(Self { data })
    }

    fn count(&self, head: &str, key: &str) -> u64 {
        self.data
            .counts
            .get(head)
            .and_then(|p| p.get(key))
            .copied()
            .unwrap_or(0)
    }

    fn dominates(&self, alternate: u64, base: u64) -> bool {
        if alternate < MIN_CONTEXT_COUNT {
            return false;
        }
        let n = alternate + base;
        interval(alternate, n, 1.96).0 > interval(base, n, 1.96).1
    }

    fn effective_tag(&self, token: &super::Token) -> u16 {
        if self.data.uncertain_tags.contains(&token.tag)
            && let Some([n, before, after]) = self.data.predicate_evidence.get(&token.text)
            && *before >= 8
            && *after >= 8
            && interval(*before, *n, 1.96).0 > 0.025
            && interval(*after, *n, 1.96).0 > 0.05
        {
            self.data.verb_tag
        } else {
            token.tag
        }
    }

    fn context_completes_word(syntax: &QuantitySyntax, context: &str, head: &str) -> bool {
        let suffix = context.chars().rev().take(3).collect::<Vec<_>>();
        (1..=suffix.len()).any(|n| {
            let text = suffix[..n].iter().rev().collect::<String>() + head;
            syntax
                .words
                .get(&text)
                .and_then(|v| *v)
                .is_some_and(|(score, _)| score - syntax.default_score >= 32_f64.ln())
        })
    }

    pub(super) fn reorder(
        &self,
        syntax: &QuantitySyntax,
        lexicon: &Lexicon,
        choices: &mut Vec<ProductDecodeCandidate>,
        resolution: &CandidateResolution,
        raw: &str,
        context: &str,
        limit: usize,
    ) -> io::Result<bool> {
        if resolution.kind != CandidateResolutionKind::Decoded
            || resolution.correction_count != 0
            || resolution.consumed_input_bytes != raw.len()
        {
            return Ok(false);
        }
        let Some(shown) = choices
            .first()
            .filter(|c| c.consumed_input_bytes == raw.len())
            .map(|c| &c.candidate)
        else {
            return Ok(false);
        };
        if !(3..=8).contains(&shown.term.chars().count())
            || shown.terms.first().is_none_or(|w| w.chars().count() != 1)
        {
            return Ok(false);
        }
        let head = shown.term.chars().next().unwrap().to_string();
        if !self.data.counts.contains_key(&head)
            || Self::context_completes_word(syntax, context, &head)
        {
            return Ok(false);
        }
        let tail = &shown.term[head.len()..];
        let tokens = syntax.tokens(tail);
        // A two-token local window cannot justify a change in a longer sentence.
        if tokens.is_empty()
            || tokens.len() > 2
            || tokens.iter().any(|t| t.tag >= self.data.tag_count)
        {
            return Ok(false);
        }
        let first_tag = self.effective_tag(&tokens[0]);
        let key = if tokens.len() == 1 {
            format!("{}/*", first_tag)
        } else {
            format!(
                "{}/{}/{}",
                first_tag,
                tokens[1].tag,
                if self.data.function_tags.contains(&tokens[1].tag) {
                    tokens[1].text.as_str()
                } else {
                    ""
                }
            )
        };
        let base_count = self.count(&head, &key);
        let Some(first_syllable) = shown.pinyin.split_ascii_whitespace().next() else {
            return Ok(false);
        };
        let heads = lexicon.query_dictionary_key(first_syllable, 64)?;
        let frequency = |text: &str| {
            heads
                .iter()
                .find(|c| c.term == text && c.source_role == LexiconLayerRole::Trusted)
                .map(Candidate::base_log_score)
        };
        let Some(base_frequency) = frequency(&head) else {
            return Ok(false);
        };
        let mut selected: Option<(&Candidate, u64)> = None;
        for base in resolution
            .candidates
            .iter()
            .take(64)
            .filter(|c| c.term == shown.term && valid_path(c, raw))
        {
            for candidate in resolution.candidates.iter().take(64) {
                if !valid_path(candidate, raw)
                    || candidate.pinyin != base.pinyin
                    || candidate.term_pinyin != base.term_pinyin
                    || candidate.terms.len() != base.terms.len()
                    || candidate.terms[1..] != base.terms[1..]
                    || candidate.lexical_coverage != base.lexical_coverage
                    || candidate.terms[0] == head
                    || candidate.term.get(candidate.terms[0].len()..) != Some(tail)
                {
                    continue;
                }
                let other_head = &candidate.terms[0];
                let count = self.count(other_head, &key);
                if !self.dominates(count, base_count) {
                    continue;
                }
                let Some(other_frequency) = frequency(other_head) else {
                    continue;
                };
                let gap = base.base_log_score() - candidate.base_log_score();
                // Do not borrow a different segmentation's score or override a grammatical
                // bonus: every score component except the single head's unigram must agree.
                if gap.abs() > MAX_BASE_GAP
                    || (gap - (base_frequency - other_frequency)).abs() > 0.02
                {
                    continue;
                }
                if selected.is_none_or(|(previous, n)| {
                    count > n
                        || (count == n && candidate.base_log_score() > previous.base_log_score())
                }) {
                    selected = Some((candidate, count));
                }
            }
        }
        let Some((candidate, _)) = selected else {
            return Ok(false);
        };
        if let Some(pos) = choices.iter().position(|c| {
            c.candidate.stable_id == candidate.stable_id && c.consumed_input_bytes == raw.len()
        }) {
            let choice = choices.remove(pos);
            choices.insert(0, choice);
        } else {
            if choices
                .iter()
                .filter(|c| c.consumed_input_bytes == raw.len())
                .count()
                >= 3
            {
                return Ok(false);
            }
            if choices.len() >= limit {
                // The generic leading-character filler runs before this selector. Reserve a
                // complete slot by dropping only its last optional single-character fallback;
                // never evict an existing whole, real word prefix, or first-page escape hatch.
                if limit < 5
                    || choices.len() != limit
                    || choices.last().is_none_or(|last| {
                        last.candidate.term.chars().count() != 1
                            || last.consumed_input_bytes != first_syllable.len()
                            || last.consumed_input_bytes >= raw.len()
                    })
                {
                    return Ok(false);
                }
                choices.pop();
            }
            choices.insert(
                0,
                ProductDecodeCandidate {
                    candidate: candidate.clone(),
                    consumed_input_bytes: raw.len(),
                },
            );
        }
        Ok(true)
    }
}

fn valid_path(candidate: &Candidate, raw: &str) -> bool {
    candidate.source_role == LexiconLayerRole::Trusted
        && candidate.score_kind == CandidateScoreKind::DecoderLogScore
        && candidate.base_log_score().is_finite()
        && candidate.terms.len() >= 2
        && candidate.terms.len() == candidate.term_pinyin.len()
        && candidate.terms[0].chars().count() == 1
        && candidate.term_pinyin[0].split_ascii_whitespace().count() == 1
        && candidate.terms.concat() == candidate.term
        && candidate.term_pinyin.join(" ") == candidate.pinyin
        && candidate
            .pinyin
            .split_ascii_whitespace()
            .collect::<String>()
            == raw
        && candidate
            .terms
            .iter()
            .zip(&candidate.term_pinyin)
            .all(|(w, p)| w.chars().count() == p.split_ascii_whitespace().count())
}

#[cfg(test)]
mod tests {
    use super::super::Roles;
    use super::*;

    fn fixture() -> (
        QuantitySyntax,
        Lexicon,
        CandidateResolution,
        Vec<ProductDecodeCandidate>,
    ) {
        let mut words = HashMap::new();
        for (word, tag) in [
            ("一", 0),
            ("已", 3),
            ("以", 4),
            ("发布", 5),
            ("的", 2),
            ("就", 3),
            ("周一", 6),
        ] {
            for (i, _) in word.char_indices().skip(1) {
                words.entry(word[..i].to_owned()).or_insert(None);
            }
            words.insert(word.into(), Some((-2.0, tag)));
        }
        let data = HeadSyntaxData {
            schema: "cnime-head-syntax-v1".into(),
            tag_count: 8,
            head_tags: vec![0, 3, 4],
            function_tags: vec![0, 2, 3, 4],
            uncertain_tags: vec![5],
            verb_tag: 1,
            predicate_evidence: HashMap::from([("发布".into(), [200, 30, 50])]),
            counts: HashMap::from([
                (
                    "一".into(),
                    HashMap::from([("1/2/的".into(), 80), ("1/3/就".into(), 800)]),
                ),
                (
                    "已".into(),
                    HashMap::from([("1/2/的".into(), 640), ("1/3/就".into(), 8)]),
                ),
                ("以".into(), HashMap::from([("1/2/的".into(), 75)])),
            ]),
        };
        let model = HeadSyntax::from_data(data, &words).unwrap();
        let syntax = QuantitySyntax {
            roles: Roles {
                pronoun: 7,
                adverb: 3,
                quantity: 0,
                classifier: 6,
                verbs: vec![1],
            },
            words,
            profiles: HashMap::new(),
            default_score: -10.0,
            maximum_gap: 1.25,
            z: 1.96,
            display_admission: None,
            word_associations: None,
            head_syntax: Some(model),
            exact_source: None,
            predicate_admission: None,
            primary_context: None,
            boundary_admission: None,
            composition_evidence: None,
            path_sequence: None,
        };
        let entries = [("一", 10_000.0), ("已", 1_000.0), ("以", 2_000.0)]
            .into_iter()
            .map(|(term, weight)| ime_lexicon::SourceEntry {
                term: term.into(),
                pinyin: "yi".into(),
                weight,
            })
            .collect::<Vec<_>>();
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let path = |head: &str, frequency: f32| Candidate {
            stable_id: ime_lexicon::stable_candidate_id(&format!("{head}发布的"), "yi fa bu de"),
            term: format!("{head}发布的"),
            pinyin: "yi fa bu de".into(),
            weight: frequency.ln() + 10.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 4,
            },
            terms: vec![head.into(), "发布".into(), "的".into()],
            term_pinyin: vec!["yi".into(), "fa bu".into(), "de".into()],
        };
        let candidates = vec![
            path("一", 10_000.0),
            path("以", 2_000.0),
            path("已", 1_000.0),
        ];
        let choices = vec![
            ProductDecodeCandidate {
                candidate: candidates[0].clone(),
                consumed_input_bytes: 8,
            },
            ProductDecodeCandidate {
                candidate: lexicon.query_dictionary_key("yi", 1).unwrap().remove(0),
                consumed_input_bytes: 2,
            },
        ];
        let resolution = CandidateResolution {
            candidates,
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 8,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        (syntax, lexicon, resolution, choices)
    }

    #[test]
    fn learns_head_preference_without_borrowing_candidate_score_or_consumption() {
        let (syntax, lexicon, resolution, mut choices) = fixture();
        let base = choices[0].candidate.clone();
        let selected = resolution.candidates[2].clone();
        assert!(
            syntax
                .reorder_head(&lexicon, &mut choices, &resolution, "yifabude", "", 16)
                .unwrap()
        );
        assert_eq!(choices[0].candidate, selected);
        assert_eq!(choices[0].consumed_input_bytes, 8);
        assert_eq!(choices[1].candidate, base);
        assert_eq!(choices[2].consumed_input_bytes, 2);
    }

    #[test]
    fn respects_cross_context_word_and_conditional_neighbor() {
        let (syntax, lexicon, mut resolution, initial) = fixture();
        let mut choices = initial.clone();
        assert!(
            !syntax
                .reorder_head(&lexicon, &mut choices, &resolution, "yifabude", "上周", 16)
                .unwrap()
        );
        assert_eq!(choices[0].candidate, initial[0].candidate);
        for c in &mut resolution.candidates {
            c.term = c.term.replace('的', "就");
            c.pinyin = "yi fa bu jiu".into();
            c.terms[2] = "就".into();
            c.term_pinyin[2] = "jiu".into();
        }
        resolution.consumed_input_bytes = 9;
        choices[0].candidate = resolution.candidates[0].clone();
        choices[0].consumed_input_bytes = 9;
        assert!(
            !syntax
                .reorder_head(&lexicon, &mut choices, &resolution, "yifabujiu", "", 16)
                .unwrap()
        );
        assert_eq!(choices[0].candidate.term, "一发布就");
    }

    #[test]
    fn abstains_for_weak_evidence_unsupported_word_roles_and_longer_clauses() {
        let (mut syntax, lexicon, resolution, initial) = fixture();
        let model = syntax.head_syntax.as_mut().unwrap();
        assert!(model.dominates(641, 523));
        assert!(!model.dominates(5, 0));
        assert!(!model.dominates(100, 99));
        model
            .data
            .predicate_evidence
            .insert("发布".into(), [200, 2, 50]);
        let mut choices = initial.clone();
        assert!(
            !syntax
                .reorder_head(&lexicon, &mut choices, &resolution, "yifabude", "", 16)
                .unwrap()
        );
        syntax
            .head_syntax
            .as_mut()
            .unwrap()
            .data
            .predicate_evidence
            .insert("发布".into(), [200, 30, 50]);
        let mut decoded = resolution.clone();
        for c in &mut decoded.candidates {
            c.term.push('的');
            c.pinyin.push_str(" de");
            c.terms.push("的".into());
            c.term_pinyin.push("de".into());
            c.lexical_coverage.total_syllables = 5;
        }
        decoded.consumed_input_bytes = 10;
        choices[0].candidate = decoded.candidates[0].clone();
        choices[0].consumed_input_bytes = 10;
        assert!(
            !syntax
                .reorder_head(&lexicon, &mut choices, &decoded, "yifabudede", "", 16)
                .unwrap()
        );
    }

    #[test]
    fn does_not_override_other_scoring_evidence_edits_or_a_full_homepage() {
        let (syntax, lexicon, resolution, initial) = fixture();
        for scenario in [
            "bonus",
            "correction",
            "full",
            "untrusted",
            "limit",
            "unknown-reading",
        ] {
            let mut r = resolution.clone();
            let mut choices = initial.clone();
            let mut limit = 16;
            match scenario {
                "bonus" => r.candidates[2].weight += 1.0,
                "correction" => r.correction_count = 1,
                "full" => {
                    choices.push(ProductDecodeCandidate {
                        candidate: r.candidates[1].clone(),
                        consumed_input_bytes: 8,
                    });
                    choices.push(choices[0].clone());
                }
                "untrusted" => r.candidates[2].source_role = LexiconLayerRole::RecallOnly,
                "limit" => limit = choices.len(),
                "unknown-reading" => r.candidates[2].term_pinyin[0] = "e".into(),
                _ => unreachable!(),
            }
            assert!(
                !syntax
                    .reorder_head(&lexicon, &mut choices, &r, "yifabude", "", limit)
                    .unwrap(),
                "{scenario}"
            );
            assert_eq!(choices[0].candidate, initial[0].candidate);
        }
    }

    #[test]
    fn a_saturated_single_character_filler_cannot_hide_the_supported_whole() {
        let (syntax, lexicon, resolution, mut choices) = fixture();
        let partial = choices[1].clone();
        while choices.len() < 8 {
            choices.push(partial.clone());
        }
        assert!(
            syntax
                .reorder_head(&lexicon, &mut choices, &resolution, "yifabude", "", 8)
                .unwrap()
        );
        assert_eq!(choices.len(), 8);
        assert_eq!(choices[0].candidate.term, "已发布的");
        assert_eq!(choices[1].candidate.term, "一发布的");
        assert_eq!(choices[2].candidate, partial.candidate);
        let (_, _, _, mut no_room) = fixture();
        while no_room.len() < 8 {
            no_room.push(partial.clone());
        }
        no_room[7].candidate.term = "一发".into();
        no_room[7].consumed_input_bytes = 4;
        assert!(
            !syntax
                .reorder_head(&lexicon, &mut no_room, &resolution, "yifabude", "", 8)
                .unwrap()
        );
    }
}
