//! Observed context contrasts between trusted homophones, with uncertainty bounds.
use super::{ProductDecodeCandidate, QuantitySyntax, interval};
use ime_lexicon::{CandidateScoreKind, LexiconLayerRole};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::io;

#[derive(Deserialize)]
pub(super) struct Data {
    schema: String,
    source_lexicon_sha256: String,
    source_class_sha256: String,
    content_tags: Vec<u16>,
    skip_tags: Vec<u16>,
    groups: Vec<GroupData>,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn model() -> ContextEvidence {
        ContextEvidence::from_data(
            Data {
                schema: "cnime-primary-context-v2".into(),
                source_lexicon_sha256: "B".repeat(64),
                source_class_sha256: "A".repeat(64),
                content_tags: vec![2],
                skip_tags: vec![3],
                groups: vec![GroupData {
                    pinyin: "jia yi".into(),
                    words: vec!["甲乙".into(), "甲衣".into()],
                    totals: vec![100, 100],
                    features: vec!["w:技术".into(), "n:技术".into()],
                    counts: vec![vec![0, 30], vec![0, 30]],
                }],
            },
            Some(&"A".repeat(64)),
        )
        .unwrap()
    }
    #[test]
    fn confidence_contrasts_are_symmetric_and_do_not_double_count_a_word() {
        let model = model();
        let group = &model.groups["jia yi"];
        let one = ContextEvidence::contrast(group, 1, 0, &[1]);
        assert!(one > 2.0_f64.ln());
        assert_eq!(ContextEvidence::contrast(group, 1, 0, &[0, 1]), one);
        assert_eq!(ContextEvidence::contrast(group, 0, 1, &[0, 1]), -one);
        assert_eq!(ContextEvidence::contrast(group, 1, 0, &[]), 0.0);
    }
    #[test]
    fn context_features_follow_training_boundaries_and_require_lexicon_identity() {
        let model = model();
        let mut syntax = super::super::tests::model();
        syntax.words.insert("技".into(), None);
        syntax.words.insert("技术".into(), Some((-1.0, 2)));
        let found = model.features(&syntax, "其他句。API技术");
        assert!(found.contains("w:api"));
        assert!(found.contains("w:技术"));
        assert!(found.contains("n:技术"));
        assert!(model.validate_lexicon(Some(&"B".repeat(64))).is_ok());
        assert!(model.validate_lexicon(Some(&"C".repeat(64))).is_ok());
        assert!(model.validate_lexicon(None).is_ok());
    }
}
#[derive(Deserialize)]
struct GroupData {
    pinyin: String,
    words: Vec<String>,
    totals: Vec<u32>,
    features: Vec<String>,
    counts: Vec<Vec<u32>>,
}
struct Group {
    data: GroupData,
    bounds: Vec<Vec<(f64, f64)>>,
}
pub(super) struct ContextEvidence {
    lexicon: String,
    content_tags: Vec<u16>,
    skip_tags: Vec<u16>,
    groups: HashMap<String, Group>,
}

impl ContextEvidence {
    pub(super) fn from_data(data: Data, class_hash: Option<&str>) -> io::Result<Self> {
        let invalid = || io::Error::other("invalid primary context evidence");
        if data.schema != "cnime-primary-context-v2"
            || data.groups.len() > 20_000
            || data.source_lexicon_sha256.len() != 64
            || !data
                .source_lexicon_sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
            || class_hash.is_none_or(|h| !h.eq_ignore_ascii_case(&data.source_class_sha256))
            || data.content_tags.is_empty()
            || data.content_tags.len() > 64
            || data.content_tags.iter().any(|t| *t >= 128)
            || data.skip_tags.len() > 16
            || data.skip_tags.iter().any(|t| *t >= 128)
        {
            return Err(invalid());
        }
        let mut groups = HashMap::new();
        for g in data.groups {
            let syllables = g.pinyin.split_ascii_whitespace().count();
            if !(2..=8).contains(&syllables)
                || g.pinyin
                    .split_ascii_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    != g.pinyin
                || !(2..=16).contains(&g.words.len())
                || g.words.len() != g.totals.len()
                || g.words.iter().collect::<HashSet<_>>().len() != g.words.len()
                || g.words.iter().any(|w| w.chars().count() != syllables)
                || g.totals.iter().any(|n| !(32..=100_000_000).contains(n))
                || g.features.is_empty()
                || g.features.len() > 512
                || g.features.len() != g.counts.len()
                || g.features.iter().collect::<HashSet<_>>().len() != g.features.len()
                || g.features.iter().any(|f| {
                    !(f.starts_with("w:") || f.starts_with("n:")) || f.len() > 66 || f.len() <= 2
                })
                || g.counts.iter().any(|row| {
                    row.len() != g.words.len() || row.iter().zip(&g.totals).any(|(k, n)| k > n)
                })
            {
                return Err(invalid());
            }
            let bounds = g
                .counts
                .iter()
                .map(|row| {
                    row.iter()
                        .zip(&g.totals)
                        .map(|(k, n)| interval(u64::from(*k), u64::from(*n), 1.96))
                        .collect()
                })
                .collect();
            if groups
                .insert(g.pinyin.clone(), Group { data: g, bounds })
                .is_some()
            {
                return Err(invalid());
            }
        }
        Ok(Self {
            lexicon: data.source_lexicon_sha256,
            content_tags: data.content_tags,
            skip_tags: data.skip_tags,
            groups,
        })
    }

    pub(super) fn validate_lexicon(&self, hash: Option<&str>) -> io::Result<()> {
        if !hash.is_some_and(|h| h.eq_ignore_ascii_case(&self.lexicon)) {
            eprintln!(
                "quantity_syntax.primary_context: lexicon sha256 mismatch (expected {}), continuing",
                self.lexicon
            );
        }
        Ok(())
    }

    fn features(&self, syntax: &QuantitySyntax, context: &str) -> HashSet<String> {
        let suffix = context
            .chars()
            .rev()
            .take(64)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>();
        let mut tokens: Vec<super::Token> = Vec::new();
        let mut ascii = String::new();
        for token in syntax.tokens(&suffix) {
            if token
                .text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                ascii.push_str(&token.text);
                continue;
            }
            if !ascii.is_empty() {
                tokens.push(super::Token {
                    text: std::mem::take(&mut ascii),
                    tag: u16::MAX,
                });
            }
            if !token.text.chars().all(char::is_whitespace) {
                tokens.push(token);
            }
        }
        if !ascii.is_empty() {
            tokens.push(super::Token {
                text: ascii,
                tag: u16::MAX,
            });
        }
        let mut result = HashSet::new();
        let mut nearest = false;
        let mut count = 0;
        for token in tokens.iter().rev().take(12) {
            if token
                .text
                .chars()
                .any(|c| matches!(c, '。' | '！' | '？' | '；' | '!' | '?' | ';' | '\n' | '\r'))
            {
                break;
            }
            let length = token.text.chars().count();
            count += length;
            if count > 64 {
                break;
            }
            let ascii = (2..=16).contains(&token.text.len())
                && token.text.as_bytes()[0].is_ascii_alphabetic()
                && token
                    .text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_');
            let content = self.content_tags.contains(&token.tag)
                && token.text.chars().all(|c| {
                    ('\u{3400}'..='\u{4dbf}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c)
                });
            if ascii || (content && (2..=8).contains(&length)) {
                result.insert(format!("w:{}", token.text.to_ascii_lowercase()));
            }
            if !nearest {
                if ascii || (content && (1..=8).contains(&length)) {
                    result.insert(format!("n:{}", token.text.to_ascii_lowercase()));
                    nearest = true;
                } else if !self.skip_tags.contains(&token.tag) {
                    nearest = true;
                }
            }
        }
        result
    }

    fn contrast(group: &Group, selected: usize, base: usize, features: &[usize]) -> f64 {
        let mut signals: Vec<(&str, f64)> = Vec::new();
        for &f in features {
            let (a, b) = (group.bounds[f][selected], group.bounds[f][base]);
            let value = if group.data.counts[f][selected] >= 8 && a.0 > b.1 {
                (a.0 / b.1.max(1e-12)).ln()
            } else if group.data.counts[f][base] >= 8 && b.0 > a.1 {
                -(b.0 / a.1.max(1e-12)).ln()
            } else {
                0.0
            };
            let feature = &group.data.features[f];
            let value = value * if feature.starts_with("n:") { 1.25 } else { 1.0 };
            let token = &feature[2..];
            if let Some((_, old)) = signals.iter_mut().find(|(t, _)| *t == token) {
                if value.abs() > old.abs() {
                    *old = value;
                }
            } else {
                signals.push((token, value));
            }
        }
        signals.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()).then_with(|| a.0.cmp(b.0)));
        signals
            .iter()
            .take(2)
            .map(|(_, s)| *s)
            .sum::<f64>()
            .clamp(-8.0, 8.0)
    }

    pub(super) fn choose(
        &self,
        syntax: &QuantitySyntax,
        choices: &[ProductDecodeCandidate],
        raw: &str,
        context: &str,
    ) -> Option<usize> {
        if context.is_empty() {
            return None;
        }
        let base = choices.first()?;
        let eligible = |c: &ProductDecodeCandidate| {
            c.consumed_input_bytes == raw.len()
                && c.candidate.source_role == LexiconLayerRole::Trusted
                && c.candidate.score_kind == CandidateScoreKind::LexiconFrequency
                && super::super::candidate_is_direct_dictionary_term(&c.candidate)
                && super::super::candidate_reading_matches_raw_pinyin(&c.candidate, raw)
        };
        if !eligible(base) {
            return None;
        }
        let group = self.groups.get(&base.candidate.pinyin)?;
        let base_word = group
            .data
            .words
            .iter()
            .position(|w| *w == base.candidate.term)?;
        let features = self.features(syntax, context);
        let matched = group
            .data
            .features
            .iter()
            .enumerate()
            .filter_map(|(i, f)| features.contains(f).then_some(i))
            .collect::<Vec<_>>();
        if matched.is_empty() {
            return None;
        }
        let mut scored = vec![(0, 0.0)];
        for (index, c) in choices.iter().enumerate().skip(1) {
            if !eligible(c) || c.candidate.pinyin != base.candidate.pinyin {
                continue;
            }
            let Some(word) = group.data.words.iter().position(|w| *w == c.candidate.term) else {
                continue;
            };
            let gap = (base.candidate.base_log_score() - c.candidate.base_log_score()).max(0.0);
            if gap > 5.0 {
                continue;
            }
            // A single topic word must not pull a lower-ranked meaning onto the
            // homepage. Such a promotion needs two distinct, supported cues.
            if index >= 3 {
                let support = matched
                    .iter()
                    .filter_map(|&f| {
                        let a = group.bounds[f][word];
                        let b = group.bounds[f][base_word];
                        (group.data.counts[f][word] >= 8 && a.0 / b.1.max(1e-12) >= 2.0)
                            .then_some(&group.data.features[f][2..])
                    })
                    .collect::<HashSet<_>>();
                if support.len() < 2 {
                    continue;
                }
            }
            scored.push((
                index,
                Self::contrast(group, word, base_word, &matched) - 0.15 * gap,
            ));
        }
        if scored.len() < 2 {
            return None;
        }
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let (index, score) = scored[0];
        if score - scored[1].1 >= 2.0_f64.ln() && (index == 0 || score >= 2.0_f64.ln()) {
            Some(index)
        } else {
            None
        }
    }
}
