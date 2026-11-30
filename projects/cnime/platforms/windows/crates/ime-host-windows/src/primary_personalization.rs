//! Apply bounded user/context evidence only after the actual primary admission gates.
use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Promotion {
    #[default]
    None,
    Literal,
    ContextModel,
    CorpusContext,
    ContextLearning,
    GlobalLearning,
}

impl Promotion {
    pub(super) fn personal(self) -> bool {
        matches!(self, Self::ContextLearning | Self::GlobalLearning)
    }
}

#[derive(Clone, Copy)]
struct Evidence {
    gain: f64,
    guard_gain: f64,
    base_gap: f64,
}

fn supported_model_choice(evidence: &[Option<Evidence>]) -> Option<usize> {
    let base = evidence.first().copied().flatten()?;
    let alternate = evidence
        .iter()
        .enumerate()
        .skip(1)
        .filter_map(|(index, row)| {
            let row = (*row)?;
            let delta =
                (row.gain - base.gain).min(row.guard_gain - base.guard_gain) - 0.15 * row.base_gap;
            (row.gain.is_finite()
                && row.guard_gain.is_finite()
                && row.base_gap <= 1.75
                && row.gain >= 0.85
                && row.guard_gain >= 0.85
                && delta >= 0.62)
                .then_some((index, delta))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|(i, _)| i);
    alternate.or_else(|| {
        (base.gain >= 0.85
            && base.guard_gain >= 0.85
            && evidence.iter().skip(1).flatten().all(|other| {
                base.gain - other.gain >= 0.62 && base.guard_gain - other.guard_gain >= 0.62
            }))
        .then_some(0)
    })
}

fn model_choice(
    candidates: &[ProductDecodeCandidate],
    raw: &str,
    context: &str,
    primary: Option<&FtrlModel>,
    guard: Option<&FtrlModel>,
) -> Option<usize> {
    let (primary, guard) = (primary?, guard?);
    let first = &candidates.first()?.candidate;
    let eligible = |c: &Candidate| {
        c.source_role == LexiconLayerRole::Trusted
            && c.score_kind == ime_lexicon::CandidateScoreKind::LexiconFrequency
            && candidate_is_direct_dictionary_term(c)
            && candidate_reading_matches_raw_pinyin(c, raw)
    };
    if context.is_empty() || !eligible(first) {
        return None;
    }
    let gain = |model: &FtrlModel, c: &Candidate| {
        probability_logit(generation_probability(model, context, raw, &c.term))
            - probability_logit(generation_probability(model, "", raw, &c.term))
    };
    let evidence = candidates
        .iter()
        .take(MAX_COMPOSITION_RERANK_CANDIDATES)
        .map(|choice| {
            let c = &choice.candidate;
            eligible(c).then(|| Evidence {
                gain: gain(primary, c),
                guard_gain: gain(guard, c),
                base_gap: (first.base_log_score() - c.base_log_score()).max(0.0),
            })
        })
        .collect::<Vec<_>>();
    supported_model_choice(&evidence)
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

#[allow(clippy::too_many_arguments)]
pub(super) fn apply(
    choices: &mut Vec<ProductDecodeCandidate>,
    resolution: &CandidateResolution,
    raw: &str,
    context: &str,
    semantic_tokens: &[String],
    user: &UserData,
    time_bucket: u32,
    primary: Option<&FtrlModel>,
    guard: Option<&FtrlModel>,
    syntax: Option<&quantity_syntax::QuantitySyntax>,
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
            (quoted && quantity_syntax::explicit_reference(context, term)).then_some(i)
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
        if selected.is_none()
            && resolution.kind == CandidateResolutionKind::Exact
            && resolution.correction_count == 0
            && let Some(index) =
                syntax.and_then(|model| model.context_choice(choices, raw, context))
        {
            selected = Some((index, Promotion::CorpusContext));
        }
        if selected.is_none()
            && resolution.kind == CandidateResolutionKind::Exact
            && resolution.correction_count == 0
            && let Some(index) = model_choice(&choices[..front_count], raw, context, primary, guard)
        {
            selected = Some((index, Promotion::ContextModel));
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
    #[allow(clippy::too_many_arguments)]
    fn apply(
        choices: &mut Vec<ProductDecodeCandidate>,
        resolution: &CandidateResolution,
        raw: &str,
        context: &str,
        tokens: &[String],
        user: &UserData,
        bucket: u32,
        primary: Option<&FtrlModel>,
        guard: Option<&FtrlModel>,
    ) -> Promotion {
        super::apply(
            choices, resolution, raw, context, tokens, user, bucket, primary, guard, None,
        )
    }
    fn choices() -> (Vec<ProductDecodeCandidate>, CandidateResolution) {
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
        let choices = candidates
            .iter()
            .enumerate()
            .map(|(i, c)| ProductDecodeCandidate {
                candidate: c.clone(),
                consumed_input_bytes: if i == 2 { 3 } else { 5 },
            })
            .collect();
        let resolution = CandidateResolution {
            candidates,
            consumed_input_bytes: 5,
            kind: CandidateResolutionKind::Exact,
            correction: None,
            correction_count: 0,
            correction_cost: 0,
        };
        (choices, resolution)
    }
    #[test]
    fn learned_primary_keeps_ids_scores_bytes_and_never_adds_rejected_or_partial_rows() {
        let (mut candidates, resolution) = choices();
        let before = candidates.clone();
        let mut user = UserData::default();
        for _ in 0..2 {
            user.record_candidate_choice(before[1].candidate.stable_id, false, 1, false);
        }
        assert_eq!(
            apply(
                &mut candidates,
                &resolution,
                "jiayi",
                "",
                &[],
                &user,
                1,
                None,
                None
            ),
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
            apply(
                &mut candidates,
                &resolution,
                "jiayi",
                "",
                &[],
                &user,
                1,
                None,
                None
            ),
            Promotion::None
        );
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].candidate, before[0].candidate);
    }
    #[test]
    fn long_term_choices_lead_within_their_context_class_and_decay() {
        let (base, resolution) = choices();
        let ids = base
            .iter()
            .map(|c| c.candidate.stable_id)
            .collect::<Vec<_>>();
        let first = |user: &UserData, context: &str, bucket: u32| {
            let mut candidates = base.clone();
            let promotion = apply(
                &mut candidates,
                &resolution,
                "jiayi",
                context,
                &[],
                user,
                bucket,
                None,
                None,
            );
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
        let (mut candidates, resolution) = choices();
        let before = candidates.clone();
        let mut user = UserData::default();
        for _ in 0..3 {
            user.record_candidate_selection(before[0].candidate.stable_id, 1, false);
        }
        assert_eq!(
            apply(
                &mut candidates,
                &resolution,
                "jiayi",
                "请照录“甲衣”。",
                &[],
                &user,
                1,
                None,
                None
            ),
            Promotion::Literal
        );
        assert_eq!(candidates[0].candidate, before[1].candidate);
        candidates = before.clone();
        assert_eq!(
            apply(
                &mut candidates,
                &resolution,
                "jiayi",
                "一个无关的句子",
                &[],
                &UserData::default(),
                1,
                None,
                None
            ),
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
    #[test]
    fn both_context_models_need_positive_separated_evidence() {
        let base = Some(Evidence {
            gain: 0.0,
            guard_gain: 0.0,
            base_gap: 0.0,
        });
        assert_eq!(
            supported_model_choice(&[
                base,
                Some(Evidence {
                    gain: 2.0,
                    guard_gain: 1.8,
                    base_gap: 0.5
                })
            ]),
            Some(1)
        );
        assert_eq!(
            supported_model_choice(&[
                Some(Evidence {
                    gain: 2.0,
                    guard_gain: 2.0,
                    base_gap: 0.0
                }),
                base
            ]),
            Some(0)
        );
        for row in [
            Evidence {
                gain: 2.0,
                guard_gain: 0.0,
                base_gap: 0.5,
            },
            Evidence {
                gain: 0.5,
                guard_gain: 2.0,
                base_gap: 0.0,
            },
            Evidence {
                gain: 3.0,
                guard_gain: 3.0,
                base_gap: 2.0,
            },
            Evidence {
                gain: f64::NAN,
                guard_gain: 3.0,
                base_gap: 0.0,
            },
        ] {
            assert_eq!(supported_model_choice(&[base, Some(row)]), None);
        }
    }
}
