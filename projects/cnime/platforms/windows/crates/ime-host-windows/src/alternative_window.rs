//! Complete alternatives are trimmed and ordered on the decision scale before the list is shown.
//!
//! The rule layers and the language decision fill and reorder complete slots but never empty
//! one, so homophone compositions no evidence supports (这个后悬此 next to 这个候选词, or 长接,
//! 张界 and twenty more single-character compositions after 章节 for zhangjie) took rows and
//! pages. This last step scores the first and every complete alternative like the decision layer
//! does (the path's own dictionary score plus the language and association evidence after the
//! editor context; the pronoun agreement penalty only chooses the first, so a pronoun variant,
//! such as the 他怀上了 a 她怀上了 replaced, keeps its place in the list):
//!
//! - composed alternatives more than the window below the first leave the list;
//! - composed alternatives the decision ranker scores more than its margin below the first
//!   move to the top of the second candidate page (docs/146): of the evidence the Host has, that
//!   score separates the composition a user wanted (还是会消 next to 还是会笑) from the homophone
//!   variants nothing supports (觉得回 next to 觉得会) best, and on the dictionary and 4-gram
//!   scale alone six of seven rows were the latter. They stay one page-down away because a
//!   confidently wrong first has its rescue among them (已经开讲的课程 behind 已经开奖的课程).
//!   The first a language promotion replaced has a margin of its own when it is a composition;
//! - after a dictionary-word first, a composed alternative stays only within the word-first
//!   window, where it competes with the word (驾驶的 after 佳士得 in its context); the others can
//!   still be built character by character. At most `composition_limit` compositions stay;
//! - single dictionary words more than the word window below the first, and words with
//!   characters outside the language model's vocabulary (章楶), move after every other candidate,
//!   so rare names and words stay reachable by paging behind the real prefixes and
//!   first-syllable characters.
//!
//! Learned candidates, candidates an earlier evidence layer inserted (their own grammar or
//! collocation support decided to show them), candidates the model cannot judge (non-Han text,
//! unverified readings) and the conservative fallback of a language promotion keep their place.
//! The first candidate never changes.
//!
//! The rows that stay can then be ordered (docs/118): the dictionary words (and, when asked, the
//! compositions) on the same decision scale, and after an editor context the first-syllable
//! characters by their frequency plus the language evidence. Each set is ordered only among the
//! rows it already occupies, so the layers of the list (words, compositions, prefix words,
//! characters) keep their rows.
use std::collections::HashSet;
use std::io;

use ime_lexicon::{Candidate, CandidateScoreKind};

use crate::character_language::{RequestContinuationScorer, association_clause};
use crate::language_decision::{Parameters, RankerView, Request, context_has_han_tail};
use crate::product_candidates::ProductDecodeCandidate;

/// `CNIME_TEST_FALLBACK_RANKER_RESCUE_OFF` on an isolated test endpoint: disables rescuing a
/// replaced composed first via `ranker_gap` past `fallback_window` (docs/161 ablation).
pub(crate) static FALLBACK_RANKER_RESCUE_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// `CNIME_TEST_SINGLE_SENTENCE_STAGE1_OFF` on an isolated test endpoint: disables the Stage 1
/// fragmented-recall guard, syntax-junk removal and short-phrase single-sentence page rule
/// (docs/163 ablation).
pub(crate) static SINGLE_SENTENCE_STAGE1_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// `CNIME_TEST_PHRASE_PLAUSIBILITY_OFF` on an isolated test endpoint: disables the Stage 2
/// distilled multi-word phrase plausibility judge and Page-2 semantic junk pruning (docs/164).
pub(crate) static PHRASE_PLAUSIBILITY_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

const fn default_plausibility_prune_gap() -> f64 {
    1.0
}

/// How the complete alternatives that stay are ordered on the decision scale (docs/118).
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AlternativeOrder {
    /// A row moves above another only when its decision score leads that row by more than this;
    /// zero orders by the score alone.
    #[serde(default)]
    pub margin: f64,
    /// Composed alternatives are ordered together with the dictionary words.
    pub compositions: bool,
    /// Every movable row is ordered together; otherwise only within each run of consecutive
    /// complete rows (an exact input's homepage words and its deferred words after the first
    /// characters are two runs).
    pub across_runs: bool,
    /// Without an editor context, single dictionary-entry inputs shorter than
    /// `exact_minimum_syllables_without_context` keep their dictionary order, as their first does.
    pub hold_short_exact: bool,
    /// The converted prefix of a partial selection joins the editor context of this ordering.
    pub converted_prefix: bool,
}

/// The window of composed alternatives for a short input (docs/142). The gap between two
/// compositions adds up over their characters, so a window wide enough for a long sentence lets
/// compositions of three or four syllables stay that nothing supports (过富民若 next to 国富民若).
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CompositionWindow {
    /// The window is never narrower than this.
    pub floor: f64,
    /// The window per syllable of the input, up to `alternative_window`.
    pub per_syllable: f64,
}

impl CompositionWindow {
    /// The window for an input of `syllables` when the unconditional window is `widest`.
    fn within(self, widest: f64, syllables: usize) -> f64 {
        widest.min(self.floor.max(self.per_syllable * syllables as f64))
    }
}

/// Composed rows after the first stay only while the decision ranker scores them close to the
/// first (docs/146). The ranker is the Host's best judge of which candidate the user meant; a
/// composition it scores far below the first is most often a homophone variant of it that
/// nothing supports, and moves to the top of the second candidate page.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CompositionRanker {
    /// A composed alternative scored more than this below the first moves.
    pub margin: f64,
    /// So does the first a language promotion replaced, when it is a composition scored more than
    /// this below the new first; `None` leaves that row to the fallback window.
    #[serde(default)]
    pub replaced_margin: Option<f64>,
    /// Up to this many syllables, every surviving `Keep::Plausible` composed alternative moves to
    /// the top of the second candidate page (docs/163), so a short input's first page holds one
    /// composed sentence followed by prefix words and characters; `None` uses `margin` for every
    /// length.
    #[serde(default)]
    pub single_sentence_maximum_syllables: Option<usize>,
    /// Multi-word `Keep::Plausible` alternatives scored below this threshold by
    /// `PhrasePlausibilityModel` AND at least `plausibility_prune_gap` below the first leave the
    /// list altogether (`Action::Remove`, docs/164); `None` disables plausibility pruning.
    #[serde(default)]
    pub plausibility_prune_threshold: Option<f64>,
    #[serde(default = "default_plausibility_prune_gap")]
    pub plausibility_prune_gap: f64,
}

/// What the composed-row rule (docs/146) needs from outside the window.
#[derive(Clone, Copy)]
pub(crate) struct Confidence<'a> {
    /// The decision ranker's judgement of the request.
    pub ranker: &'a RankerView,
    /// Rows on one candidate page.
    pub page_size: usize,
}

/// How the first-syllable characters are ordered after an editor context (docs/118).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CharacterOrder {
    /// The converted prefix of a partial selection joins the editor context.
    pub converted_prefix: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keep {
    /// A scored composition of several dictionary entries, judged by the window and the limit.
    Plausible,
    /// The language or dictionary evidence cannot score it.
    Unscored,
    /// Characters outside the language model's vocabulary: judged like a word far below.
    Rare,
    /// One dictionary entry covering the whole input: a real word, judged by the word window.
    Word,
    /// The user selected or adjusted it before.
    Learned,
    /// An evidence layer inserted it after the baseline build.
    Evidence,
    /// The first before the language promotion, kept while the new first does not lead it by
    /// the fallback window.
    Fallback,
}

impl Keep {
    fn label(self) -> &'static str {
        match self {
            Self::Plausible => "plausible",
            Self::Unscored => "unscored",
            Self::Rare => "rare",
            Self::Word => "word",
            Self::Learned => "learned",
            Self::Evidence => "evidence",
            Self::Fallback => "fallback",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Stay,
    /// Leaves the list.
    Remove,
    /// Moves to the top of the second candidate page.
    Later,
    /// Moves after every other candidate.
    Last,
}

/// What `organize_complete_alternatives` did to the list.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Outcome {
    pub removed: Vec<String>,
    /// Rows that now open the second candidate page.
    pub later: Vec<String>,
    pub moved: Vec<String>,
    /// Rows the ordering put in another place.
    pub ordered: usize,
}

fn han(character: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&character) || ('\u{4e00}'..='\u{9fff}').contains(&character)
}

pub(crate) fn multi_syllable_coverage(candidate: &Candidate) -> usize {
    candidate.lexical_coverage.covered_syllables.max(
        candidate
            .term_pinyin
            .iter()
            .map(|reading| reading.split_ascii_whitespace().count())
            .filter(|&count| count > 1)
            .sum(),
    )
}

/// How a complete candidate stands on the decision scale.
enum Judgement {
    Score(f64),
    /// Han text with a verified reading, but characters outside the language model's vocabulary
    /// (the most frequent characters of its training text): a rare word.
    Rare,
    /// Not judged: non-Han text or an unverified reading.
    Unscored,
}

/// The decision-scale judgement of a complete candidate whose reading is the typed input or a
/// completion of it.
fn judge(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    clause: &str,
    parameters: &Parameters,
    candidate: &Candidate,
) -> io::Result<Judgement> {
    let Some(lexical) = verified_lexical_score(request, candidate)? else {
        return Ok(Judgement::Unscored);
    };
    let language = scorer.score_after(request.context, &candidate.term);
    if language.unknown_characters {
        return Ok(Judgement::Rare);
    }
    Ok(Judgement::Score(
        f64::from(lexical)
            + parameters.language_weight * language.log_probability
            + parameters.association_weight * scorer.association(&candidate.term, clause),
    ))
}

/// The decision-scale score of a complete candidate; `None` when it cannot be judged.
fn decision_score(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    clause: &str,
    parameters: &Parameters,
    candidate: &Candidate,
) -> io::Result<Option<f64>> {
    Ok(match judge(request, scorer, clause, parameters, candidate)? {
        Judgement::Score(score) => Some(score),
        Judgement::Rare | Judgement::Unscored => None,
    })
}

/// The path's own dictionary score when the candidate is Han text whose reading is the typed
/// input or a completion of it.
fn verified_lexical_score(request: &Request<'_>, candidate: &Candidate) -> io::Result<Option<f32>> {
    let typed = request
        .raw_pinyin
        .bytes()
        .filter(|byte| !matches!(byte, b' ' | b'\'' | b'-'));
    let reading = candidate.pinyin.bytes().filter(|byte| *byte != b' ');
    let reading_covers_input = {
        let reading = reading.collect::<Vec<_>>();
        let typed = typed.collect::<Vec<_>>();
        !typed.is_empty() && reading.starts_with(&typed)
    };
    if candidate.term.is_empty()
        || !candidate.term.chars().all(han)
        || candidate.terms.concat() != candidate.term
        || candidate.terms.len() != candidate.term_pinyin.len()
        || !reading_covers_input
    {
        return Ok(None);
    }
    request.lexicon.path_lexical_score(
        &candidate.terms,
        &candidate.term_pinyin,
        request.minimum_syllables,
    )
}

/// Trim and order the complete alternatives of `primary` on the decision scale (module comment).
/// `fallback` is the stable ID of the first before the language decision, `evidence` the stable
/// IDs an evidence layer inserted after the baseline build, and `learned` says whether the user
/// has selection evidence for a candidate. `converted_prefix` is the text a partial selection
/// already converted, which the ordering may read after the editor context. `confidence` holds
/// the decision ranker's judgement of the request, used while the decision's first is still the
/// first. `trace` receives every complete row with its gap, reason and action when requested.
#[allow(clippy::too_many_arguments)]
pub(crate) fn organize_complete_alternatives(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    primary: &mut Vec<ProductDecodeCandidate>,
    parameters: &Parameters,
    fallback: Option<u64>,
    evidence: &HashSet<u64>,
    learned: impl Fn(&Candidate) -> bool,
    converted_prefix: &str,
    confidence: Option<Confidence<'_>>,
    trace: Option<&mut String>,
) -> io::Result<Outcome> {
    organize_complete_alternatives_with_syntax(
        request,
        scorer,
        primary,
        parameters,
        fallback,
        evidence,
        learned,
        converted_prefix,
        confidence,
        crate::QUANTITY_SYNTAX.get(),
        trace,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn organize_complete_alternatives_with_syntax(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    primary: &mut Vec<ProductDecodeCandidate>,
    parameters: &Parameters,
    fallback: Option<u64>,
    evidence: &HashSet<u64>,
    learned: impl Fn(&Candidate) -> bool,
    converted_prefix: &str,
    confidence: Option<Confidence<'_>>,
    syntax: Option<&crate::quantity_syntax::QuantitySyntax>,
    trace: Option<&mut String>,
) -> io::Result<Outcome> {
    let full = request.raw_pinyin.len();
    let Some(first) = primary.first() else {
        return Ok(Outcome::default());
    };
    let ordering = parameters.alternative_order.is_some() || parameters.character_order.is_some();
    let active = parameters.alternative_window.is_some()
        || parameters.composition_limit.is_some()
        || parameters.word_first_composition_window.is_some()
        || parameters.composition_ranker.is_some()
        || parameters.word_window.is_some()
        || ordering;
    if first.consumed_input_bytes != full || (!active && trace.is_none()) {
        return Ok(Outcome::default());
    }
    let clause = association_clause(request.context);
    let Some(first_score) = decision_score(request, scorer, &clause, parameters, &first.candidate)?
    else {
        return Ok(Outcome::default());
    };
    let first_is_word = first.candidate.terms.len() == 1;
    let first_syllables = first.candidate.lexical_coverage.total_syllables;
    let first_full_covered = first_syllables >= 2
        && multi_syllable_coverage(&first.candidate) == first_syllables;
    let stage1_active = !SINGLE_SENTENCE_STAGE1_OFF.load(std::sync::atomic::Ordering::Relaxed);
    let single_sentence_short = stage1_active
        && first_full_covered
        && !syntax.is_some_and(|syntax| syntax.starts_with_pronoun(&first.candidate.term))
        && parameters
            .composition_ranker
            .and_then(|rule| rule.single_sentence_maximum_syllables)
            .is_some_and(|maximum| first_syllables <= maximum);
    // A later layer (the user's learning) may have put another row first: the ranker's scores
    // were not taken against it.
    let ranker = confidence
        .map(|confidence| confidence.ranker)
        .filter(|view| view.first == first.candidate.term);
    let plausibility_active =
        !PHRASE_PLAUSIBILITY_OFF.load(std::sync::atomic::Ordering::Relaxed);
    let first_plausibility = ranker
        .and_then(|view| view.plausibility.get(&first.candidate.term).copied());
    let composition_window = parameters.alternative_window.map(|widest| {
        parameters.composition_window.map_or(widest, |rule| {
            rule.within(widest, first_syllables)
        })
    });
    let mut rows = Vec::new();
    let mut actions = vec![Action::Stay; primary.len()];
    // The reason and decision score of every complete alternative, for the ordering.
    let mut judged = vec![None; primary.len()];
    let mut compositions = Vec::new();
    for (rank, choice) in primary.iter().enumerate().skip(1) {
        if choice.consumed_input_bytes != full {
            continue;
        }
        let candidate = &choice.candidate;
        let judgement = judge(request, scorer, &clause, parameters, candidate)?;
        let score = match judgement {
            Judgement::Score(score) => Some(score),
            Judgement::Rare | Judgement::Unscored => None,
        };
        let gap = score.map(|score| first_score - score);
        let ranker_gap = ranker.and_then(|view| view.gaps.get(&candidate.term).copied());
        let cand_plausibility =
            ranker.and_then(|view| view.plausibility.get(&candidate.term).copied());
        let fallback_by_gap = fallback == Some(candidate.stable_id)
            && gap.is_none_or(|gap| gap < parameters.fallback_window);
        // A replaced composed first that the n-gram-only fallback window would drop (e.g. a
        // singleton trigram spike) stays rescued when the decision ranker still places it within
        // `replaced_margin` (docs/161). Single dictionary words keep `Keep::Word` and `word_window`.
        let fallback_by_ranker = fallback == Some(candidate.stable_id)
            && !fallback_by_gap
            && candidate.terms.len() >= 2
            && !FALLBACK_RANKER_RESCUE_OFF.load(std::sync::atomic::Ordering::Relaxed)
            && ranker_gap
                .zip(
                    parameters
                        .composition_ranker
                        .and_then(|rule| rule.replaced_margin),
                )
                .is_some_and(|(rg, replaced)| rg <= replaced);
        let keep = match judgement {
            Judgement::Unscored => Keep::Unscored,
            _ if learned(candidate) => Keep::Learned,
            _ if evidence.contains(&candidate.stable_id) => Keep::Evidence,
            _ if fallback_by_gap || fallback_by_ranker => Keep::Fallback,
            Judgement::Rare => Keep::Rare,
            _ if candidate.terms.len() == 1 => Keep::Word,
            _ => Keep::Plausible,
        };
        let beyond = |window: Option<f64>| gap.zip(window).is_some_and(|(gap, window)| gap > window);
        let below = |margin: Option<f64>| {
            ranker_gap
                .zip(margin)
                .is_some_and(|(gap, margin)| gap > margin)
        };
        actions[rank] = match keep {
            Keep::Rare if parameters.word_window.is_some() => Action::Last,
            Keep::Word if beyond(parameters.word_window) => Action::Last,
            Keep::Plausible if beyond(composition_window) => Action::Remove,
            // After a dictionary-word first a composition stays only while it competes with the
            // word; the others are spelled out by selecting characters.
            Keep::Plausible if first_is_word && beyond(parameters.word_first_composition_window) => {
                Action::Remove
            }
            // A fragmented non-phrase (间|好|仓库, 见|好|仓库) leaves the list altogether when the
            // first covers every syllable with multi-syllable dictionary words (docs/163).
            Keep::Plausible
                if stage1_active
                    && first_full_covered
                    && multi_syllable_coverage(candidate) < first_syllables
                    && syntax.is_some_and(|syntax| {
                        syntax.is_unsupported_fragmented_phrase(
                            &candidate.term,
                            &candidate.terms,
                            request.context,
                        )
                    }) =>
            {
                Action::Remove
            }
            // Distilled phrase plausibility judge (docs/164): when `first` is 100%-covered by
            // multi-syllable words, another 100%-covered multi-word homophone collision whose
            // plausibility falls below `plausibility_prune_threshold` and trails `first` by at
            // least `plausibility_prune_gap` (箭号|仓库, 剑豪|仓库) leaves the list rather than
            // lingering on the second page.
            Keep::Plausible
                if plausibility_active
                    && first_full_covered
                    && candidate.terms.len() >= 2
                    && multi_syllable_coverage(candidate) == first_syllables
                    && !crate::pronoun_agreement::pronoun_only_difference(
                        request.context,
                        &first.candidate.term,
                        &candidate.term,
                    )
                    && parameters
                        .composition_ranker
                        .and_then(|rule| {
                            Some((
                                rule.plausibility_prune_threshold?,
                                rule.plausibility_prune_gap,
                            ))
                        })
                        .zip(first_plausibility.zip(cand_plausibility))
                        .is_some_and(|((floor, min_gap), (f_plaus, c_plaus))| {
                            c_plaus < floor && f_plaus - c_plaus >= min_gap
                        }) =>
            {
                Action::Remove
            }
            // Judged with the other compositions below, by the limit and the ranker's margin
            // (and, on short full-covered inputs up to `single_sentence_maximum_syllables`, non-
            // pronoun alternatives move to the second page so the first page holds one complete
            // phrase, docs/163).
            Keep::Plausible => {
                let pronoun_variant = crate::pronoun_agreement::pronoun_only_difference(
                    request.context,
                    &first.candidate.term,
                    &candidate.term,
                );
                let far = (single_sentence_short && !pronoun_variant)
                    || below(parameters.composition_ranker.map(|rule| rule.margin));
                compositions.push((rank, gap.unwrap_or(f64::INFINITY), far));
                Action::Stay
            }
            // Rescued past the n-gram fallback window (docs/161): within the tighter composition
            // margin it stays on the first page; between that margin and `replaced_margin` it
            // opens the second page instead of leaving the list.
            Keep::Fallback
                if fallback_by_ranker
                    && below(parameters.composition_ranker.map(|rule| rule.margin)) =>
            {
                Action::Later
            }
            // The first a promotion replaced is the safety net of a wrong promotion; a
            // composition stays in that role only while the ranker still gives it a chance.
            Keep::Fallback
                if candidate.terms.len() >= 2
                    && below(
                        parameters
                            .composition_ranker
                            .and_then(|rule| rule.replaced_margin),
                    ) =>
            {
                Action::Later
            }
            _ => Action::Stay,
        };
        judged[rank] = Some((keep, score));
        rows.push((
            rank,
            candidate.term.clone(),
            gap,
            candidate.terms.join("|"),
            keep,
            ranker_gap,
            cand_plausibility,
        ));
    }
    // The compositions the windows admit, best first on the decision scale. The first
    // `composition_limit` of them are the rows that are shown; those among them that the ranker
    // scores far below the first open the second page instead. No other composition takes their
    // row: the rule moves rows and adds none.
    compositions.sort_by(|left, right| left.1.total_cmp(&right.1).then(left.0.cmp(&right.0)));
    let limit = parameters.composition_limit.unwrap_or(usize::MAX);
    for (place, &(rank, _, far)) in compositions.iter().enumerate() {
        actions[rank] = if place >= limit {
            Action::Remove
        } else if far {
            Action::Later
        } else {
            Action::Stay
        };
    }
    let mut record = None;
    if trace.is_some() {
        let label = |action: Action| match action {
            Action::Stay => "stay",
            Action::Remove => "remove",
            Action::Later => "later",
            Action::Last => "last",
        };
        record = Some(serde_json::json!({
            "raw": request.raw_pinyin,
            "context": request.context,
            "first": first.candidate.term,
            "first_terms": first.candidate.terms.join("|"),
            "first_score": first_score,
            "first_plausibility": first_plausibility,
            "window": parameters.alternative_window,
            "composition_window": composition_window,
            "word_window": parameters.word_window,
            "composition_limit": parameters.composition_limit,
            "word_first_composition_window": parameters.word_first_composition_window,
            "composition_ranker": parameters.composition_ranker,
            "page_size": confidence.map(|confidence| confidence.page_size),
            "rows": rows.iter().map(|(rank, text, gap, terms, keep, ranker_gap, plausibility)| serde_json::json!({
                "text": text,
                "rank": rank,
                "gap": gap,
                "ranker_gap": ranker_gap,
                "plausibility": plausibility,
                "terms": terms,
                "keep": keep.label(),
                "action": label(actions[*rank]),
            })).collect::<Vec<_>>(),
        }));
    }
    let mut outcome = Outcome::default();
    if actions.iter().any(|action| *action != Action::Stay) || ordering {
        let mut last = Vec::new();
        let mut later = Vec::new();
        let page_size = confidence.map_or(usize::MAX, |confidence| confidence.page_size);
        let mut kept = Vec::with_capacity(primary.len());
        let rows = std::mem::take(primary).into_iter().zip(actions).zip(judged);
        for ((choice, action), judged) in rows {
            match action {
                Action::Stay => kept.push((choice, judged)),
                Action::Remove => outcome.removed.push(choice.candidate.term),
                // Behind the rows that stay on the first page; the ordering leaves it there. A
                // row that is past the first page already stays where it is.
                Action::Later if kept.len() < page_size => {
                    outcome.later.push(choice.candidate.term.clone());
                    later.push((choice, None));
                }
                Action::Later => kept.push((choice, judged)),
                // A word sent after every other candidate stays there.
                Action::Last => {
                    outcome.moved.push(choice.candidate.term.clone());
                    last.push((choice, None));
                }
            }
        }
        // A list shorter than a page keeps them at its end.
        let second_page = page_size.min(kept.len());
        kept.splice(second_page..second_page, later);
        kept.extend(last);
        let (list, judged): (Vec<_>, Vec<_>) = kept.into_iter().unzip();
        *primary = list;
        if let Some(order) = parameters.alternative_order {
            outcome.ordered += order_alternatives(
                request,
                scorer,
                primary,
                &judged,
                parameters,
                order,
                converted_prefix,
            )?;
        }
        if let Some(order) = parameters.character_order {
            outcome.ordered += order_characters(
                request,
                scorer,
                primary,
                parameters,
                order,
                evidence,
                &learned,
                converted_prefix,
            );
        }
    }
    if let (Some(trace), Some(mut record)) = (trace, record) {
        record["ordered"] = outcome.ordered.into();
        *trace = record.to_string();
    }
    Ok(outcome)
}

fn ordering_context(context: &str, converted_prefix: &str, join: bool) -> String {
    if join {
        format!("{context}{converted_prefix}")
    } else {
        context.to_owned()
    }
}

/// Puts the rows `members` names (index, score, in list order) into the rows they occupy, each
/// row moving above the rows before it only while its score leads each of them by more than
/// `margin`; with no margin this is the descending score order, equal scores keeping their order.
/// Returns how many rows changed.
fn order_rows(primary: &mut [ProductDecodeCandidate], members: &[(usize, f64)], margin: f64) -> usize {
    let mut sorted = Vec::<(usize, f64)>::with_capacity(members.len());
    for &(index, score) in members {
        let mut position = sorted.len();
        while position > 0 && score > sorted[position - 1].1 + margin {
            position -= 1;
        }
        sorted.insert(position, (index, score));
    }
    let rows = sorted
        .iter()
        .map(|&(index, _)| primary[index].clone())
        .collect::<Vec<_>>();
    let mut changed = 0;
    for (&(slot, _), row) in members.iter().zip(rows) {
        if primary[slot].candidate.stable_id != row.candidate.stable_id {
            changed += 1;
        }
        primary[slot] = row;
    }
    changed
}

/// Orders the dictionary words that stay (and the compositions when `order` says so) on the
/// decision scale among the rows they occupy, each run of complete rows on its own unless the
/// order spans runs. `judged` holds the reason and score of each row of `primary` (none for the
/// first, partial rows and words sent last). Returns how many rows changed place.
fn order_alternatives(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    primary: &mut [ProductDecodeCandidate],
    judged: &[Option<(Keep, Option<f64>)>],
    parameters: &Parameters,
    order: AlternativeOrder,
    converted_prefix: &str,
) -> io::Result<usize> {
    let context = ordering_context(request.context, converted_prefix, order.converted_prefix);
    let syllables = primary.first().map_or(0, |first| {
        first.candidate.pinyin.split_ascii_whitespace().count()
    });
    if order.hold_short_exact
        && request.exact_resolution
        && !context_has_han_tail(&context)
        && syllables < parameters.exact_minimum_syllables_without_context
    {
        return Ok(0);
    }
    let rescore = context != request.context;
    let ordering_request = Request {
        lexicon: request.lexicon,
        raw_pinyin: request.raw_pinyin,
        context: &context,
        exact_resolution: request.exact_resolution,
        minimum_syllables: request.minimum_syllables,
        product_limit: request.product_limit,
    };
    let clause = association_clause(&context);
    let full = request.raw_pinyin.len();
    let mut groups = Vec::<(usize, Vec<(usize, f64)>)>::new();
    let mut run = 0;
    for (index, choice) in primary.iter().enumerate().skip(1) {
        if choice.consumed_input_bytes != full {
            run += 1;
            continue;
        }
        let Some((keep, Some(score))) = judged[index] else {
            continue;
        };
        if keep != Keep::Word && !(order.compositions && keep == Keep::Plausible) {
            continue;
        }
        let score = if rescore {
            match decision_score(
                &ordering_request,
                scorer,
                &clause,
                parameters,
                &choice.candidate,
            )? {
                Some(score) => score,
                None => continue,
            }
        } else {
            score
        };
        let group = if order.across_runs { 0 } else { run };
        match groups.iter_mut().find(|(key, _)| *key == group) {
            Some((_, members)) => members.push((index, score)),
            None => groups.push((group, vec![(index, score)])),
        }
    }
    Ok(groups
        .iter()
        .map(|(_, members)| order_rows(primary, members, order.margin))
        .sum())
}

/// After an editor context, orders the first-syllable characters of each reading by their
/// frequency plus the language evidence among the rows they occupy. The first's leading
/// character, learned characters, the ones an evidence layer inserted and characters the model
/// does not know keep their place. Returns how many rows changed place.
#[allow(clippy::too_many_arguments)]
fn order_characters(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    primary: &mut [ProductDecodeCandidate],
    parameters: &Parameters,
    order: CharacterOrder,
    evidence: &HashSet<u64>,
    learned: &impl Fn(&Candidate) -> bool,
    converted_prefix: &str,
) -> usize {
    let context = ordering_context(request.context, converted_prefix, order.converted_prefix);
    if !context_has_han_tail(&context) {
        return 0;
    }
    let full = request.raw_pinyin.len();
    let leading = primary
        .first()
        .and_then(|first| first.candidate.term.chars().next());
    let mut groups = Vec::<(usize, Vec<(usize, f64)>)>::new();
    for (index, choice) in primary.iter().enumerate().skip(1) {
        let candidate = &choice.candidate;
        let mut characters = candidate.term.chars();
        let (Some(character), None) = (characters.next(), characters.next()) else {
            continue;
        };
        if choice.consumed_input_bytes == 0
            || choice.consumed_input_bytes >= full
            || !han(character)
            || leading == Some(character)
            || candidate.score_kind != CandidateScoreKind::LexiconFrequency
            || evidence.contains(&candidate.stable_id)
            || learned(candidate)
        {
            continue;
        }
        let language = scorer.score_after(&context, &candidate.term);
        if language.unknown_characters {
            continue;
        }
        let score = f64::from(candidate.weight.max(0.0001)).ln()
            + parameters.language_weight * language.log_probability;
        match groups
            .iter_mut()
            .find(|(consumed, _)| *consumed == choice.consumed_input_bytes)
        {
            Some((_, members)) => members.push((index, score)),
            None => groups.push((choice.consumed_input_bytes, vec![(index, score)])),
        }
    }
    groups
        .iter()
        .map(|(_, members)| order_rows(primary, members, 0.0))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::character_language::CharacterLanguageModel;
    use crate::character_language::tests::{bigram_fixture, with_file};
    use crate::language_decision::DEFAULT_PARAMETERS;
    use ime_lexicon::{
        CandidateScoreKind, DecodedLexicalCoverage, Lexicon, LexiconLayerRole, SourceEntry,
        stable_candidate_id,
    };

    fn lexicon() -> Lexicon {
        let entries = [
            ("这个", "zhe ge", 900_000.0),
            ("候选", "hou xuan", 20_000.0),
            ("词", "ci", 400_000.0),
            ("后", "hou", 900_000.0),
            ("悬", "xuan", 30_000.0),
            ("此", "ci", 300_000.0),
            ("候选词", "hou xuan ci", 2_000.0),
            ("后选", "hou xuan", 20_000.0),
            ("这个候选此", "zhe ge hou xuan ci", 1.0),
            ("后悬此", "hou xuan ci", 50.0),
            ("猴癣刺", "hou xuan ci", 900.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap()
    }

    fn path(parts: &[(&str, &str)]) -> Candidate {
        let term = parts.iter().map(|(term, _)| *term).collect::<String>();
        let pinyin = parts
            .iter()
            .map(|(_, pinyin)| *pinyin)
            .collect::<Vec<_>>()
            .join(" ");
        Candidate {
            stable_id: stable_candidate_id(&term, &pinyin),
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: 0,
                total_syllables: pinyin.split_ascii_whitespace().count(),
            },
            term,
            pinyin,
            weight: 0.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            terms: parts.iter().map(|(term, _)| (*term).to_owned()).collect(),
            term_pinyin: parts
                .iter()
                .map(|(_, pinyin)| (*pinyin).to_owned())
                .collect(),
        }
    }

    fn choice(candidate: Candidate, consumed_input_bytes: usize) -> ProductDecodeCandidate {
        ProductDecodeCandidate {
            candidate,
            consumed_input_bytes,
        }
    }

    fn texts(primary: &[ProductDecodeCandidate]) -> Vec<&str> {
        primary
            .iter()
            .map(|choice| choice.candidate.term.as_str())
            .collect()
    }

    const RAW: &str = "zhegehouxuanci";

    fn homepage() -> Vec<ProductDecodeCandidate> {
        vec![
            choice(path(&[("这个", "zhe ge"), ("候选词", "hou xuan ci")]), 14),
            choice(
                path(&[
                    ("这个", "zhe ge"),
                    ("后", "hou"),
                    ("悬", "xuan"),
                    ("此", "ci"),
                ]),
                14,
            ),
            choice(
                path(&[("这个", "zhe ge"), ("后选", "hou xuan"), ("词", "ci")]),
                14,
            ),
            choice(path(&[("这个", "zhe ge")]), 5),
            choice(path(&[("这", "zhe")]), 3),
        ]
    }

    #[derive(Clone, Copy)]
    struct Rules {
        window: Option<f64>,
        limit: Option<usize>,
        word_first: Option<f64>,
        word_window: Option<f64>,
    }

    fn window_only(window: Option<f64>) -> Rules {
        Rules {
            window,
            limit: None,
            word_first: None,
            word_window: None,
        }
    }

    const STRICT: Rules = Rules {
        window: Some(0.0),
        limit: Some(0),
        word_first: Some(0.0),
        word_window: Some(0.0),
    };

    fn run(
        raw: &str,
        rules: Rules,
        primary: &mut Vec<ProductDecodeCandidate>,
        fallback: Option<u64>,
        evidence: &HashSet<u64>,
        learned: impl Fn(&Candidate) -> bool,
    ) -> (Outcome, String) {
        run_with(raw, rules, None, primary, fallback, evidence, learned)
    }

    fn run_with(
        raw: &str,
        rules: Rules,
        composition_window: Option<CompositionWindow>,
        primary: &mut Vec<ProductDecodeCandidate>,
        fallback: Option<u64>,
        evidence: &HashSet<u64>,
        learned: impl Fn(&Candidate) -> bool,
    ) -> (Outcome, String) {
        let fixture = bigram_fixture(
            "这个候选词后悬此",
            &[
                ("候选", 0.9),
                ("后选", 0.9),
                ("选词", 0.8),
                ("后悬", 0.0001),
                ("悬此", 0.0001),
            ],
        );
        let lexicon = lexicon();
        let mut trace = String::new();
        let outcome = with_file(&fixture, |file| {
            let model = CharacterLanguageModel::load(file).unwrap();
            let scorer = RequestContinuationScorer::new(&model);
            let request = Request {
                lexicon: &lexicon,
                raw_pinyin: raw,
                context: "",
                exact_resolution: false,
                minimum_syllables: 0,
                product_limit: 9,
            };
            organize_complete_alternatives(
                &request,
                &scorer,
                primary,
                &Parameters {
                    alternative_window: rules.window,
                    composition_window,
                    composition_limit: rules.limit,
                    word_first_composition_window: rules.word_first,
                    word_window: rules.word_window,
                    ..DEFAULT_PARAMETERS
                },
                fallback,
                evidence,
                learned,
                "",
                None,
                Some(&mut trace),
            )
            .unwrap()
        });
        (outcome, trace)
    }

    #[test]
    fn a_composition_the_ranker_scores_far_below_the_first_opens_the_second_page() {
        let view = |first: &str, gaps: &[(&str, f64)]| RankerView {
            first: first.to_owned(),
            gaps: gaps
                .iter()
                .map(|(text, gap)| ((*text).to_owned(), *gap))
                .collect(),
            plausibility: Default::default(),
        };
        // The rows that moved and the list, with `page_size` rows on a candidate page.
        let run_paged = |rule: Option<CompositionRanker>,
                         ranker: Option<&RankerView>,
                         fallback: Option<u64>,
                         page_size: usize| {
            let fixture = bigram_fixture("这个候选词后悬此", &[("候选", 0.9), ("后选", 0.9)]);
            let lexicon = lexicon();
            let mut primary = homepage();
            let outcome = with_file(&fixture, |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: RAW,
                    context: "",
                    exact_resolution: false,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                organize_complete_alternatives(
                    &request,
                    &scorer,
                    &mut primary,
                    &Parameters {
                        alternative_window: Some(64.0),
                        composition_window: None,
                        composition_limit: None,
                        word_first_composition_window: None,
                        word_window: None,
                        composition_ranker: rule,
                        ..DEFAULT_PARAMETERS
                    },
                    fallback,
                    &HashSet::new(),
                    |_| false,
                    "",
                    ranker.map(|ranker| Confidence { ranker, page_size }),
                    None,
                )
                .unwrap()
            });
            assert!(outcome.removed.is_empty());
            let list = primary
                .iter()
                .map(|choice| choice.candidate.term.clone())
                .collect::<Vec<_>>();
            (outcome.later, list)
        };
        let run_ranked =
            |rule, ranker: Option<&RankerView>, fallback| run_paged(rule, ranker, fallback, 3).0;
        let run = |margin: Option<f64>, ranker: Option<&RankerView>| {
            let rule = margin.map(|margin| CompositionRanker {
                margin,
                replaced_margin: None,
                single_sentence_maximum_syllables: None,
                plausibility_prune_threshold: None,
                plausibility_prune_gap: 1.0,
            });
            run_ranked(rule, ranker, None)
        };
        // Both compositions are inside the window; the ranker scores 这个后选词 0.4 and 这个后悬此
        // 2.5 below the first.
        let judged = view(
            "这个候选词",
            &[("这个候选词", 0.0), ("这个后选词", 0.4), ("这个后悬此", 2.5)],
        );
        assert_eq!(run(Some(1.0), Some(&judged)), ["这个后悬此"]);
        assert_eq!(run(Some(0.3), Some(&judged)).len(), 2);
        assert!(run(Some(2.5), Some(&judged)).is_empty());
        // Without the margin, without the ranker's judgement, or with a judgement taken against
        // another first, the windows alone decide; a row the ranker did not judge stays.
        assert!(run(None, Some(&judged)).is_empty());
        assert!(run(Some(1.0), None).is_empty());
        let other = view("这个后选词", &[("这个候选词", 3.0), ("这个后悬此", 3.0)]);
        assert!(run(Some(1.0), Some(&other)).is_empty());
        let partly = view("这个候选词", &[("这个候选词", 0.0), ("这个后选词", 2.0)]);
        assert_eq!(run(Some(1.0), Some(&partly)), ["这个后选词"]);
        // The first a promotion replaced (这个后选词 here) has its own margin, or none.
        let replaced = Some(homepage()[2].candidate.stable_id);
        let rule = |replaced_margin| {
            Some(CompositionRanker {
                margin: 1.0,
                replaced_margin,
                single_sentence_maximum_syllables: None,
                plausibility_prune_threshold: None,
                plausibility_prune_gap: 1.0,
            })
        };
        assert!(run_ranked(rule(None), Some(&partly), replaced).is_empty());
        assert!(run_ranked(rule(Some(3.0)), Some(&partly), replaced).is_empty());
        assert_eq!(
            run_ranked(rule(Some(1.5)), Some(&partly), replaced),
            ["这个后选词"]
        );
        // A row that moves opens the second page (three rows a page here), behind the rows that
        // stay; in a list shorter than a page it is the last row.
        let (later, list) = run_paged(rule(None), Some(&judged), None, 3);
        assert_eq!(later, ["这个后悬此"]);
        assert_eq!(
            list,
            ["这个候选词", "这个后选词", "这个", "这个后悬此", "这"]
        );
        let (_, list) = run_paged(rule(None), Some(&judged), None, 9);
        assert_eq!(
            list,
            ["这个候选词", "这个后选词", "这个", "这", "这个后悬此"]
        );
        // With one row a page both compositions are past the first page already: nothing moves.
        let far = view(
            "这个候选词",
            &[("这个候选词", 0.0), ("这个后选词", 2.0), ("这个后悬此", 2.5)],
        );
        let (later, list) = run_paged(rule(None), Some(&far), None, 1);
        assert!(later.is_empty());
        assert_eq!(
            list,
            ["这个候选词", "这个后悬此", "这个后选词", "这个", "这"]
        );
    }

    #[test]
    fn only_a_composition_that_would_be_shown_opens_the_second_page() {
        // One composition may be shown. On the decision scale that is 这个后选词; 这个后悬此 was
        // never a row of the list, whatever the ranker makes of either.
        let run = |gaps: &[(&str, f64)]| {
            let view = RankerView {
                first: "这个候选词".to_owned(),
                gaps: gaps
                    .iter()
                    .map(|(text, gap)| ((*text).to_owned(), *gap))
                    .collect(),
                plausibility: Default::default(),
            };
            let fixture = bigram_fixture("这个候选词后悬此", &[("候选", 0.9), ("后选", 0.9)]);
            let lexicon = lexicon();
            let mut primary = homepage();
            let outcome = with_file(&fixture, |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: RAW,
                    context: "",
                    exact_resolution: false,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                organize_complete_alternatives(
                    &request,
                    &scorer,
                    &mut primary,
                    &Parameters {
                        alternative_window: Some(64.0),
                        composition_window: None,
                        composition_limit: Some(1),
                        word_first_composition_window: None,
                        word_window: None,
                        composition_ranker: Some(CompositionRanker {
                            margin: 1.0,
                            replaced_margin: None,
                            single_sentence_maximum_syllables: None,
                            plausibility_prune_threshold: None,
                            plausibility_prune_gap: 1.0,
                        }),
                        ..DEFAULT_PARAMETERS
                    },
                    None,
                    &HashSet::new(),
                    |_| false,
                    "",
                    Some(Confidence {
                        ranker: &view,
                        page_size: 3,
                    }),
                    None,
                )
                .unwrap()
            });
            (outcome.later, outcome.removed)
        };
        let moved = |texts: &[&str]| texts.iter().map(|text| (*text).to_owned()).collect::<Vec<_>>();
        // Both far: the one that would be shown moves, the other leaves as before.
        assert_eq!(
            run(&[("这个后选词", 2.0), ("这个后悬此", 2.0)]),
            (moved(&["这个后选词"]), moved(&["这个后悬此"]))
        );
        // The one that would be shown is far and the other is not: the first moves, and the
        // second still is not a row of the list.
        assert_eq!(
            run(&[("这个后选词", 2.0), ("这个后悬此", 0.5)]),
            (moved(&["这个后选词"]), moved(&["这个后悬此"]))
        );
        // Neither far: the limit alone decides, as without the rule.
        assert_eq!(
            run(&[("这个后选词", 0.5), ("这个后悬此", 0.5)]),
            (moved(&[]), moved(&["这个后悬此"]))
        );
    }

    #[test]
    fn a_short_input_keeps_its_compositions_within_a_narrower_window() {
        let far = "这个后悬此";
        let mut primary = homepage();
        let (_, trace) = run(
            RAW,
            window_only(Some(64.0)),
            &mut primary,
            None,
            &HashSet::new(),
            |_| false,
        );
        let gap = serde_json::from_str::<serde_json::Value>(&trace).unwrap()["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["text"] == far)
            .and_then(|row| row["gap"].as_f64())
            .unwrap();
        // The input has five syllables.
        let removed = |widest: f64, floor: f64, per_syllable: f64| {
            let mut primary = homepage();
            let (outcome, _) = run_with(
                RAW,
                window_only(Some(widest)),
                Some(CompositionWindow {
                    floor,
                    per_syllable,
                }),
                &mut primary,
                None,
                &HashSet::new(),
                |_| false,
            );
            outcome.removed.iter().any(|text| text == far)
        };
        assert!(removed(64.0, 0.0, gap * 0.9 / 5.0));
        assert!(!removed(64.0, 0.0, gap * 1.1 / 5.0));
        // Never narrower than the floor, never wider than the window for every length.
        assert!(!removed(64.0, gap * 1.1, 0.0));
        assert!(removed(gap * 0.9, gap * 2.0, gap));
    }

    #[test]
    fn implausible_composition_leaves_the_list() {
        let mut primary = homepage();
        let (outcome, trace) = run(
            RAW,
            window_only(Some(6.0)),
            &mut primary,
            None,
            &HashSet::new(),
            |_| false,
        );
        assert_eq!(outcome.removed, ["这个后悬此"], "{trace}");
        assert!(outcome.moved.is_empty());
        assert_eq!(texts(&primary), ["这个候选词", "这个后选词", "这个", "这"]);
        assert!(trace.contains("\"action\":\"remove\""));
    }

    #[test]
    fn rules_off_or_wide_keep_the_list_and_still_trace_gaps() {
        for rules in [window_only(None), window_only(Some(64.0))] {
            let mut primary = homepage();
            let (outcome, trace) = run(RAW, rules, &mut primary, None, &HashSet::new(), |_| false);
            assert_eq!(outcome, Outcome::default());
            assert_eq!(texts(&primary), texts(&homepage()));
            assert!(trace.contains("这个后悬此") && trace.contains("\"gap\":"));
        }
    }

    #[test]
    fn a_composed_first_keeps_only_its_best_composed_alternatives() {
        let rules = |limit| Rules {
            window: None,
            limit: Some(limit),
            word_first: None,
            word_window: None,
        };
        let mut primary = homepage();
        let (outcome, trace) = run(RAW, rules(1), &mut primary, None, &HashSet::new(), |_| false);
        assert_eq!(outcome.removed, ["这个后悬此"], "{trace}");
        assert_eq!(texts(&primary), ["这个候选词", "这个后选词", "这个", "这"]);
        let mut primary = homepage();
        let (outcome, _) = run(RAW, rules(0), &mut primary, None, &HashSet::new(), |_| false);
        assert_eq!(outcome.removed.len(), 2);
        assert_eq!(texts(&primary), ["这个候选词", "这个", "这"]);
    }

    fn word_list() -> Vec<ProductDecodeCandidate> {
        vec![
            choice(path(&[("候选词", "hou xuan ci")]), 9),
            choice(path(&[("后选", "hou xuan"), ("词", "ci")]), 9),
            choice(path(&[("后悬此", "hou xuan ci")]), 9),
            choice(path(&[("后选", "hou xuan")]), 6),
            choice(path(&[("后", "hou")]), 3),
        ]
    }

    #[test]
    fn a_word_first_keeps_only_competing_compositions_and_sends_far_words_last() {
        let gap_of = |trace: &str, text: &str| {
            serde_json::from_str::<serde_json::Value>(trace).unwrap()["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["text"] == text)
                .and_then(|row| row["gap"].as_f64())
                .unwrap()
        };
        let rules = Rules {
            window: Some(13.0),
            limit: Some(2),
            word_first: Some(0.0),
            word_window: Some(6.0),
        };
        let mut primary = word_list();
        let (outcome, trace) = run(
            "houxuanci",
            rules,
            &mut primary,
            None,
            &HashSet::new(),
            |_| false,
        );
        assert_eq!(outcome.moved, ["后悬此"], "{trace}");
        let competes = gap_of(&trace, "后选词") <= 0.0;
        assert_eq!(outcome.removed.is_empty(), competes, "{trace}");
        let expected: &[&str] = if competes {
            &["候选词", "后选词", "后选", "后", "后悬此"]
        } else {
            &["候选词", "后选", "后", "后悬此"]
        };
        assert_eq!(texts(&primary), expected);
        // A wide word-first window keeps the composition; without the word window the far word
        // keeps its row.
        let mut primary = word_list();
        let (outcome, _) = run(
            "houxuanci",
            Rules {
                word_first: Some(64.0),
                word_window: None,
                ..rules
            },
            &mut primary,
            None,
            &HashSet::new(),
            |_| false,
        );
        assert_eq!(outcome, Outcome::default());
        assert_eq!(texts(&primary), texts(&word_list()));
    }

    #[test]
    fn a_word_with_characters_the_model_does_not_know_moves_last() {
        let primary = || {
            vec![
                choice(path(&[("候选词", "hou xuan ci")]), 9),
                choice(path(&[("猴癣刺", "hou xuan ci")]), 9),
                choice(path(&[("后选", "hou xuan")]), 6),
                choice(path(&[("后", "hou")]), 3),
            ]
        };
        let rules = |word_window| Rules {
            window: None,
            limit: None,
            word_first: None,
            word_window,
        };
        let mut list = primary();
        let (outcome, trace) = run(
            "houxuanci",
            rules(Some(64.0)),
            &mut list,
            None,
            &HashSet::new(),
            |_| false,
        );
        assert_eq!(outcome.moved, ["猴癣刺"], "{trace}");
        assert!(trace.contains("\"keep\":\"rare\""));
        assert_eq!(texts(&list), ["候选词", "后选", "后", "猴癣刺"]);
        let mut list = primary();
        let (outcome, _) = run("houxuanci", rules(None), &mut list, None, &HashSet::new(), |_| false);
        assert_eq!(outcome, Outcome::default());
    }

    #[test]
    fn learned_evidence_fallback_and_unscored_alternatives_keep_their_place() {
        let implausible = homepage()[1].candidate.stable_id;
        let kept = |outcome: &Outcome| !outcome.removed.iter().any(|text| text == "这个后悬此");
        let mut primary = homepage();
        let (outcome, trace) = run(
            RAW,
            STRICT,
            &mut primary,
            None,
            &HashSet::new(),
            |candidate| candidate.stable_id == implausible,
        );
        assert!(kept(&outcome) && trace.contains("\"keep\":\"learned\""));
        // An evidence layer inserted it: its own support decided to show it.
        let mut primary = homepage();
        let (outcome, trace) = run(
            RAW,
            STRICT,
            &mut primary,
            None,
            &HashSet::from([implausible]),
            |_| false,
        );
        assert!(kept(&outcome) && trace.contains("\"keep\":\"evidence\""));
        // The pre-promotion first stays only while the new first leads it by less than the
        // fallback window.
        let mut primary = homepage();
        let (outcome, trace) = run(
            RAW,
            window_only(Some(6.0)),
            &mut primary,
            Some(implausible),
            &HashSet::new(),
            |_| false,
        );
        let gap = serde_json::from_str::<serde_json::Value>(&trace).unwrap()["rows"][0]["gap"]
            .as_f64()
            .unwrap();
        assert_eq!(kept(&outcome), gap < DEFAULT_PARAMETERS.fallback_window);
        // A learned word does not move; non-Han or wrongly read candidates are never judged.
        let word = word_list()[2].candidate.stable_id;
        let mut primary = word_list();
        let (outcome, _) = run(
            "houxuanci",
            STRICT,
            &mut primary,
            None,
            &HashSet::new(),
            |candidate| candidate.stable_id == word,
        );
        assert!(outcome.moved.is_empty());
        let mut primary = homepage();
        primary[2] = choice(path(&[("这个", "zhe ge"), ("ABC", "hou xuan ci")]), 14);
        let (outcome, trace) = run(
            RAW,
            window_only(Some(0.0)),
            &mut primary,
            None,
            &HashSet::new(),
            |_| false,
        );
        assert_eq!(outcome.removed, ["这个后悬此"], "{trace}");
        assert!(trace.contains("\"keep\":\"unscored\""));
    }

    #[test]
    fn partial_first_or_unscored_first_changes_nothing() {
        let mut primary = homepage();
        primary.remove(0);
        primary.remove(0);
        primary.remove(0);
        let before = texts(&primary).join("|");
        let (outcome, trace) = run(RAW, STRICT, &mut primary, None, &HashSet::new(), |_| false);
        assert!(outcome == Outcome::default() && trace.is_empty());
        assert_eq!(texts(&primary).join("|"), before);
    }

    // Same-reading words whose dictionary order disagrees with the language evidence: the model
    // knows 候选 and 后选 (about 2.1 above the others), the dictionary puts 猴选 and 厚选 first.
    fn homophone_lexicon() -> Lexicon {
        let entries = [
            ("候选", "hou xuan", 900_000.0),
            ("猴选", "hou xuan", 600_000.0),
            ("厚选", "hou xuan", 500_000.0),
            ("后选", "hou xuan", 300_000.0),
            ("后", "hou", 900_000.0),
            ("候", "hou", 500_000.0),
            ("厚", "hou", 100_000.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap()
    }

    fn single(term: &str, weight: f32) -> ProductDecodeCandidate {
        let mut candidate = path(&[(term, "hou")]);
        candidate.weight = weight;
        candidate.score_kind = CandidateScoreKind::LexiconFrequency;
        choice(candidate, 3)
    }

    fn homophone_list() -> Vec<ProductDecodeCandidate> {
        vec![
            choice(path(&[("候选", "hou xuan")]), 7),
            choice(path(&[("猴选", "hou xuan")]), 7),
            choice(path(&[("厚选", "hou xuan")]), 7),
            choice(path(&[("后选", "hou xuan")]), 7),
            single("候", 500_000.0),
            single("后", 900_000.0),
            single("厚", 100_000.0),
        ]
    }

    fn order(margin: f64, across_runs: bool) -> AlternativeOrder {
        AlternativeOrder {
            margin,
            compositions: true,
            across_runs,
            hold_short_exact: false,
            converted_prefix: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_ordering(
        context: &str,
        converted_prefix: &str,
        alternative_order: Option<AlternativeOrder>,
        character_order: Option<CharacterOrder>,
        word_window: Option<f64>,
        primary: &mut Vec<ProductDecodeCandidate>,
        learned: impl Fn(&Candidate) -> bool,
    ) -> Outcome {
        let fixture = bigram_fixture(
            "候猴后厚选很",
            &[("候选", 0.9), ("后选", 0.9), ("很厚", 0.9)],
        );
        let lexicon = homophone_lexicon();
        with_file(&fixture, |file| {
            let model = CharacterLanguageModel::load(file).unwrap();
            let scorer = RequestContinuationScorer::new(&model);
            let request = Request {
                lexicon: &lexicon,
                raw_pinyin: "houxuan",
                context,
                exact_resolution: true,
                minimum_syllables: 0,
                product_limit: 9,
            };
            organize_complete_alternatives(
                &request,
                &scorer,
                primary,
                &Parameters {
                    word_window,
                    alternative_order,
                    character_order,
                    ..DEFAULT_PARAMETERS
                },
                None,
                &HashSet::new(),
                learned,
                converted_prefix,
                None,
                None,
            )
            .unwrap()
        })
    }

    #[test]
    fn words_follow_the_decision_scale_only_by_a_clear_lead() {
        // Below 候选: 后选 1.10, 猴选 2.50, 厚选 2.68.
        let ordered = |margin| {
            let mut primary = homophone_list();
            let outcome = run_ordering("", "", Some(order(margin, true)), None, None, &mut primary, |_| {
                false
            });
            (texts(&primary).join(" "), outcome.ordered)
        };
        assert_eq!(ordered(0.0), ("候选 后选 猴选 厚选 候 后 厚".to_owned(), 3));
        // 后选 leads 厚选 by 1.58 and passes it, but leads 猴选 by only 1.40.
        assert_eq!(ordered(1.5), ("候选 猴选 后选 厚选 候 后 厚".to_owned(), 2));
        assert_eq!(ordered(2.0), ("候选 猴选 厚选 后选 候 后 厚".to_owned(), 0));
        // Without the ordering the dictionary order stays.
        let mut primary = homophone_list();
        run_ordering("", "", None, None, None, &mut primary, |_| false);
        assert_eq!(texts(&primary), texts(&homophone_list()));
    }

    #[test]
    fn ordering_keeps_runs_learned_words_and_words_sent_last_in_place() {
        // A partial row between the words: ordered within each run only unless the order spans runs.
        let split = || {
            let mut primary = homophone_list();
            let partial = primary.remove(4);
            primary.insert(2, partial);
            primary
        };
        let mut primary = split();
        run_ordering("", "", Some(order(0.0, false)), None, None, &mut primary, |_| false);
        assert_eq!(texts(&primary).join(" "), "候选 猴选 候 后选 厚选 后 厚");
        let mut primary = split();
        run_ordering("", "", Some(order(0.0, true)), None, None, &mut primary, |_| false);
        assert_eq!(texts(&primary).join(" "), "候选 后选 候 猴选 厚选 后 厚");
        // A learned word keeps its row; the others order around it.
        let mut primary = homophone_list();
        run_ordering("", "", Some(order(0.0, true)), None, None, &mut primary, |candidate| {
            candidate.term == "猴选"
        });
        assert_eq!(texts(&primary).join(" "), "候选 猴选 后选 厚选 候 后 厚");
        // A word more than the word window below the first stays after every other candidate.
        let mut primary = homophone_list();
        run_ordering("", "", Some(order(0.0, true)), None, Some(2.6), &mut primary, |_| false);
        assert_eq!(texts(&primary).join(" "), "候选 后选 猴选 候 后 厚 厚选");
    }

    #[test]
    fn leading_characters_follow_the_context_but_keep_the_first_ones_leading_character() {
        let characters = |context: &str, converted_prefix: &str, join: bool| {
            let mut primary = homophone_list();
            run_ordering(
                context,
                converted_prefix,
                None,
                Some(CharacterOrder {
                    converted_prefix: join,
                }),
                None,
                &mut primary,
                |_| false,
            );
            texts(&primary[4..]).join(" ")
        };
        // After 很 the model expects 厚; 候 (the first's leading character) keeps its row.
        assert_eq!(characters("很", "", false), "候 厚 后");
        // Without a context the frequency order stays; a converted prefix counts only when asked.
        assert_eq!(characters("", "", false), "候 后 厚");
        assert_eq!(characters("", "很", false), "候 后 厚");
        assert_eq!(characters("", "很", true), "候 厚 后");
        // A learned character keeps its row.
        let mut primary = homophone_list();
        run_ordering(
            "很",
            "",
            None,
            Some(CharacterOrder {
                converted_prefix: false,
            }),
            None,
            &mut primary,
            |candidate| candidate.term == "后",
        );
        assert_eq!(texts(&primary[4..]).join(" "), "候 后 厚");
    }

    fn run_fallback_rescue(
        primary: &mut Vec<ProductDecodeCandidate>,
        fallback: Option<u64>,
        ranker_gaps: &[(&str, f64)],
    ) -> Outcome {
        let fixture = bigram_fixture(
            "这个候选词后悬此",
            &[
                ("候选", 0.9),
                ("后选", 0.9),
                ("选词", 0.8),
                ("后悬", 0.0001),
                ("悬此", 0.0001),
            ],
        );
        let lexicon = lexicon();
        let first = primary[0].candidate.term.clone();
        let view = RankerView {
            first,
            gaps: ranker_gaps
                .iter()
                .map(|(text, gap)| ((*text).to_owned(), *gap))
                .collect(),
            plausibility: Default::default(),
        };
        with_file(&fixture, |file| {
            let model = CharacterLanguageModel::load(file).unwrap();
            let scorer = RequestContinuationScorer::new(&model);
            let request = Request {
                lexicon: &lexicon,
                raw_pinyin: RAW,
                context: "",
                exact_resolution: false,
                minimum_syllables: 0,
                product_limit: 9,
            };
            organize_complete_alternatives(
                &request,
                &scorer,
                primary,
                &Parameters {
                    alternative_window: Some(13.0),
                    composition_window: Some(CompositionWindow {
                        floor: 6.0,
                        per_syllable: 1.5,
                    }),
                    composition_limit: Some(2),
                    composition_ranker: Some(CompositionRanker {
                        margin: 1.0,
                        replaced_margin: Some(3.0),
                        single_sentence_maximum_syllables: None,
                        plausibility_prune_threshold: None,
                        plausibility_prune_gap: 1.0,
                    }),
                    fallback_window: 6.0,
                    word_window: Some(20.0),
                    ..DEFAULT_PARAMETERS
                },
                fallback,
                &HashSet::new(),
                |_| false,
                "",
                Some(Confidence {
                    ranker: &view,
                    page_size: 4,
                }),
                None,
            )
            .unwrap()
        })
    }

    #[test]
    fn a_replaced_composition_within_ranker_margin_stays_on_first_page_beyond_fallback_window() {
        // 这个后悬此 sits far past fallback_window (6.0) on the n-gram scale, but within margin 1.0
        // on the decision ranker -> stays on the first page as a rescued fallback (docs/161).
        let mut primary = homepage();
        let fallback = Some(primary[1].candidate.stable_id);
        let outcome = run_fallback_rescue(
            &mut primary,
            fallback,
            &[("这个候选词", 0.0), ("这个后悬此", 0.6), ("这个后选词", 0.5)],
        );
        assert!(outcome.removed.is_empty());
        assert!(outcome.later.is_empty());
        assert_eq!(texts(&primary)[..3], ["这个候选词", "这个后悬此", "这个后选词"]);
    }

    #[test]
    fn a_replaced_composition_within_replaced_margin_moves_to_second_page_beyond_fallback_window() {
        // Between margin (1.0) and replaced_margin (3.0) -> rescued to the top of the second page.
        let mut primary = homepage();
        let fallback = Some(primary[1].candidate.stable_id);
        let outcome = run_fallback_rescue(
            &mut primary,
            fallback,
            &[("这个候选词", 0.0), ("这个后悬此", 1.8), ("这个后选词", 0.5)],
        );
        assert!(outcome.removed.is_empty());
        assert_eq!(outcome.later, ["这个后悬此"]);
        assert_eq!(texts(&primary), ["这个候选词", "这个后选词", "这个", "这", "这个后悬此"]);
    }

    #[test]
    fn a_replaced_composition_beyond_replaced_margin_still_leaves_the_list() {
        let mut primary = homepage();
        let fallback = Some(primary[1].candidate.stable_id);
        let outcome = run_fallback_rescue(
            &mut primary,
            fallback,
            &[("这个候选词", 0.0), ("这个后悬此", 3.5), ("这个后选词", 0.5)],
        );
        assert_eq!(outcome.removed, ["这个后悬此"]);
        assert!(outcome.later.is_empty());
        assert!(!texts(&primary).contains(&"这个后悬此"));
    }

    #[test]
    fn a_non_fallback_composition_beyond_composition_window_is_not_rescued() {
        // Not the replaced first: even a tight ranker_gap does not bypass composition_window.
        let mut primary = homepage();
        let outcome = run_fallback_rescue(
            &mut primary,
            None,
            &[("这个候选词", 0.0), ("这个后悬此", 0.2), ("这个后选词", 0.5)],
        );
        assert_eq!(outcome.removed, ["这个后悬此"]);
        assert!(outcome.later.is_empty());
    }

    #[test]
    fn a_replaced_single_word_keeps_word_window_and_is_not_sent_to_second_page() {
        // A single dictionary word (terms.len() == 1) past fallback_window keeps Keep::Word and is
        // never moved to the second page by the composed-fallback rescue rule.
        let fixture = bigram_fixture(
            "这个候选词后悬此",
            &[("候选", 0.9), ("后选", 0.9), ("选词", 0.8), ("后悬", 0.0001), ("悬此", 0.0001)],
        );
        let lexicon = lexicon();
        let mut primary = word_list();
        // Make a composed first (`后选|词`) followed by single-word `候选词` and `后悬此`.
        primary.swap(0, 1);
        let fallback = Some(primary[2].candidate.stable_id);
        assert_eq!(primary[2].candidate.term, "后悬此");
        assert_eq!(primary[2].candidate.terms.len(), 1);
        let view = RankerView {
            first: primary[0].candidate.term.clone(),
            gaps: std::collections::HashMap::from([
                (primary[0].candidate.term.clone(), 0.0),
                (primary[1].candidate.term.clone(), 0.2),
                (primary[2].candidate.term.clone(), 1.8),
            ]),
            plausibility: Default::default(),
        };
        let mut trace = String::new();
        let outcome = with_file(&fixture, |file| {
            let model = CharacterLanguageModel::load(file).unwrap();
            let scorer = RequestContinuationScorer::new(&model);
            let request = Request {
                lexicon: &lexicon,
                raw_pinyin: "houxuanci",
                context: "",
                exact_resolution: false,
                minimum_syllables: 0,
                product_limit: 9,
            };
            organize_complete_alternatives(
                &request,
                &scorer,
                &mut primary,
                &Parameters {
                    alternative_window: Some(13.0),
                    composition_window: Some(CompositionWindow {
                        floor: 6.0,
                        per_syllable: 1.5,
                    }),
                    composition_ranker: Some(CompositionRanker {
                        margin: 1.0,
                        replaced_margin: Some(3.0),
                        single_sentence_maximum_syllables: None,
                        plausibility_prune_threshold: None,
                        plausibility_prune_gap: 1.0,
                    }),
                    fallback_window: 1.0,
                    word_window: Some(25.0),
                    ..DEFAULT_PARAMETERS
                },
                fallback,
                &HashSet::new(),
                |_| false,
                "",
                Some(Confidence {
                    ranker: &view,
                    page_size: 4,
                }),
                Some(&mut trace),
            )
            .unwrap()
        });
        assert!(outcome.later.is_empty(), "{trace}");
        assert!(outcome.moved.is_empty(), "{trace}");
        assert!(texts(&primary)[..3].contains(&"后悬此"), "{trace}");
        assert!(trace.contains("\"keep\":\"word\""), "{trace}");
    }

    #[test]
    fn short_single_sentence_rule_moves_plausible_compositions_to_page_two_and_keeps_fallback_and_evidence() {
        // Short input (5 syllables <= 6): plausible composed alternatives open the second page so
        // the first page holds `[first, prefix_words, chars...]`, while a replaced fallback or an
        // evidence-inserted row keeps its first-page slot (docs/163).
        let fixture = bigram_fixture(
            "这个候选词后悬此",
            &[("候选", 0.9), ("后选", 0.9), ("选词", 0.8), ("后悬", 0.8), ("悬此", 0.8)],
        );
        let lexicon = lexicon();
        let view = RankerView {
            first: "这个候选词".to_owned(),
            gaps: std::collections::HashMap::from([
                ("这个候选词".to_owned(), 0.0),
                ("这个后悬此".to_owned(), 0.3),
                ("这个后选词".to_owned(), 0.4),
            ]),
            plausibility: Default::default(),
        };
        let run_case = |max_syllables: Option<usize>,
                        fallback: Option<u64>,
                        evidence: &HashSet<u64>| {
            let mut primary = homepage();
            let outcome = with_file(&fixture, |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: RAW,
                    context: "",
                    exact_resolution: false,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                organize_complete_alternatives_with_syntax(
                    &request,
                    &scorer,
                    &mut primary,
                    &Parameters {
                        alternative_window: Some(64.0),
                        composition_window: None,
                        composition_limit: Some(2),
                        composition_ranker: Some(CompositionRanker {
                            margin: 1.0,
                            replaced_margin: Some(3.0),
                            single_sentence_maximum_syllables: max_syllables,
                            plausibility_prune_threshold: None,
                            plausibility_prune_gap: 1.0,
                        }),
                        fallback_window: 64.0,
                        word_window: Some(20.0),
                        ..DEFAULT_PARAMETERS
                    },
                    fallback,
                    evidence,
                    |_| false,
                    "",
                    Some(Confidence {
                        ranker: &view,
                        page_size: 3,
                    }),
                    None,
                    None,
                )
                .unwrap()
            });
            (
                outcome,
                primary
                    .into_iter()
                    .map(|choice| choice.candidate.term)
                    .collect::<Vec<_>>(),
            )
        };
        // Both plausible alternatives move behind the 3-row first page `[这个候选词, 这个, 这]`.
        let (outcome, list) = run_case(Some(6), None, &HashSet::new());
        assert!(outcome.removed.is_empty());
        assert_eq!(outcome.later.len(), 2);
        assert_eq!(&list[..3], ["这个候选词", "这个", "这"]);
        // Long-sentence cap below 5 syllables leaves rows within margin=1.0 on page 1.
        let (outcome, list) = run_case(Some(4), None, &HashSet::new());
        assert!(outcome.later.is_empty());
        assert_eq!(&list[..3], ["这个候选词", "这个后悬此", "这个后选词"]);
        // Replaced fallback keeps its homepage slot while the other plausible row moves to page 2.
        let fb = Some(homepage()[2].candidate.stable_id);
        let (outcome, list) = run_case(Some(6), fb, &HashSet::new());
        assert_eq!(outcome.later, ["这个后悬此"]);
        assert_eq!(&list[..3], ["这个候选词", "这个后选词", "这个"]);
        // Evidence-inserted row also keeps its homepage slot.
        let ev = HashSet::from([homepage()[2].candidate.stable_id]);
        let (outcome, list) = run_case(Some(6), None, &ev);
        assert_eq!(outcome.later, ["这个后悬此"]);
        assert_eq!(&list[..3], ["这个候选词", "这个后选词", "这个"]);
    }

    #[test]
    fn plausibility_judge_prunes_semantic_junk_compositions_and_spares_plausible_variants() {
        let fixture = bigram_fixture(
            "这个候选词后悬此",
            &[("候选", 0.9), ("后选", 0.9), ("选词", 0.8), ("后悬", 0.8), ("悬此", 0.8)],
        );
        let entries = [
            ("这个", "zhe ge", 900_000.0),
            ("候选词", "hou xuan ci", 20_000.0),
            ("后悬此", "hou xuan ci", 200.0),
            ("后选词", "hou xuan ci", 2_000.0),
            ("这", "zhe", 500_000.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let mut primary = vec![
            choice(path(&[("这个", "zhe ge"), ("候选词", "hou xuan ci")]), 14),
            choice(path(&[("这个", "zhe ge"), ("后悬此", "hou xuan ci")]), 14),
            choice(path(&[("这个", "zhe ge"), ("后选词", "hou xuan ci")]), 14),
            choice(path(&[("这个", "zhe ge")]), 5),
            choice(path(&[("这", "zhe")]), 3),
        ];
        let view = RankerView {
            first: "这个候选词".to_owned(),
            gaps: std::collections::HashMap::from([
                ("这个候选词".to_owned(), 0.0),
                ("这个后悬此".to_owned(), 1.4),
                ("这个后选词".to_owned(), 1.2),
            ]),
            plausibility: std::collections::HashMap::from([
                ("这个候选词".to_owned(), 1.7),
                ("这个后悬此".to_owned(), -0.3),
                ("这个后选词".to_owned(), 0.4),
            ]),
        };
        let outcome = with_file(&fixture, |file| {
            let model = CharacterLanguageModel::load(file).unwrap();
            let scorer = RequestContinuationScorer::new(&model);
            let request = Request {
                lexicon: &lexicon,
                raw_pinyin: RAW,
                context: "",
                exact_resolution: false,
                minimum_syllables: 0,
                product_limit: 9,
            };
            organize_complete_alternatives_with_syntax(
                &request,
                &scorer,
                &mut primary,
                &Parameters {
                    alternative_window: Some(64.0),
                    composition_window: None,
                    composition_limit: Some(2),
                    composition_ranker: Some(CompositionRanker {
                        margin: 1.0,
                        replaced_margin: Some(3.0),
                        single_sentence_maximum_syllables: Some(6),
                        plausibility_prune_threshold: Some(-0.15),
                        plausibility_prune_gap: 1.6,
                    }),
                    fallback_window: 64.0,
                    word_window: Some(20.0),
                    ..DEFAULT_PARAMETERS
                },
                None,
                &HashSet::new(),
                |_| false,
                "",
                Some(Confidence {
                    ranker: &view,
                    page_size: 3,
                }),
                None,
                None,
            )
            .unwrap()
        });
        // 这个后悬此 (-0.3 < -0.15, gap 2.0 >= 1.6) is removed; 这个后选词 (+0.4) stays on Page 2.
        assert_eq!(outcome.removed, ["这个后悬此"]);
        assert_eq!(outcome.later, ["这个后选词"]);
        assert_eq!(
            texts(&primary),
            ["这个候选词", "这个", "这", "这个后选词"]
        );
    }
}
