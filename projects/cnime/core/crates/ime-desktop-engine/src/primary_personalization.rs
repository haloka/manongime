//! Apply bounded user/context evidence only after the actual primary admission gates.
use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Promotion {
    #[default]
    None,
    Literal,
    ContextLearning,
    GlobalLearning,
}

impl Promotion {
    pub fn personal(self) -> bool {
        matches!(self, Self::ContextLearning | Self::GlobalLearning)
    }
}

pub fn explicit_reference(context: &str, term: &str) -> bool {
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

/// The user's own choices among these complete candidates, counted apart with and without text
/// before the cursor (docs/126): one chosen at least twice, and more than twice as often as
/// the one shown first, is shown first in every context of its class.
fn long_term_choice(
    choices: &[ProductDecodeCandidate],
    pool: &[usize],
    user: &UserData,
    with_context: bool,
    time_bucket: u32,
) -> Option<usize> {
    let counts = pool
        .iter()
        .map(|&i| {
            user.candidate_choice_count(
                choices[i].candidate.stable_id,
                with_context,
                time_bucket,
                false,
            )
        })
        .collect::<Vec<_>>();
    let (best, count) = counts
        .iter()
        .enumerate()
        .skip(1)
        .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(&a.0)))?;
    (*count >= LONG_TERM_MIN_CHOICES && *count >= 2.0 * counts[0] + 1.0).then_some(pool[best])
}

/// Two choices within about two and a half weeks, after the 90-day decay.
const LONG_TERM_MIN_CHOICES: f32 = 1.75;

pub fn apply(
    choices: &mut Vec<ProductDecodeCandidate>,
    raw: &str,
    context: &str,
    semantic_tokens: &[String],
    user: &UserData,
    time_bucket: u32,
) -> Promotion {
    if choices
        .first()
        .is_none_or(|c| c.consumed_input_bytes != raw.len())
    {
        return Promotion::None;
    }
    if context.is_empty()
        && user.learned_candidate_count() == 0
        && user.contextual_entry_count() == 0
    {
        return Promotion::None;
    }
    // Use only already-admitted complete choices. No model or learning entry can
    // regenerate a filtered word, and partial-prefix bytes/IDs remain unchanged.
    let front_count = choices
        .iter()
        .take_while(|c| c.consumed_input_bytes == raw.len())
        .count();
    let pool = choices
        .iter()
        .enumerate()
        .filter_map(|(i, c)| (c.consumed_input_bytes == raw.len()).then_some(i))
        .collect::<Vec<_>>();
    if pool.len() < 2 {
        return Promotion::None;
    }
    let literals = pool
        .iter()
        .filter_map(|&i| {
            let term = &choices[i].candidate.term;
            let quoted = [
                ('“', '”'),
                ('‘', '’'),
                ('「', '」'),
                ('『', '』'),
                ('"', '"'),
                ('\'', '\''),
            ]
            .iter()
            .any(|(left, right)| context.contains(&format!("{left}{term}{right}")));
            (quoted && explicit_reference(context, term)).then_some(i)
        })
        .collect::<Vec<_>>();
    let mut selected = None;
    if let [index] = literals.as_slice() {
        selected = Some((*index, Promotion::Literal));
    } else {
        let local = pool
            .iter()
            .map(|&i| {
                user.contextual_candidate_boost_with_tokens(
                    time_bucket,
                    context,
                    semantic_tokens,
                    raw,
                    &choices[i].candidate.term,
                    false,
                )
            })
            .collect::<Vec<_>>();
        let local_winner = local
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(&a.0)));
        if let Some((index, score)) = local_winner.filter(|(_, score)| **score >= 0.20) {
            if index == 0 {
                return Promotion::None;
            }
            if *score - local[0] >= 0.20 {
                selected = Some((pool[index], Promotion::ContextLearning));
            }
        }
        if selected.is_none() {
            selected = long_term_choice(choices, &pool, user, !context.is_empty(), time_bucket)
                .map(|index| (index, Promotion::GlobalLearning));
        }
    }
    if let Some((index, reason)) = selected.filter(|(index, _)| *index > 0) {
        let chosen = choices.remove(index);
        choices.insert(0, chosen);
        let cap = front_count.max(MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES);
        if index >= front_count
            && choices
                .iter()
                .take_while(|c| c.consumed_input_bytes == raw.len())
                .count()
                > cap
        {
            let displaced = choices.remove(cap);
            let position = choices
                .iter()
                .enumerate()
                .skip(cap)
                .find_map(|(i, c)| (c.consumed_input_bytes == raw.len()).then_some(i))
                .unwrap_or(choices.len());
            choices.insert(position, displaced);
        }
        reason
    } else {
        Promotion::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn apply(
        choices: &mut Vec<ProductDecodeCandidate>,
        raw: &str,
        context: &str,
        tokens: &[String],
        user: &UserData,
        bucket: u32,
    ) -> Promotion {
        super::apply(choices, raw, context, tokens, user, bucket)
    }
    fn choices() -> Vec<ProductDecodeCandidate> {
        let candidates = [("甲乙", 300.0), ("甲衣", 200.0), ("甲", 100.0)]
            .into_iter()
            .map(|(term, weight)| Candidate {
                stable_id: stable_candidate_id(term, if term == "甲" { "jia" } else { "jia yi" }),
                term: term.into(),
                pinyin: if term == "甲" {
                    "jia".into()
                } else {
                    "jia yi".into()
                },
                weight,
                score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 2,
                    total_syllables: 2,
                },
                terms: vec![term.into()],
                term_pinyin: vec![if term == "甲" {
                    "jia".into()
                } else {
                    "jia yi".into()
                }],
            })
            .collect::<Vec<_>>();
        candidates
            .iter()
            .enumerate()
            .map(|(i, c)| ProductDecodeCandidate {
                candidate: c.clone(),
                consumed_input_bytes: if i == 2 { 3 } else { 5 },
                subtitle: None,
            })
            .collect()
    }
    #[test]
    fn learned_primary_keeps_ids_scores_bytes_and_never_adds_rejected_or_partial_rows() {
        let mut candidates = choices();
        let before = candidates.clone();
        let mut user = UserData::default();
        for _ in 0..2 {
            user.record_candidate_choice(before[1].candidate.stable_id, false, 1, false);
        }
        assert_eq!(
            apply(&mut candidates, "jiayi", "", &[], &user, 1),
            Promotion::GlobalLearning
        );
        assert_eq!(candidates[0].candidate, before[1].candidate);
        assert_eq!(candidates[0].consumed_input_bytes, 5);
        candidates = before.clone();
        candidates.remove(1);
        for _ in 0..5 {
            user.record_candidate_choice(before[2].candidate.stable_id, false, 1, false);
        }
        assert_eq!(
            apply(&mut candidates, "jiayi", "", &[], &user, 1),
            Promotion::None
        );
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].candidate, before[0].candidate);
    }
    #[test]
    fn long_term_choices_lead_within_their_context_class_and_decay() {
        let base = choices();
        let ids = base
            .iter()
            .map(|c| c.candidate.stable_id)
            .collect::<Vec<_>>();
        let first = |user: &UserData, context: &str, bucket: u32| {
            let mut candidates = base.clone();
            let promotion = apply(&mut candidates, "jiayi", context, &[], user, bucket);
            (promotion, candidates[0].candidate.term.clone())
        };
        let mut user = UserData::default();
        for _ in 0..2 {
            user.record_candidate_choice(ids[1], true, 10, false);
        }
        assert_eq!(
            first(&user, "随便什么前文", 10),
            (Promotion::GlobalLearning, "甲衣".into())
        );
        assert_eq!(
            first(&user, "", 10).1,
            "甲乙",
            "choices after text do not carry to fields without it"
        );
        assert_eq!(
            first(&user, "随便什么前文", 40).1,
            "甲乙",
            "two choices a month old no longer lead"
        );
        user.record_candidate_choice(ids[0], true, 10, false);
        assert_eq!(first(&user, "随便什么前文", 10).1, "甲乙");
        user.record_candidate_choice(ids[1], true, 10, false);
        assert_eq!(first(&user, "随便什么前文", 10).1, "甲衣");
        // A correction back to the first row after this text outranks the long-term lead.
        user.record_contextual_correction(10, "随便什么前文", "jiayi", "甲乙", "甲衣", false);
        assert_eq!(
            first(&user, "随便什么前文", 10),
            (Promotion::None, "甲乙".into())
        );
    }
    #[test]
    fn literal_intent_and_unknown_context_preserve_correct_baseline() {
        let mut candidates = choices();
        let before = candidates.clone();
        let mut user = UserData::default();
        for _ in 0..3 {
            user.record_candidate_selection(before[0].candidate.stable_id, 1, false);
        }
        assert_eq!(
            apply(&mut candidates, "jiayi", "请照录“甲衣”。", &[], &user, 1),
            Promotion::Literal
        );
        assert_eq!(candidates[0].candidate, before[1].candidate);
        candidates = before.clone();
        assert_eq!(
            apply(&mut candidates, "jiayi", "一个无关的句子", &[], &UserData::default(), 1),
            Promotion::None
        );
        assert!(
            candidates
                .iter()
                .zip(&before)
                .all(|(a, b)| a.candidate == b.candidate
                    && a.consumed_input_bytes == b.consumed_input_bytes)
        );
    }
}
