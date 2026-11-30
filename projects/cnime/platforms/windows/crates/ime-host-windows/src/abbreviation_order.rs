//! Abbreviation entries after a Han context (rule S′, docs/132).
//!
//! An abbreviation such as `cl` has dozens of whole entries (处理, 成立, 测量, ...) and the
//! abbreviation lexicon orders them by corpus frequency alone. After a Han context the character
//! model knows which of them continues the sentence, so the entries are ordered by
//! `ln(weight) + LANGUAGE_WEIGHT * log P(entry | context)`. Without a context the frequency order
//! is kept: the sentence-start probability favours words that open a sentence, which is no better
//! prior for a word on its own (docs/132).

use ime_lexicon::Candidate;

/// Weight of the character model's natural-log probability against `ln(weight)`, chosen on the
/// validation abbreviation cases with a context (docs/132).
pub(crate) const LANGUAGE_WEIGHT: f64 = 0.5;

/// Orders `candidates` by the combined score, keeping the lexicon order on ties. `language[i]`
/// is the log probability of `candidates[i]`.
pub(crate) fn order(candidates: &mut Vec<Candidate>, language: &[f64]) {
    if candidates.len() != language.len() || candidates.len() < 2 {
        return;
    }
    let score = |index: usize| {
        f64::from(candidates[index].weight.max(f32::MIN_POSITIVE)).ln()
            + LANGUAGE_WEIGHT * language[index]
    };
    let mut indices = (0..candidates.len()).collect::<Vec<_>>();
    indices.sort_by(|&a, &b| score(b).total_cmp(&score(a)).then(a.cmp(&b)));
    let mut slots = std::mem::take(candidates)
        .into_iter()
        .map(Some)
        .collect::<Vec<_>>();
    *candidates = indices
        .into_iter()
        .filter_map(|index| slots[index].take())
        .collect();
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_lexicon::{CandidateScoreKind, DecodedLexicalCoverage, LexiconLayerRole};

    fn entry(term: &str, weight: f32) -> Candidate {
        Candidate {
            stable_id: 0,
            term: term.into(),
            pinyin: String::new(),
            weight,
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 2,
            },
            terms: vec![term.into()],
            term_pinyin: Vec::new(),
        }
    }

    #[test]
    fn the_character_model_orders_entries_against_their_frequency() {
        let mut candidates = vec![entry("成立", 40_000.0), entry("处理", 30_000.0), entry("测量", 20_000.0)];
        // 处理 is far likelier after the context; 测量 a little likelier than 成立, not enough to
        // outweigh its lower frequency.
        order(&mut candidates, &[-12.0, -6.0, -11.5]);
        let terms = candidates.iter().map(|c| c.term.as_str()).collect::<Vec<_>>();
        assert_eq!(terms, ["处理", "成立", "测量"]);
    }

    #[test]
    fn ties_keep_the_lexicon_order() {
        let mut candidates = vec![entry("甲", 1.0), entry("乙", 1.0)];
        order(&mut candidates, &[-3.0, -3.0]);
        assert_eq!(candidates[0].term, "甲");
    }
}
