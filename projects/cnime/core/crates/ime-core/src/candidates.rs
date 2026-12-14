use ime_types::{
    CANDIDATE_PAGE_SIZE, CandidateEntry, CandidateId, CandidateSnapshot, CandidateSource,
    ContextEpoch, ContextId, Generation, MAX_CANDIDATES,
};

use ime_lexicon::{
    Candidate, CandidateResolutionKind, DEFAULT_BEAM_WIDTH, IncrementalDecoder, Lexicon,
    TolerancePolicy,
};
use ime_model_api::{MAX_RANK_CANDIDATES, PoolIdentity, RankCandidate, WholeCandidatePool};

const MAX_VISIBLE_PREFIX_WORDS: usize = 4;
const MAX_VISIBLE_WHOLE_CANDIDATES: usize = 5;
const MAX_VISIBLE_CORRECTED_CANDIDATES: usize = 3;
// Single-character fallbacks are also the manual path through a long composition.
// Keep later homophones within the snapshot bound so paging can reach them.
const MAX_VISIBLE_SINGLE_CHARACTERS: usize = MAX_CANDIDATES;
const MAX_CORRECTION_DISPLAY_PINYIN: usize = 24;

pub(crate) struct SystemCandidates {
    pub snapshot: CandidateSnapshot,
    pub whole_pool: Option<WholeCandidatePool>,
    pub visible_whole_count: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct SnapshotContext {
    pub context_id: ContextId,
    pub context_epoch: ContextEpoch,
    pub generation: Generation,
    pub revision: u64,
    pub tolerance_policy: TolerancePolicy,
}

pub(crate) fn fixture_snapshot(
    raw: &str,
    context_id: ContextId,
    context_epoch: ContextEpoch,
    generation: Generation,
    revision: u64,
) -> Option<CandidateSnapshot> {
    let values: &[(u64, &str, f32)] = match raw {
        "nihao" => &[
            (0x4e49_0001, "你好", 3.0),
            (0x4e49_0002, "你号", 2.0),
            (0x4e49_0003, "泥豪", 1.0),
        ],
        "zhongwen" => &[
            (0x5a2d_0001, "中文", 3.0),
            (0x5a2d_0002, "中问", 2.0),
            (0x5a2d_0003, "重文", 1.0),
        ],
        _ => return None,
    };
    let entries = values
        .iter()
        .map(|(id, text, score)| {
            CandidateEntry::new(
                CandidateId(*id),
                *text,
                Some(raw.to_owned()),
                raw.len(),
                CandidateSource::Fixture,
                *score,
                None,
            )
        })
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let selected_id = entries.first()?.id();
    CandidateSnapshot::new(
        context_id,
        context_epoch,
        generation,
        revision,
        entries,
        selected_id,
        0,
        CANDIDATE_PAGE_SIZE,
        false,
    )
    .ok()
}

pub(crate) fn system_snapshot(
    lexicon: &Lexicon,
    decoder: &mut IncrementalDecoder,
    raw: &str,
    context: SnapshotContext,
) -> Option<SystemCandidates> {
    if raw.starts_with('/') {
        return None;
    }
    let resolution = decoder
        .resolve_with_policy(
            lexicon,
            raw,
            MAX_RANK_CANDIDATES,
            DEFAULT_BEAM_WIDTH,
            context.tolerance_policy,
        )
        .ok()??;
    let whole_input_bytes = resolution.consumed_input_bytes;
    let resolution_kind = resolution.kind;
    let corrected = resolution.correction.is_some();
    let completed = resolution_kind == CandidateResolutionKind::Completion;
    let visible_whole_count = match resolution_kind {
        CandidateResolutionKind::Exact if corrected => resolution
            .candidates
            .len()
            .min(MAX_VISIBLE_CORRECTED_CANDIDATES),
        CandidateResolutionKind::Exact => resolution
            .candidates
            .len()
            .min(MAX_VISIBLE_WHOLE_CANDIDATES),
        CandidateResolutionKind::Decoded => 1,
        CandidateResolutionKind::Completion => resolution
            .candidates
            .len()
            .min(MAX_VISIBLE_WHOLE_CANDIDATES),
    };
    let whole_candidates = resolution.candidates;
    let whole = whole_candidates.first()?.clone();
    let syllable_count = whole.pinyin.split_ascii_whitespace().count();
    let normalized_pinyin = whole.pinyin.clone();
    let mut entries = Vec::<CandidateEntry>::with_capacity(MAX_CANDIDATES);
    for candidate in whole_candidates.iter().take(visible_whole_count) {
        if entries.len() == MAX_CANDIDATES {
            break;
        }
        let Ok(entry) = CandidateEntry::new(
            CandidateId(candidate.stable_id),
            candidate.term.clone(),
            Some(candidate.pinyin.clone()),
            whole_input_bytes,
            CandidateSource::SystemLexicon,
            candidate.weight,
            if corrected {
                Some(pinyin_annotation("纠正为", &candidate.pinyin))
            } else if completed {
                Some(pinyin_annotation("补全", &candidate.pinyin))
            } else {
                None
            },
        ) else {
            continue;
        };
        if entries
            .iter()
            .any(|existing| existing.id() == entry.id() || existing.text() == entry.text())
        {
            continue;
        }
        entries.push(entry);
    }
    if resolution_kind == CandidateResolutionKind::Decoded && !corrected {
        for prefix in lexicon
            .query_decoded_prefix_terms(
                &whole.term,
                &whole.pinyin,
                ime_lexicon::MAX_PREFIX_WORD_SYLLABLES,
                MAX_VISIBLE_PREFIX_WORDS,
            )
            .ok()?
        {
            if entries.len() == MAX_CANDIDATES {
                break;
            }
            let Ok(entry) = CandidateEntry::new(
                CandidateId(prefix.candidate.stable_id),
                prefix.candidate.term,
                Some(prefix.candidate.pinyin),
                ime_lexicon::raw_consumed_bytes_for_letters(raw, prefix.consumed_input_bytes),
                CandidateSource::SystemLexicon,
                prefix.candidate.weight,
                None,
            ) else {
                continue;
            };
            if entries
                .iter()
                .any(|existing| existing.id() == entry.id() || existing.text() == entry.text())
            {
                continue;
            }
            entries.push(entry);
        }
    }
    for leading in lexicon
        .query_leading_single_characters(raw, MAX_VISIBLE_SINGLE_CHARACTERS)
        .ok()?
    {
        if entries.len() == MAX_CANDIDATES {
            break;
        }
        let Ok(entry) = CandidateEntry::new(
            CandidateId(leading.candidate.stable_id),
            leading.candidate.term,
            Some(leading.candidate.pinyin),
            leading.consumed_input_bytes,
            CandidateSource::SystemLexicon,
            leading.candidate.weight,
            None,
        ) else {
            continue;
        };
        if entries
            .iter()
            .any(|existing| existing.id() == entry.id() || existing.text() == entry.text())
        {
            continue;
        }
        entries.push(entry);
    }
    let selected_id = entries.first()?.id();
    let snapshot = CandidateSnapshot::new(
        context.context_id,
        context.context_epoch,
        context.generation,
        context.revision,
        entries,
        selected_id,
        0,
        CANDIDATE_PAGE_SIZE,
        false,
    )
    .ok()?;
    let rank_candidates = rank_candidates_for_whole(whole_candidates, whole_input_bytes);
    let whole_pool = (!completed)
        .then(|| {
            WholeCandidatePool::new(
                PoolIdentity {
                    context_id: context.context_id,
                    context_epoch: context.context_epoch,
                    generation: context.generation,
                    pool_revision: context.revision,
                },
                normalized_pinyin,
                whole_input_bytes,
                syllable_count,
                rank_candidates,
            )
            .ok()
        })
        .flatten();
    Some(SystemCandidates {
        snapshot,
        whole_pool,
        visible_whole_count,
    })
}

fn rank_candidates_for_whole(
    whole_candidates: Vec<Candidate>,
    whole_input_bytes: usize,
) -> Vec<RankCandidate> {
    let mut rank_candidates = Vec::with_capacity(whole_candidates.len());
    for candidate in whole_candidates {
        // The decoder deliberately retains distinct word-boundary paths for one surface string.
        // Stable IDs cover only text and reading, while a ranking pool requires unique IDs and
        // text. Keep the decoder's first (best) path and preserve contiguous base ranks.
        if rank_candidates.iter().any(|existing: &RankCandidate| {
            existing.stable_id() == CandidateId(candidate.stable_id)
                || existing.text() == candidate.term
        }) {
            continue;
        }
        let Ok(base_rank) = u8::try_from(rank_candidates.len()) else {
            break;
        };
        let Ok(candidate) = RankCandidate::new(
            CandidateId(candidate.stable_id),
            candidate.term,
            candidate.weight,
            base_rank,
            whole_input_bytes,
        ) else {
            continue;
        };
        rank_candidates.push(candidate);
    }
    rank_candidates
}

fn pinyin_annotation(label: &str, pinyin: &str) -> String {
    let compact = pinyin.replace(' ', "");
    let mut shown = compact
        .chars()
        .take(MAX_CORRECTION_DISPLAY_PINYIN)
        .collect::<String>();
    if compact.chars().count() > MAX_CORRECTION_DISPLAY_PINYIN {
        shown.pop();
        shown.push('…');
    }
    format!("{label} {shown}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_lexicon::{DecodedLexicalCoverage, LexiconLayerRole, stable_candidate_id};

    #[test]
    fn ranking_pool_deduplicates_surface_paths_with_the_same_stable_id() {
        let candidate = |terms: &[&str], term_pinyin: &[&str]| Candidate {
            stable_id: stable_candidate_id("这次系统", "zhe ci xi tong"),
            term: "这次系统".to_owned(),
            pinyin: "zhe ci xi tong".to_owned(),
            weight: 12.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: 4,
                total_syllables: 4,
            },
            terms: terms.iter().map(|term| (*term).to_owned()).collect(),
            term_pinyin: term_pinyin
                .iter()
                .map(|reading| (*reading).to_owned())
                .collect(),
        };
        let candidates = rank_candidates_for_whole(
            vec![
                candidate(&["这次", "系统"], &["zhe ci", "xi tong"]),
                candidate(&["这", "次系统"], &["zhe", "ci xi tong"]),
            ],
            "zhecixitong".len(),
        );

        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].text(), "这次系统");
        assert_eq!(candidates[0].base_rank(), 0);
    }
}
