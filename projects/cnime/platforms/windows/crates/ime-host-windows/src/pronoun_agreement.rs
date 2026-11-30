//! Third-person pronoun agreement for the ta syllable (他/她/它).
//!
//! The left-to-right language models choose the pronoun before they read the words that usually
//! settle it (怀上了, 老公, 尾巴), and the dictionary weight, the n-gram's sentence start and the
//! neural model all favor 他: without this layer the validation sets never showed 她 or 它 first.
//! A small logistic model (a section of the primary language model file, trained by
//! `scripts/train-pronoun-agreement.py`) reads both sides of a pronoun position:
//!
//! - left (editor context and candidate prefix): the nearest earlier pronoun, and character pairs
//!   at least four characters back (the n-gram already reads the last three);
//! - right (the rest of the candidate): the characters up to the next pronoun, non-Han character
//!   or eight characters.
//!
//! Its evidence for each pronoun is the change of the pronoun's log probability caused by these
//! features. A candidate pays, per swappable pronoun position, how far its pronoun stays below the
//! best-supported one (at most `cap`), so the term only ever separates pronoun variants of one
//! text and never ranks a text above a different one. A position is swappable when replacing the
//! pronoun keeps a dictionary entry of the same reading (他 and 她, 他们 and 她们), which leaves
//! 他人, 他乡, 其他 and 吉他 alone. `python/cnime_train/pronoun_agreement.py` is the reference for
//! the features; both sides must produce identical strings.
use std::collections::HashMap;
use std::io;

use ime_lexicon::{Candidate, CandidateScoreKind, Lexicon, LexiconLayerRole, stable_candidate_id};

use crate::character_language::RequestContinuationScorer;

pub(crate) const PRONOUNS: [char; 3] = ['他', '她', '它'];
/// 其他/其它 and 吉他 are words, not pronouns.
const BLOCKERS: [char; 2] = ['其', '吉'];
const PRONOUN_WINDOW: usize = 32;
const NEAR_PRONOUN: usize = 8;
const LEFT_CUE_WINDOW: usize = 24;
const LEFT_SKIP: usize = 3;
const RIGHT_WINDOW: usize = 8;

fn han(character: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&character) || ('\u{4e00}'..='\u{9fff}').contains(&character)
}

pub(crate) fn pronoun_index(character: char) -> Option<usize> {
    PRONOUNS.iter().position(|pronoun| *pronoun == character)
}

/// A 他/她/它 that is not part of 其他/其它/吉他; `before` is the preceding character.
fn is_pronoun(character: char, before: Option<char>) -> bool {
    pronoun_index(character).is_some() && !before.is_some_and(|before| BLOCKERS.contains(&before))
}

/// Feature strings of one pronoun position, sorted and unique; `left` ends right before the
/// pronoun and `right` starts right after it.
pub(crate) fn features(left: &[char], right: &[char]) -> Vec<String> {
    let mut result = Vec::new();
    let start = left.len().saturating_sub(PRONOUN_WINDOW);
    for index in (start..left.len()).rev() {
        if is_pronoun(left[index], index.checked_sub(1).map(|before| left[before])) {
            let distance = left.len() - index;
            let prefix = if distance <= NEAR_PRONOUN { "pn:" } else { "pf:" };
            result.push(format!("{prefix}{}", left[index]));
            break;
        }
    }
    if left.len() >= LEFT_SKIP {
        let cues = &left[left.len().saturating_sub(LEFT_CUE_WINDOW)..left.len() - LEFT_SKIP];
        for pair in cues.windows(2) {
            if han(pair[0]) && han(pair[1]) {
                result.push(format!("l:{}{}", pair[0], pair[1]));
            }
        }
    }
    let span = right
        .iter()
        .take(RIGHT_WINDOW)
        .copied()
        .take_while(|character| han(*character) && pronoun_index(*character).is_none())
        .collect::<Vec<_>>();
    if let Some(first) = span.first() {
        result.push(format!("a1:{first}"));
    }
    if span.len() >= 2 {
        result.push(format!("a2:{}{}", span[0], span[1]));
    }
    for character in span.iter().skip(1) {
        result.push(format!("r1:{character}"));
    }
    for pair in span.windows(2) {
        result.push(format!("r2:{}{}", pair[0], pair[1]));
    }
    for triple in span.windows(3) {
        result.push(format!("r3:{}{}{}", triple[0], triple[1], triple[2]));
    }
    result.sort_unstable();
    result.dedup();
    result
}

/// 64-bit FNV-1a of the UTF-8 bytes (the feature key of the model section).
pub(crate) fn feature_hash(feature: &str) -> u64 {
    feature.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn log_softmax(values: [f64; 3]) -> [f64; 3] {
    let top = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let norm = top + values.iter().map(|value| (value - top).exp()).sum::<f64>().ln();
    values.map(|value| value - norm)
}

/// Per pronoun: log P(pronoun | features) - log P(pronoun | no features); `None` without a model
/// section.
pub(crate) fn evidence(
    scorer: &RequestContinuationScorer<'_>,
    left: &[char],
    right: &[char],
) -> Option<[f64; 3]> {
    let names = features(left, right);
    let (logits, bias) = scorer.pronoun_logits(names.iter().map(|name| feature_hash(name)))?;
    let (with, without) = (log_softmax(logits), log_softmax(bias));
    Some([0, 1, 2].map(|class| with[class] - without[class]))
}

/// Request-local lookups: whether a dictionary term keeps an entry of the same reading when the
/// pronoun at a character offset is replaced, and the evidence of a position, keyed by everything
/// its features can read (the last `PRONOUN_WINDOW` + 1 characters before it and the first
/// `RIGHT_WINDOW` after it), so the pronoun variants of one text share one evaluation.
#[derive(Default)]
pub(crate) struct SwapCache {
    swappable: HashMap<(String, String, usize), bool>,
    evidence: HashMap<(String, String), Option<[f64; 3]>>,
}

impl SwapCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn evidence(
        &mut self,
        scorer: &RequestContinuationScorer<'_>,
        left: &[char],
        right: &[char],
    ) -> Option<[f64; 3]> {
        // One more character than the pronoun window: it decides whether the window's first
        // character is the 他 of 其他.
        let left = &left[left.len().saturating_sub(PRONOUN_WINDOW + 1)..];
        let right = &right[..right.len().min(RIGHT_WINDOW)];
        *self
            .evidence
            .entry((left.iter().collect(), right.iter().collect()))
            .or_insert_with(|| evidence(scorer, left, right))
    }
}

fn swappable(
    lexicon: &Lexicon,
    term: &str,
    reading: &str,
    offset: usize,
    cache: &mut SwapCache,
) -> io::Result<bool> {
    let key = (term.to_owned(), reading.to_owned(), offset);
    if let Some(value) = cache.swappable.get(&key) {
        return Ok(*value);
    }
    let characters = term.chars().collect::<Vec<_>>();
    let mut value = false;
    for pronoun in PRONOUNS {
        if pronoun == characters[offset] {
            continue;
        }
        let mut swapped = characters.clone();
        swapped[offset] = pronoun;
        if lexicon
            .term_weight(&swapped.iter().collect::<String>(), reading)?
            .is_some()
        {
            value = true;
            break;
        }
    }
    cache.swappable.insert(key, value);
    Ok(value)
}

/// Character offsets of the candidate's swappable pronouns (module comment). `context` supplies
/// the character before a pronoun at the start.
pub(crate) fn pronoun_positions(
    lexicon: &Lexicon,
    context: &str,
    candidate: &Candidate,
    cache: &mut SwapCache,
) -> io::Result<Vec<usize>> {
    let mut positions = Vec::new();
    if !candidate.term.chars().any(|character| pronoun_index(character).is_some())
        || candidate.terms.concat() != candidate.term
        || candidate.terms.len() != candidate.term_pinyin.len()
    {
        return Ok(positions);
    }
    let mut before = context.chars().next_back();
    let mut at = 0;
    for (term, reading) in candidate.terms.iter().zip(&candidate.term_pinyin) {
        for (offset, character) in term.chars().enumerate() {
            if is_pronoun(character, before) && swappable(lexicon, term, reading, offset, cache)? {
                positions.push(at + offset);
            }
            before = Some(character);
        }
        at += term.chars().count();
    }
    Ok(positions)
}

/// The penalty of one position whose pronoun's evidence is `gap` below the best pronoun's: the
/// first `dead_zone` of the gap is free (weak, scattered cues do not move a pronoun) and the rest
/// is paid up to `cap`.
pub(crate) fn position_penalty(gap: f64, dead_zone: f64, cap: f64) -> f64 {
    (gap + dead_zone).min(0.0).max(-cap)
}

/// The agreement penalty of a text at the given pronoun positions: per position, its pronoun's
/// evidence minus the best pronoun's evidence (`position_penalty`). Zero without a model section.
#[allow(clippy::too_many_arguments)]
pub(crate) fn penalty(
    scorer: &RequestContinuationScorer<'_>,
    context: &str,
    text: &str,
    positions: &[usize],
    dead_zone: f64,
    cap: f64,
    cache: &mut SwapCache,
) -> f64 {
    if positions.is_empty() {
        return 0.0;
    }
    let characters = text.chars().collect::<Vec<_>>();
    let mut left = context.chars().collect::<Vec<_>>();
    let context_length = left.len();
    left.extend(&characters);
    let mut total = 0.0;
    for &position in positions {
        let Some(class) = pronoun_index(characters[position]) else {
            continue;
        };
        let Some(values) = cache.evidence(
            scorer,
            &left[..context_length + position],
            &characters[position + 1..],
        ) else {
            return 0.0;
        };
        let best = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        total += position_penalty(values[class] - best, dead_zone, cap);
    }
    total
}

/// The candidate with one pronoun position replaced by each other pronoun.
pub(crate) fn swapped_variants(candidate: &Candidate, positions: &[usize]) -> Vec<Candidate> {
    let mut variants = Vec::new();
    for &position in positions {
        let mut at = 0;
        let Some((index, offset)) = candidate.terms.iter().enumerate().find_map(|(index, term)| {
            let length = term.chars().count();
            let found = (position < at + length).then_some((index, position - at));
            at += length;
            found
        }) else {
            continue;
        };
        let characters = candidate.terms[index].chars().collect::<Vec<_>>();
        for pronoun in PRONOUNS {
            if pronoun == characters[offset] {
                continue;
            }
            let mut swapped = characters.clone();
            swapped[offset] = pronoun;
            let mut terms = candidate.terms.clone();
            terms[index] = swapped.into_iter().collect();
            let text = terms.concat();
            variants.push(Candidate {
                stable_id: stable_candidate_id(&text, &candidate.pinyin),
                term: text,
                pinyin: candidate.pinyin.clone(),
                weight: 0.0,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: candidate.lexical_coverage,
                terms,
                term_pinyin: candidate.term_pinyin.clone(),
            });
        }
    }
    variants
}

/// Two texts that differ only in pronouns at pronoun positions (same length, at least one).
pub(crate) fn pronoun_only_difference(context: &str, base: &str, challenger: &str) -> bool {
    let (base, challenger) = (
        base.chars().collect::<Vec<_>>(),
        challenger.chars().collect::<Vec<_>>(),
    );
    if base.len() != challenger.len() || base == challenger {
        return false;
    }
    let last = context.chars().next_back();
    base.iter()
        .zip(&challenger)
        .enumerate()
        .all(|(index, (left, right))| {
            let before = if index == 0 { last } else { Some(base[index - 1]) };
            left == right
                || (is_pronoun(*left, before) && pronoun_index(*right).is_some())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(text: &str) -> Vec<char> {
        text.chars().collect()
    }

    #[test]
    fn features_read_both_sides_like_the_reference() {
        // Left: the nearest pronoun (她, two characters back) and pairs at least four back.
        let left = chars("我妈昨天说她今天很累，");
        let right = chars("怀上了，下个月");
        // Same list as python/cnime_train/pronoun_agreement.py (code-point order).
        assert_eq!(
            features(&left, &right),
            [
                "a1:怀", "a2:怀上", "l:今天", "l:天说", "l:她今", "l:妈昨", "l:我妈", "l:昨天",
                "l:说她", "pn:她", "r1:上", "r1:了", "r2:上了", "r2:怀上", "r3:怀上了",
            ]
            .map(String::from)
        );
    }

    #[test]
    fn features_skip_compound_words_and_stop_at_the_next_pronoun() {
        // 其他 is not an earlier pronoun; the right span ends at the next pronoun.
        assert_eq!(features(&chars("其他"), &chars("说她")), ["a1:说"].map(String::from));
        // A pronoun far back is a far feature.
        let left = chars("她来了以后我们一起去吃了晚饭然后");
        assert!(features(&left, &[]).contains(&"pf:她".to_owned()));
        assert!(features(&[], &[]).is_empty());
    }

    #[test]
    fn weak_gaps_are_free_and_strong_ones_are_capped() {
        assert_eq!(position_penalty(0.0, 1.0, 4.0), 0.0);
        assert_eq!(position_penalty(-0.8, 1.0, 4.0), 0.0);
        assert!((position_penalty(-2.5, 1.0, 4.0) + 1.5).abs() < 1e-12);
        assert_eq!(position_penalty(-9.0, 1.0, 4.0), -4.0);
        assert!((position_penalty(-0.3, 0.0, 4.0) + 0.3).abs() < 1e-12);
    }

    #[test]
    fn hash_is_64_bit_fnv1a() {
        assert_eq!(feature_hash(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(feature_hash("a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn pronoun_only_differences_respect_compound_words() {
        assert!(pronoun_only_difference("", "他怀上了", "她怀上了"));
        assert!(pronoun_only_difference("我说", "他们来了", "它们来了"));
        assert!(!pronoun_only_difference("", "他怀上了", "他淮上了"));
        assert!(!pronoun_only_difference("", "其他人", "其它人"));
        assert!(!pronoun_only_difference("其", "他", "它"));
        assert!(!pronoun_only_difference("", "他", "他"));
    }
}
