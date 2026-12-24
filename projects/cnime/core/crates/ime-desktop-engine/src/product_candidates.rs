use super::*;

#[derive(Clone, Debug, PartialEq)]
pub struct ProductDecodeCandidate {
    pub candidate: Candidate,
    pub consumed_input_bytes: usize,
    pub subtitle: Option<String>,
}

pub fn push_product_decode_candidate(
    output: &mut Vec<ProductDecodeCandidate>,
    candidate: Candidate,
    consumed_input_bytes: usize,
    limit: usize,
) {
    if let Some(current) = output.iter_mut().find(|current| {
        current.candidate.stable_id == candidate.stable_id
            || current.candidate.term == candidate.term
    }) {
        // The decoder intentionally retains more than one word-boundary path for a surface form.
        // Product candidates have one stable ID per (text, pinyin), so keep the representation
        // with stronger exact lexical evidence instead of whichever score-only path arrived first.
        if candidate_representation_is_better(&candidate, &current.candidate) {
            let mut replacement = candidate;
            replacement.retain_stronger_score(&current.candidate);
            current.candidate = replacement;
            current.consumed_input_bytes = consumed_input_bytes;
        }
        return;
    }
    if output.len() == limit {
        return;
    }
    output.push(ProductDecodeCandidate {
        candidate,
        consumed_input_bytes,
        subtitle: None,
    });
}

/// The decode response carries each text and stable ID once (the protocol rejects a repeat and the
/// connection would close). Later layers can add a second reading of a text already listed, such as
/// a completion 包括也得 (de -> dei) next to the typed one; the first, higher-ranked row stays.
/// Returns how many rows were removed.
pub fn keep_first_of_each_text(candidates: &mut Vec<ProductDecodeCandidate>) -> usize {
    let mut texts = HashSet::new();
    let mut ids = HashSet::new();
    let before = candidates.len();
    candidates.retain(|choice| {
        let new_text = texts.insert(choice.candidate.term.clone());
        let new_id = ids.insert(choice.candidate.stable_id);
        new_text && new_id
    });
    before - candidates.len()
}

pub fn canonicalize_candidate_representations(candidates: &mut Vec<Candidate>) -> Vec<u64> {
    canonicalize_candidate_representations_by(candidates, |_| None)
}

pub fn canonicalize_candidate_representations_by(
    candidates: &mut Vec<Candidate>,
    association_score: impl Fn(&Candidate) -> Option<f64>,
) -> Vec<u64> {
    // Keep the representation contract used to train the existing comparison rankers.
    canonicalize_candidate_representations_with_policy(candidates, association_score, false)
}

pub fn canonicalize_primary_candidate_representations(
    candidates: &mut Vec<Candidate>,
) -> Vec<u64> {
    canonicalize_candidate_representations_with_policy(candidates, |_| None, true)
}

fn canonicalize_candidate_representations_with_policy(
    candidates: &mut Vec<Candidate>,
    association_score: impl Fn(&Candidate) -> Option<f64>,
    merge_singletons: bool,
) -> Vec<u64> {
    let mut canonical = Vec::<Candidate>::with_capacity(candidates.len());
    let mut association_backed_surfaces = Vec::<u64>::new();
    let decoder_winner = candidates.first().map(|candidate| candidate.stable_id);
    // A structural upgrade needs its own path evidence. The high score of a split
    // surface must not make its weaker lexical spelling outrank a better homophone
    // with exactly the same word/readings boundaries.
    let supported_singleton_paths: std::collections::BTreeSet<Vec<String>> = if merge_singletons {
        candidates
            .iter()
            .filter(|candidate| decoder_winner == Some(candidate.stable_id))
            .filter(|candidate| {
                candidates.iter().all(|other| {
                    other.stable_id == candidate.stable_id
                        || other.source_role != LexiconLayerRole::Trusted
                        || other.term_pinyin != candidate.term_pinyin
                        || other.base_log_score() < candidate.base_log_score()
                })
            })
            .map(|candidate| candidate.term_pinyin.clone())
            .collect()
    } else {
        std::collections::BTreeSet::new()
    };
    for candidate in std::mem::take(candidates) {
        if let Some(current) = canonical.iter_mut().find(|current| {
            current.stable_id == candidate.stable_id || current.term == candidate.term
        }) {
            let surface_score = if current.base_log_score() >= candidate.base_log_score() {
                (current.weight, current.score_kind)
            } else {
                (candidate.weight, candidate.score_kind)
            };
            // An all-single-character path has no lexical head worth protecting. Let a stronger
            // multi-syllable representation of the same surface replace it so later composition
            // ranking sees the available dictionary structure. Once a real word anchor exists,
            // keep requiring the replacement to preserve that anchor.
            let current_has_no_lexical_word_anchor = current.lexical_coverage.covered_syllables
                == 0
                && current
                    .term_pinyin
                    .iter()
                    .all(|reading| reading.split_ascii_whitespace().count() == 1);
            let preserves_leading_word_anchor = current_has_no_lexical_word_anchor
                || candidate.terms.first() == current.terms.first()
                || candidate
                    .terms
                    .first()
                    .zip(current.terms.first())
                    .is_some_and(|(cand_head, cur_head)| {
                        cur_head.chars().count() >= 2
                            && cand_head.starts_with(cur_head.as_str())
                            && cand_head.len() > cur_head.len()
                            && candidate.lexical_coverage.covered_syllables
                                > current.lexical_coverage.covered_syllables
                    })
                || (merge_singletons
                    && decoder_winner == Some(current.stable_id)
                    && supported_singleton_paths.contains(&candidate.term_pinyin)
                    && representation_only_merges_singleton_terms(&candidate, current));
            let exposes_stronger_associated_tail = association_score(&candidate)
                .zip(association_score(current))
                .is_some_and(|(candidate_score, current_score)| {
                    candidate_representation_exposes_stronger_associated_tail(
                        &candidate,
                        current,
                        candidate_score,
                        current_score,
                    )
                });
            if (preserves_leading_word_anchor
                && candidate_representation_is_better(&candidate, current))
                || exposes_stronger_associated_tail
            {
                if exposes_stronger_associated_tail
                    && !association_backed_surfaces.contains(&candidate.stable_id)
                {
                    association_backed_surfaces.push(candidate.stable_id);
                }
                *current = candidate;
            }
            current.weight = surface_score.0;
            current.score_kind = surface_score.1;
            continue;
        }
        canonical.push(candidate);
    }
    *candidates = canonical;
    association_backed_surfaces
}

/// A lexical word later in the decoder winner is not a reason to freeze its split head.
/// Accept an already decoded representation that only joins adjacent singleton
/// terms, while retaining every existing multi-syllable word at the same span.
/// No dictionary term, reading, or score is manufactured here.
fn representation_only_merges_singleton_terms(candidate: &Candidate, current: &Candidate) -> bool {
    if candidate.term != current.term
        || candidate.pinyin != current.pinyin
        || candidate.source_role != LexiconLayerRole::Trusted
        || current.source_role != LexiconLayerRole::Trusted
        || candidate.terms.len() >= current.terms.len()
        || candidate.terms.len() != candidate.term_pinyin.len()
        || current.terms.len() != current.term_pinyin.len()
    {
        return false;
    }
    let mut cursor = 0;
    for (term, reading) in candidate.terms.iter().zip(&candidate.term_pinyin) {
        let required = reading.split_ascii_whitespace().count();
        let start = cursor;
        let mut consumed = 0;
        while consumed < required && cursor < current.terms.len() {
            consumed += current.term_pinyin[cursor].split_ascii_whitespace().count();
            cursor += 1;
        }
        if required == 0
            || consumed != required
            || current.terms[start..cursor].concat() != *term
            || current.term_pinyin[start..cursor].join(" ") != *reading
            || (cursor - start > 1
                && current.term_pinyin[start..cursor]
                    .iter()
                    .any(|value| value.split_ascii_whitespace().count() != 1))
        {
            return false;
        }
    }
    cursor == current.terms.len()
}

pub fn candidate_representation_exposes_stronger_associated_tail(
    candidate: &Candidate,
    current: &Candidate,
    candidate_score: f64,
    current_score: f64,
) -> bool {
    if candidate.term != current.term
        || candidate.pinyin != current.pinyin
        || candidate.source_role != LexiconLayerRole::Trusted
        || current.source_role != LexiconLayerRole::Trusted
        || candidate.lexical_coverage != current.lexical_coverage
        || candidate.lexical_coverage.covered_syllables == 0
        || candidate.terms.len() != 2
        || current.terms.len() != 2
        || candidate.term_pinyin.len() != 2
        || current.term_pinyin.len() != 2
    {
        return false;
    }
    let candidate_head_syllables = candidate.term_pinyin[0].split_ascii_whitespace().count();
    let candidate_tail_syllables = candidate.term_pinyin[1].split_ascii_whitespace().count();
    let current_head_syllables = current.term_pinyin[0].split_ascii_whitespace().count();
    let current_tail_syllables = current.term_pinyin[1].split_ascii_whitespace().count();
    candidate_head_syllables == 1
        && candidate_tail_syllables >= 2
        && current_head_syllables >= 2
        && current_tail_syllables == 1
        && current.terms[0].starts_with(&candidate.terms[0])
        && candidate_score.is_finite()
        && current_score.is_finite()
        && candidate_score - current_score >= COMPOSITION_FTRL_MIN_FUSED_DELTA
}

pub fn candidate_representation_is_better(
    candidate: &Candidate,
    current: &Candidate,
) -> bool {
    lexical_coverage_is_strictly_better(candidate, current)
        || (candidate.lexical_coverage == current.lexical_coverage
            && candidate_is_direct_dictionary_term(candidate)
            && !candidate_is_direct_dictionary_term(current))
        || (candidate.lexical_coverage == current.lexical_coverage
            && candidate_is_direct_dictionary_term(candidate)
                == candidate_is_direct_dictionary_term(current)
            && candidate.terms.len() < current.terms.len())
}

pub fn product_candidate_ranks(
    candidates: &[ProductDecodeCandidate],
) -> BTreeMap<u64, usize> {
    candidates
        .iter()
        .enumerate()
        .map(|(index, choice)| (choice.candidate.stable_id, index + 1))
        .collect()
}

pub fn product_candidate_top1(candidates: &[ProductDecodeCandidate]) -> String {
    candidates
        .first()
        .map_or_else(String::new, |choice| choice.candidate.term.clone())
}

pub fn cached_recall_for_resolution(
    decoder: &IncrementalDecoder,
    raw: &str,
    resolution: &CandidateResolution,
    limit: usize,
) -> Vec<Candidate> {
    decoder
        .cached_recall_candidates(limit)
        .into_iter()
        .filter(|candidate| {
            if resolution.correction_count == 0 {
                candidate_reading_matches_raw_pinyin(candidate, raw)
            } else {
                resolution
                    .candidates
                    .iter()
                    .any(|current| current.pinyin == candidate.pinyin)
            }
        })
        .collect()
}

#[cfg(any(test, feature = "test-fixtures"))]
pub fn baseline_product_candidates(
    lexicon: &Lexicon,
    raw_pinyin: &str,
    resolution: &CandidateResolution,
    limit: usize,
    include_mixed_english: bool,
) -> io::Result<Vec<ProductDecodeCandidate>> {
    let mut mixed = super::mixed_english::MixedEnglishRequest::new(lexicon);
    baseline_product_candidates_in_request(
        lexicon,
        raw_pinyin,
        resolution,
        limit,
        include_mixed_english,
        &mut mixed,
    )
}

pub fn baseline_product_candidates_in_request(
    lexicon: &Lexicon,
    raw_pinyin: &str,
    resolution: &CandidateResolution,
    limit: usize,
    include_mixed_english: bool,
    mixed: &mut super::mixed_english::MixedEnglishRequest<'_>,
) -> io::Result<Vec<ProductDecodeCandidate>> {
    let mut output = baseline_product_candidates_with_winner_recovery(
        lexicon,
        raw_pinyin,
        resolution,
        limit,
        include_mixed_english,
        mixed,
    )?;
    restore_attested_exact_decoder_winner(raw_pinyin, resolution, &mut output);
    append_attested_attributive_alternatives(lexicon, raw_pinyin, resolution, limit, &mut output)?;
    Ok(output)
}

/// Absolute dictionary frequency is an admission prior, not evidence that a
/// lower-scoring composition beat the original winner. A trusted exact spelling
/// may retain its win only when its own intact decoder path independently beats
/// the competing paths. Keep the actual dictionary row and its original score.
fn restore_attested_exact_decoder_winner(
    raw: &str,
    resolution: &CandidateResolution,
    output: &mut Vec<ProductDecodeCandidate>,
) {
    if resolution.kind != CandidateResolutionKind::Exact
        || resolution.correction_count != 0
        || resolution.correction_cost != 0
        || resolution.correction.is_some()
        || resolution.consumed_input_bytes != raw.len()
    {
        return;
    }
    let Some(winner) = resolution.candidates.first() else {
        return;
    };
    let Some(position) = output.iter().position(|choice| {
        let c = &choice.candidate;
        choice.consumed_input_bytes == raw.len()
            && c.stable_id == winner.stable_id
            && c.source_role == LexiconLayerRole::Trusted
            && c.score_kind == ime_lexicon::CandidateScoreKind::LexiconFrequency
            && c.weight.is_finite()
            && c.weight > 1.0
            && candidate_is_direct_dictionary_term(c)
            && candidate_reading_matches_raw_pinyin(c, raw)
    }) else {
        return;
    };
    if position == 0
        || output[0]
            .candidate
            .term
            .chars()
            .any(|ch| ch.is_ascii_alphabetic())
    {
        return;
    }
    let direct = &output[position].candidate;
    let Some(support) = resolution
        .candidates
        .iter()
        .filter(|c| {
            c.stable_id == direct.stable_id
                && c.term == direct.term
                && c.pinyin == direct.pinyin
                && c.source_role == LexiconLayerRole::Trusted
                && c.score_kind == ime_lexicon::CandidateScoreKind::DecoderLogScore
                && c.weight.is_finite()
                && candidate_is_direct_dictionary_term(c)
                && c.lexical_coverage == direct.lexical_coverage
        })
        .max_by(|a, b| a.weight.total_cmp(&b.weight))
    else {
        return;
    };
    if resolution.candidates.iter().any(|c| {
        c.stable_id != direct.stable_id
            && c.score_kind == ime_lexicon::CandidateScoreKind::DecoderLogScore
            && candidate_reading_matches_raw_pinyin(c, raw)
            && (!c.weight.is_finite() || c.base_log_score() >= support.base_log_score())
    }) {
        return;
    }
    let candidate = output.remove(position);
    output.insert(0, candidate);
}

/// A complete `word | 的 | word` path can be lost both to surface canonicalization
/// and to a fully lexical winner's incompatible boundary. Preserve the winner's
/// leading and trailing text anchors while recovering the middle boundary from
/// an attested path. Use only vacant slots and that path's own score.
fn append_attested_attributive_alternatives(
    lexicon: &Lexicon,
    raw: &str,
    resolution: &CandidateResolution,
    limit: usize,
    output: &mut Vec<ProductDecodeCandidate>,
) -> io::Result<()> {
    let complete_count = output
        .iter()
        .filter(|c| c.consumed_input_bytes == raw.len())
        .count();
    if resolution.kind != CandidateResolutionKind::Decoded
        || resolution.correction_count != 0
        || resolution.correction_cost != 0
        || resolution.correction.is_some()
        || resolution.consumed_input_bytes != raw.len()
        || complete_count == 0
        || complete_count >= MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES
        || output.len() >= limit
    {
        return Ok(());
    }
    let base = output[0].candidate.clone();
    if output[0].consumed_input_bytes != raw.len()
        || base.source_role != LexiconLayerRole::Trusted
        || base.score_kind != ime_lexicon::CandidateScoreKind::DecoderLogScore
        || !decoded_candidate_is_complete_multiword_chain(&base)
        || base.terms.len() != 2
        || !candidate_reading_matches_raw_pinyin(&base, raw)
    {
        return Ok(());
    }
    let mut slots = MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES - complete_count;
    let mut lookup = BTreeMap::<String, Vec<Candidate>>::new();
    for candidate in resolution
        .candidates
        .iter()
        .take(MAX_COMPOSITION_RERANK_CANDIDATES)
    {
        if slots == 0 || output.len() >= limit {
            break;
        }
        if candidate.source_role != LexiconLayerRole::Trusted
            || candidate.score_kind != ime_lexicon::CandidateScoreKind::DecoderLogScore
            || !candidate.weight.is_finite()
            || candidate.pinyin != base.pinyin
            || candidate.terms.len() != 3
            || candidate.term_pinyin.len() != 3
            || candidate.terms[1] != "的"
            || candidate.term_pinyin[1] != "de"
            || !candidate.terms[0].starts_with(&base.terms[0])
            || candidate.terms[0].len() <= base.terms[0].len()
            || !base.terms[1].ends_with(&candidate.terms[2])
            || candidate.terms[2].len() >= base.terms[1].len()
            || candidate.terms.concat() != candidate.term
            || candidate.term_pinyin.join(" ") != candidate.pinyin
            || candidate.lexical_coverage.covered_syllables + 1
                != candidate.lexical_coverage.total_syllables
            || base.base_log_score() - candidate.base_log_score() > 2.5
            || !candidate_reading_matches_raw_pinyin(candidate, raw)
            || output.iter().any(|c| {
                c.candidate.stable_id == candidate.stable_id || c.candidate.term == candidate.term
            })
        {
            continue;
        }
        let mut attested = true;
        for index in [0, 2] {
            let reading = &candidate.term_pinyin[index];
            let syllables = reading.split_ascii_whitespace().count();
            if syllables < 2 || candidate.terms[index].chars().count() != syllables {
                attested = false;
                break;
            }
            if !lookup.contains_key(reading) {
                lookup.insert(
                    reading.clone(),
                    lexicon.query_dictionary_key(reading, MAX_UI_CANDIDATES)?,
                );
            }
            if !lookup[reading].iter().any(|entry| {
                entry.term == candidate.terms[index]
                    && entry.source_role.is_trusted()
                    && entry.weight > 1.0
            }) {
                attested = false;
                break;
            }
        }
        if attested {
            let position = output
                .iter()
                .rposition(|c| c.consumed_input_bytes == raw.len())
                .unwrap()
                + 1;
            output.insert(
                position,
                ProductDecodeCandidate {
                    candidate: candidate.clone(),
                    consumed_input_bytes: raw.len(),
                    subtitle: None,
                },
            );
            slots -= 1;
        }
    }
    Ok(())
}

fn baseline_product_candidates_with_winner_recovery(
    lexicon: &Lexicon,
    raw_pinyin: &str,
    resolution: &CandidateResolution,
    limit: usize,
    include_mixed_english: bool,
    mixed: &mut super::mixed_english::MixedEnglishRequest<'_>,
) -> io::Result<Vec<ProductDecodeCandidate>> {
    let mut output = baseline_product_candidates_base(
        lexicon,
        raw_pinyin,
        resolution,
        limit,
        include_mixed_english,
        mixed,
    )?;
    let Some(decoder_winner) = resolution.candidates.first() else {
        return Ok(output);
    };
    if resolution.kind != CandidateResolutionKind::Decoded
        || resolution.correction_count != 0
        || resolution.consumed_input_bytes != raw_pinyin.len()
        || output.first().is_some_and(|choice| {
            choice.candidate.stable_id == decoder_winner.stable_id
                || choice
                    .candidate
                    .term
                    .chars()
                    .any(|ch| ch.is_ascii_alphabetic())
        })
    {
        return Ok(output);
    }
    let already_present = output.iter().any(|choice| {
        choice.candidate.stable_id == decoder_winner.stable_id
            && choice.consumed_input_bytes == raw_pinyin.len()
    });
    let complete_count = output
        .iter()
        .filter(|choice| choice.consumed_input_bytes == raw_pinyin.len())
        .count();
    if !already_present && complete_count >= MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES {
        return Ok(output);
    }
    let mut old_paths = resolution
        .candidates
        .iter()
        .filter(|candidate| candidate.stable_id == decoder_winner.stable_id)
        .cloned()
        .collect::<Vec<_>>();
    canonicalize_candidate_representations(&mut old_paths);
    let mut upgraded = resolution.clone();
    canonicalize_primary_candidate_representations(&mut upgraded.candidates);
    if old_paths
        .first()
        .zip(upgraded.candidates.first())
        .is_none_or(|(old, new)| old.terms == new.terms && old.term_pinyin == new.term_pinyin)
    {
        return Ok(output);
    }
    let upgraded_output = baseline_product_candidates_base(
        lexicon,
        raw_pinyin,
        &upgraded,
        limit,
        include_mixed_english,
        mixed,
    )?;
    if let Some(winner) = upgraded_output.into_iter().next().filter(|choice| {
        choice.candidate.stable_id == decoder_winner.stable_id
            && choice.consumed_input_bytes == raw_pinyin.len()
    }) {
        // Restore a structurally lost decoder winner without rebuilding the other
        // surfaces against its new boundaries. Existing complete alternatives keep
        // their order and their Top-3 slots; partial selections retain their bytes.
        output.retain(|choice| choice.candidate.stable_id != winner.candidate.stable_id);
        output.insert(0, winner);
        organize_decoded_product_homepage(&mut output, raw_pinyin.len(), &[]);
        output.truncate(limit);
    }
    Ok(output)
}

fn baseline_product_candidates_base(
    lexicon: &Lexicon,
    raw_pinyin: &str,
    resolution: &CandidateResolution,
    limit: usize,
    include_mixed_english: bool,
    mixed: &mut super::mixed_english::MixedEnglishRequest<'_>,
) -> io::Result<Vec<ProductDecodeCandidate>> {
    if resolution
        .candidates
        .first()
        .is_some_and(|c| c.pinyin.starts_with("mixed"))
    {
        let mut candidates = Vec::new();
        if include_mixed_english {
            mixed.merge_for_resolution(raw_pinyin, resolution, limit, &mut candidates)?;
        }
        if candidates.is_empty() {
            for cand in resolution.candidates.iter().take(limit) {
                candidates.push(ProductDecodeCandidate {
                    candidate: cand.clone(),
                    consumed_input_bytes: resolution.consumed_input_bytes,
                    subtitle: None,
                });
            }
        }
        append_product_leading_homophones(lexicon, raw_pinyin, resolution, limit, &mut candidates)?;
        return Ok(candidates);
    }
    if let Some((reading, removed_at, canonical)) =
        repeated_key_product_projection(raw_pinyin, resolution)
    {
        let mut candidates = baseline_product_candidates_base(
            lexicon,
            &reading,
            &canonical,
            limit,
            include_mixed_english,
            mixed,
        )?;
        // Canonical spelling must not discard the repeated-key lane's protected Core winner.
        // Later syntax comparisons may qualify an alternative, but generic product templates
        // cannot silently replace the decoder's interpretation during this local projection.
        if let Some(winner) = canonical.candidates.first().cloned() {
            candidates.retain(|choice| {
                choice.candidate.stable_id != winner.stable_id
                    && choice.candidate.term != winner.term
            });
            candidates.insert(
                0,
                ProductDecodeCandidate {
                    candidate: winner,
                    consumed_input_bytes: reading.len(),
                    subtitle: None,
                },
            );
            organize_decoded_product_homepage(&mut candidates, reading.len(), &[]);
            candidates.truncate(limit);
        }
        restore_repeated_key_consumption(&mut candidates, removed_at);
        return Ok(candidates);
    }
    let mut structural_resolution = resolution.clone();
    if resolution.kind == CandidateResolutionKind::Decoded {
        canonicalize_candidate_representations(&mut structural_resolution.candidates);
    }
    if resolution.kind == CandidateResolutionKind::Decoded
        && resolution.correction_count == 0
        && let Some(base) = structural_resolution.candidates.first().cloned()
        && let Some(index) = structural_resolution
            .candidates
            .iter()
            .position(|alternative| {
                base.lexical_coverage.total_syllables >= 7
                    && base.lexical_coverage.covered_syllables
                        < base.lexical_coverage.total_syllables
                    && alternative.pinyin == base.pinyin
                    && (alternative.lexical_coverage.covered_syllables
                        == alternative.lexical_coverage.total_syllables
                        || alternative.lexical_coverage.covered_syllables
                            >= base.lexical_coverage.covered_syllables + 2)
                    && alternative.terms.len() + 1 <= base.terms.len()
                    && alternative.terms.len() >= 3
                    && base.terms.len() >= 3
                    && alternative.terms.first() == base.terms.first()
                    && base.terms[0].chars().count() >= 2
                    && base.base_log_score() - alternative.base_log_score() <= 1.0
            })
        && index > 0
    {
        structural_resolution.candidates.swap(0, index);
    }
    let resolution = &structural_resolution;
    let winner = resolution
        .candidates
        .first()
        .map(|candidate| candidate.stable_id);
    let mut candidates = product_decode_candidates_with_semantic_winner(
        lexicon, raw_pinyin, resolution, limit, None, winner,
    )?;
    // Rule D (docs/132): an abbreviation is a list of whole entries, not a composition followed by
    // its prefix words and characters, so it keeps every entry instead of the homepage's three.
    let abbreviation_list = is_abbreviation_input(raw_pinyin, resolution)
        && !super::ABBREVIATION_HOMEPAGE.load(std::sync::atomic::Ordering::Relaxed);
    if resolution.kind == CandidateResolutionKind::Decoded
        && resolution.correction_count == 0
        && resolution.consumed_input_bytes == raw_pinyin.len()
        && !abbreviation_list
    {
        let mut alternate_ids = Vec::new();
        if let Some(base) = resolution.candidates.first() {
            // A trusted long-word spelling with placeholder frequency still deserves one
            // selectable position when it differs only in the first homophone. Its real
            // source weight is retained; it never replaces the decoder's first choice.
            if let (Some(head), Some(reading)) = (base.terms.first(), base.term_pinyin.first())
                && head.chars().count() >= 3
                && base.terms.len() >= 2
            {
                let entries = lexicon.query_dictionary_key(reading, 16)?;
                if let Some(original) = entries.iter().find(|entry| &entry.term == head) {
                    for entry in &entries {
                        if !entry.source_role.is_trusted()
                            || entry.weight > 1.0
                            || entry.term == *head
                            || !entry.term.chars().skip(1).eq(head.chars().skip(1))
                        {
                            continue;
                        }
                        let mut alternative = base.clone();
                        alternative.terms[0] = entry.term.clone();
                        alternative.term = alternative.terms.concat();
                        alternative.stable_id =
                            stable_candidate_id(&alternative.term, &alternative.pinyin);
                        alternative.weight +=
                            (entry.base_log_score() - original.base_log_score()) as f32;
                        alternate_ids.push(alternative.stable_id);
                        push_product_decode_candidate(
                            &mut candidates,
                            alternative,
                            resolution.consumed_input_bytes,
                            limit,
                        );
                        break;
                    }
                }
            }
            append_same_frame_middle_words(
                lexicon,
                resolution,
                limit,
                &mut candidates,
                &mut alternate_ids,
            )?;
        }
        append_supported_interior_homophones(
            lexicon,
            raw_pinyin,
            resolution,
            limit,
            &mut candidates,
        )?;
        organize_decoded_product_homepage(
            &mut candidates,
            resolution.consumed_input_bytes,
            &alternate_ids,
        );
        append_supported_leading_homophone(
            lexicon,
            raw_pinyin,
            resolution,
            limit,
            &mut candidates,
        )?;
        append_same_frame_head_word_alternatives(
            lexicon,
            raw_pinyin,
            resolution,
            limit,
            &mut candidates,
        )?;
    }
    if include_mixed_english {
        mixed.merge_for_resolution(raw_pinyin, resolution, limit, &mut candidates)?;
    }
    append_product_leading_homophones(lexicon, raw_pinyin, resolution, limit, &mut candidates)?;
    Ok(candidates)
}

/// An abbreviation resolution (`ky` -> 可以): whole entries with one syllable per typed initial,
/// whose reading is not the typed text.
pub fn is_abbreviation_input(raw_pinyin: &str, resolution: &CandidateResolution) -> bool {
    resolution.kind == CandidateResolutionKind::Decoded
        && resolution.correction_count == 0
        && resolution.candidates.first().is_some_and(|candidate| {
            (candidate.lexical_coverage.total_syllables == raw_pinyin.len()
                || (resolution.consumed_input_bytes > 0
                    && (2..=raw_pinyin.len())
                        .contains(&candidate.lexical_coverage.total_syllables)
                    && candidate
                        .pinyin
                        .bytes()
                        .filter(|b| !b.is_ascii_whitespace())
                        .count()
                        > resolution.consumed_input_bytes))
                && !candidate_reading_matches_raw_pinyin(candidate, raw_pinyin)
        })
}

/// Use the ordinary product policy after a proven single duplicate deletion. This is a local
/// selection view only: the original resolution, model features and correction annotation keep
/// their actual edit metadata. Never grant the same access to unrelated or mixed-edit readings.
fn repeated_key_product_projection(
    raw: &str,
    resolution: &CandidateResolution,
) -> Option<(String, usize, CandidateResolution)> {
    if resolution.kind != CandidateResolutionKind::Decoded {
        return None;
    }
    let (reading, removed_at) = verified_repeated_key_reading(raw, resolution)?;
    if !candidate_reading_matches_raw_pinyin(resolution.candidates.first()?, &reading) {
        return None;
    }
    let mut canonical = resolution.clone();
    canonical
        .candidates
        .retain(|candidate| candidate_reading_matches_raw_pinyin(candidate, &reading));
    canonicalize_candidate_representations(&mut canonical.candidates);
    canonical.consumed_input_bytes = reading.len();
    canonical.correction = None;
    canonical.correction_count = 0;
    canonical.correction_cost = 0;
    Some((reading, removed_at, canonical))
}

pub fn is_repeated_letter_fast_correction(correction: &ime_lexicon::PinyinCorrection) -> bool {
    if correction.kind != ime_lexicon::CorrectionKind::ExtraLetter
        || correction.typed.len() != correction.corrected_syllable.len() + 1
    {
        return false;
    }
    let typed = correction.typed.as_bytes();
    (1..typed.len()).any(|index| {
        if typed[index] != typed[index - 1] {
            return false;
        }
        let mut corrected = typed.to_vec();
        corrected.remove(index);
        corrected == correction.corrected_syllable.as_bytes()
    })
}

fn verified_repeated_key_reading(
    raw: &str,
    resolution: &CandidateResolution,
) -> Option<(String, usize)> {
    let correction = resolution.correction.as_ref()?;
    if !matches!(
        resolution.kind,
        CandidateResolutionKind::Decoded | CandidateResolutionKind::Completion
    ) || resolution.consumed_input_bytes != raw.len()
        || resolution.correction_count != 1
        || resolution.correction_cost != correction.cost
        || !raw.bytes().all(|byte| byte.is_ascii_lowercase())
        || raw.get(correction.input_start..correction.input_end) != Some(correction.typed.as_str())
        || !is_repeated_letter_fast_correction(correction)
    {
        return None;
    }
    let typed = correction.typed.as_bytes();
    let local_removed = (1..typed.len()).find(|&index| {
        if typed[index] != typed[index - 1] {
            return false;
        }
        let mut repaired = typed.to_vec();
        repaired.remove(index);
        repaired == correction.corrected_syllable.as_bytes()
    })?;
    let removed_at = correction.input_start + local_removed;
    let mut reading = raw.to_owned();
    reading.remove(removed_at);
    if !resolution
        .candidates
        .first()?
        .pinyin
        .replace(' ', "")
        .starts_with(&reading)
    {
        return None;
    }
    Some((reading, removed_at))
}

fn restore_repeated_key_consumption(candidates: &mut [ProductDecodeCandidate], removed_at: usize) {
    for candidate in candidates {
        if candidate.consumed_input_bytes >= removed_at {
            candidate.consumed_input_bytes += 1;
        }
    }
}

/// The prefix words and the matching leading character are built from the decoder's first complete
/// row. When a later layer puts another complete row first they describe a sentence that lost:
/// `guofuminruo` decoded as 过富民若 and was promoted to 国富民若, yet offered no 国富 and listed 过
/// before 国. Rebuild them from the row that is first now, under the same admission as the build.
/// Rows already listed move up instead of repeating; the old winner's rows stay behind them.
pub fn refresh_partial_rows_for_new_first(
    lexicon: &Lexicon,
    raw: &str,
    choices: &mut Vec<ProductDecodeCandidate>,
    limit: usize,
) -> io::Result<bool> {
    let Some(first) = choices
        .first()
        .filter(|choice| choice.consumed_input_bytes == raw.len())
        .map(|choice| choice.candidate.clone())
    else {
        return Ok(false);
    };
    let prefixes = lexicon.query_decoded_prefix_terms(
        &first.term,
        &first.pinyin,
        ime_lexicon::MAX_PREFIX_WORD_SYLLABLES,
        MAX_PRODUCT_PREFIX_CANDIDATES,
    )?;
    let strongest_prefix_weight = prefixes
        .iter()
        .map(|prefix| prefix.candidate.weight)
        .fold(0.0_f32, f32::max);
    let mut fresh = prefixes
        .into_iter()
        .filter(|prefix| {
            first.term.starts_with(&prefix.candidate.term)
                || candidate_has_product_homepage_confidence(
                    &prefix.candidate,
                    strongest_prefix_weight,
                    false,
                )
        })
        .map(|prefix| ProductDecodeCandidate {
            candidate: prefix.candidate,
            consumed_input_bytes: ime_lexicon::raw_consumed_bytes_for_letters(
                raw,
                prefix.consumed_input_bytes,
            ),
            subtitle: None,
        })
        .collect::<Vec<_>>();
    fresh.extend(semantic_leading_character(lexicon, raw, &first)?);
    fresh.retain(|row| row.consumed_input_bytes < raw.len());
    if fresh.is_empty() {
        return Ok(false);
    }
    choices.retain(|choice| {
        !fresh.iter().any(|row| {
            row.candidate.term == choice.candidate.term
                && row.consumed_input_bytes == choice.consumed_input_bytes
        })
    });
    let position = choices
        .iter()
        .take_while(|choice| choice.consumed_input_bytes == raw.len())
        .count();
    choices.splice(position..position, fresh);
    choices.truncate(limit);
    Ok(true)
}

/// The first page's prefix word that does not begin the first row should offer what no row of the
/// page does (docs/159). The page lists the first row's own prefix word and the heaviest other
/// word of the same reading. When a complete row of the page already is that other word followed
/// by the first row's tail, selecting that row gives the word, and the row of the prefix word
/// repeats it: shishizhibiao showed 实施指标, 试试指标 and 事实指标 with the prefix words 实施 and
/// 事实, and 实时, the reading's fourth word, was nowhere, so 实时指标 could only be spelled
/// character by character. Such a prefix word gives its row to the heaviest word of the reading
/// with the same first-page confidence that no complete row of the page gives in that way (实时).
/// The complete rows, the first row's own prefix words and every row `keeps` names (the user's own
/// words) stay as they are. Returns the rows replaced.
pub fn replace_served_prefix_words(
    lexicon: &Lexicon,
    raw: &str,
    choices: &mut [ProductDecodeCandidate],
    page_size: usize,
    keeps: impl Fn(&Candidate) -> bool,
) -> io::Result<usize> {
    let Some(first) = choices
        .first()
        .filter(|choice| {
            choice.consumed_input_bytes == raw.len()
                && candidate_reading_matches_raw_pinyin(&choice.candidate, raw)
        })
        .map(|choice| choice.candidate.clone())
    else {
        return Ok(0);
    };
    let page = page_size.min(choices.len());
    let complete = choices[..page]
        .iter()
        .filter(|choice| choice.consumed_input_bytes == raw.len())
        .map(|choice| choice.candidate.term.clone())
        .collect::<Vec<_>>();
    // A complete row of the page is `word` followed by the first row's text after as many
    // characters.
    let served = |word: &str| {
        let tail = first
            .term
            .chars()
            .skip(word.chars().count())
            .collect::<String>();
        !tail.is_empty()
            && complete
                .iter()
                .any(|text| text.strip_prefix(word) == Some(tail.as_str()))
    };
    let repeated = (1..page)
        .filter(|index| {
            let row = &choices[*index];
            row.consumed_input_bytes < raw.len()
                && row.candidate.term.chars().count() >= 2
                && !first.term.starts_with(&row.candidate.term)
                && served(&row.candidate.term)
                && !keeps(&row.candidate)
        })
        .collect::<Vec<_>>();
    if repeated.is_empty() {
        return Ok(0);
    }
    let prefixes = lexicon.query_decoded_prefix_terms(
        &first.term,
        &first.pinyin,
        ime_lexicon::MAX_PREFIX_WORD_SYLLABLES,
        MAX_PRODUCT_PREFIX_CANDIDATES + MAX_SERVED_PREFIX_WORD_LOOKUP,
    )?;
    let strongest_prefix_weight = prefixes
        .iter()
        .map(|prefix| prefix.candidate.weight)
        .fold(0.0_f32, f32::max);
    let mut replaced = 0;
    for index in repeated {
        let consumed = choices[index].consumed_input_bytes;
        let fresh = prefixes.iter().find(|prefix| {
            ime_lexicon::raw_consumed_bytes_for_letters(raw, prefix.consumed_input_bytes)
                == consumed
                && !first.term.starts_with(&prefix.candidate.term)
                && candidate_has_product_homepage_confidence(
                    &prefix.candidate,
                    strongest_prefix_weight,
                    false,
                )
                && !served(&prefix.candidate.term)
                && !crate::spoken_collocations::is_blunt_slang_blocked(&prefix.candidate.term)
                && !choices
                    .iter()
                    .any(|choice| choice.candidate.term == prefix.candidate.term)
        });
        if let Some(fresh) = fresh {
            choices[index] = ProductDecodeCandidate {
                candidate: fresh.candidate.clone(),
                consumed_input_bytes: ime_lexicon::raw_consumed_bytes_for_letters(
                    raw,
                    fresh.consumed_input_bytes,
                ),
                subtitle: None,
            };
            replaced += 1;
        }
    }
    Ok(replaced)
}

fn append_same_frame_middle_words(
    lexicon: &Lexicon,
    resolution: &CandidateResolution,
    limit: usize,
    candidates: &mut Vec<ProductDecodeCandidate>,
    alternate_ids: &mut Vec<u64>,
) -> io::Result<()> {
    let Some(base) = resolution.candidates.first() else {
        return Ok(());
    };
    for alternative in resolution.candidates.iter().skip(1) {
        if alternate_ids.len() >= 2 {
            break;
        }
        if !same_frame_middle_word_alternative(base, alternative) {
            continue;
        }
        let changed = base
            .terms
            .iter()
            .zip(&alternative.terms)
            .position(|(a, b)| a != b)
            .unwrap();
        let trusted = lexicon
            .query_dictionary_key(&alternative.term_pinyin[changed], 16)?
            .iter()
            .any(|entry| {
                entry.term == alternative.terms[changed] && entry.source_role.is_trusted()
            });
        if trusted && !alternate_ids.contains(&alternative.stable_id) {
            alternate_ids.push(alternative.stable_id);
            push_product_decode_candidate(
                candidates,
                alternative.clone(),
                resolution.consumed_input_bytes,
                limit,
            );
        }
    }
    Ok(())
}

pub fn append_product_leading_homophones(
    lexicon: &Lexicon,
    raw_pinyin: &str,
    resolution: &CandidateResolution,
    limit: usize,
    candidates: &mut Vec<ProductDecodeCandidate>,
) -> io::Result<()> {
    let limit = limit.min(MAX_UI_CANDIDATES);
    if candidates.len() >= limit || is_abbreviation_input(raw_pinyin, resolution) {
        return Ok(());
    }
    // Finalize the compact product list first. Extra partial homophones must not use slots
    // needed by complete alternatives, participate in model ranking, or replace existing rows.
    for single in lexicon.query_leading_single_characters(raw_pinyin, limit)? {
        if single.consumed_input_bytes >= raw_pinyin.len()
            || candidates.iter().any(|choice| {
                choice.candidate.stable_id == single.candidate.stable_id
                    || choice.candidate.term == single.candidate.term
            })
        {
            continue;
        }
        candidates.push(ProductDecodeCandidate {
            candidate: single.candidate,
            consumed_input_bytes: single.consumed_input_bytes,
            subtitle: None,
        });
        if candidates.len() == limit {
            break;
        }
    }
    Ok(())
}

pub fn append_supported_leading_homophone(
    lexicon: &Lexicon,
    raw: &str,
    resolution: &CandidateResolution,
    limit: usize,
    output: &mut Vec<ProductDecodeCandidate>,
) -> io::Result<()> {
    let complete_count = output
        .iter()
        .filter(|c| c.consumed_input_bytes == raw.len())
        .count();
    if resolution.kind != CandidateResolutionKind::Decoded
        || resolution.correction_count != 0
        || resolution.consumed_input_bytes != raw.len()
        || complete_count == 0
        || complete_count >= MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES
        || output.len() >= limit
    {
        return Ok(());
    }
    let base = &output[0].candidate;
    if output[0].consumed_input_bytes != raw.len()
        || base.source_role != LexiconLayerRole::Trusted
        || !candidate_reading_matches_raw_pinyin(base, raw)
        || base.terms.len() < 2
        || base.terms.len() != base.term_pinyin.len()
        || base.terms[0].chars().count() != 1
        || base.term_pinyin[0].split_ascii_whitespace().count() != 1
        || base.term_pinyin[1].split_ascii_whitespace().count() < 2
    {
        return Ok(());
    }
    let syllables = base.pinyin.split_ascii_whitespace().collect::<Vec<_>>();
    // Prefix evidence is local: it cannot resolve a longer sentence's predicate or referent.
    // Keep this recall lane to a short predicate fragment, before wider sentence semantics.
    if !(3..=4).contains(&syllables.len()) || base.term.chars().count() != syllables.len() {
        return Ok(());
    }
    // A leading singleton is not covered by the interior-word recall rule. A stronger,
    // independently stored two-syllable prefix can justify one selectable alternative,
    // but cannot justify changing the winner, its word boundaries, or its score.
    let prefixes = lexicon.query_dictionary_key(&syllables[..2].join(" "), MAX_UI_CANDIDATES)?;
    let base_prefix = base.term.chars().take(2).collect::<String>();
    let Some(base_support) = prefixes.iter().find(|entry| {
        entry.term == base_prefix && entry.source_role.is_trusted() && entry.weight > 1.0
    }) else {
        return Ok(());
    };
    for candidate in resolution
        .candidates
        .iter()
        .take(MAX_COMPOSITION_RERANK_CANDIDATES)
    {
        if candidate.source_role != LexiconLayerRole::Trusted
            || candidate.pinyin != base.pinyin
            || candidate.term_pinyin != base.term_pinyin
            || candidate.terms.len() != base.terms.len()
            || candidate.terms[0].chars().count() != 1
            || candidate.terms[0] == base.terms[0]
            || candidate.terms[1..] != base.terms[1..]
            || !lexical_coverage_is_not_worse(candidate, base)
            || base.base_log_score() - candidate.base_log_score() > 2.5
            || !candidate_reading_matches_raw_pinyin(candidate, raw)
            || decoded_candidate_has_nonterminal_sentence_particle(candidate)
            || output.iter().any(|c| {
                c.candidate.stable_id == candidate.stable_id || c.candidate.term == candidate.term
            })
        {
            continue;
        }
        let prefix = candidate.term.chars().take(2).collect::<String>();
        if prefixes.iter().any(|entry| {
            entry.term == prefix
                && entry.source_role.is_trusted()
                && entry.base_log_score() > base_support.base_log_score()
        }) {
            // Only fill a vacant complete slot. Existing complete and partial candidates
            // retain their relative order, IDs, scores, and input consumption.
            let position = output
                .iter()
                .rposition(|c| c.consumed_input_bytes == raw.len())
                .unwrap()
                + 1;
            output.insert(
                position,
                ProductDecodeCandidate {
                    candidate: candidate.clone(),
                    consumed_input_bytes: raw.len(),
                    subtitle: None,
                },
            );
            break;
        }
    }
    Ok(())
}

/// Bounded fallback recall when `ime-engine` does not rerank (e.g. `SensitiveBaseOnly` or without
/// `lattice-lm.bin`): when the winner begins with a 2-char word and there are still vacant
/// complete slots (`complete_count < MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES` and
/// `output.len() < limit`), append up to 2 same-frame `Trusted` 2-char head alternatives without
/// altering Top-1 or any existing order.
pub fn append_same_frame_head_word_alternatives(
    lexicon: &Lexicon,
    raw: &str,
    resolution: &CandidateResolution,
    limit: usize,
    output: &mut Vec<ProductDecodeCandidate>,
) -> io::Result<()> {
    let mut complete_count = output
        .iter()
        .filter(|c| c.consumed_input_bytes == raw.len())
        .count();
    if resolution.kind != CandidateResolutionKind::Decoded
        || resolution.correction_count != 0
        || resolution.consumed_input_bytes != raw.len()
        || complete_count == 0
        || complete_count >= MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES
        || output.len() >= limit
    {
        return Ok(());
    }
    let base = output[0].candidate.clone();
    if output[0].consumed_input_bytes != raw.len()
        || base.source_role != LexiconLayerRole::Trusted
        || !candidate_reading_matches_raw_pinyin(&base, raw)
        || base.terms.len() < 2
        || base.terms.len() != base.term_pinyin.len()
        || base.terms[0].chars().count() != 2
        || base.term_pinyin[0].split_ascii_whitespace().count() != 2
    {
        return Ok(());
    }
    let mut added = 0_usize;
    for candidate in resolution
        .candidates
        .iter()
        .skip(1)
        .take(MAX_COMPOSITION_RERANK_CANDIDATES)
    {
        if added >= 2
            || complete_count >= MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES
            || output.len() >= limit
        {
            break;
        }
        if candidate.source_role != LexiconLayerRole::Trusted
            || candidate.pinyin != base.pinyin
            || candidate.term_pinyin != base.term_pinyin
            || candidate.terms.len() != base.terms.len()
            || candidate.terms[0] == base.terms[0]
            || candidate.terms[0].chars().count() != 2
            || candidate.terms[1..] != base.terms[1..]
            || !lexical_coverage_is_not_worse(candidate, &base)
            || base.base_log_score() - candidate.base_log_score() > 2.5
            || !candidate_reading_matches_raw_pinyin(candidate, raw)
            || decoded_candidate_has_nonterminal_sentence_particle(candidate)
            || output.iter().any(|c| {
                c.candidate.stable_id == candidate.stable_id || c.candidate.term == candidate.term
            })
        {
            continue;
        }
        if !lexicon
            .trusted_term_weight(&candidate.terms[0], &candidate.term_pinyin[0])?
            .is_some_and(|w| w >= 5_000.0)
        {
            continue;
        }
        let position = output
            .iter()
            .rposition(|c| c.consumed_input_bytes == raw.len())
            .unwrap()
            + 1;
        output.insert(
            position,
            ProductDecodeCandidate {
                candidate: candidate.clone(),
                consumed_input_bytes: raw.len(),
                subtitle: None,
            },
        );
        complete_count += 1;
        added += 1;
    }
    Ok(())
}

pub fn append_supported_interior_homophones(
    lexicon: &Lexicon,
    raw: &str,
    resolution: &CandidateResolution,
    limit: usize,
    output: &mut Vec<ProductDecodeCandidate>,
) -> io::Result<()> {
    if resolution.kind != CandidateResolutionKind::Decoded
        || resolution.correction_count != 0
        || resolution.consumed_input_bytes != raw.len()
        || output.len() >= limit
    {
        return Ok(());
    }
    let Some(base) = output.first().map(|choice| choice.candidate.clone()) else {
        return Ok(());
    };
    let base_chars = base.term.chars().collect::<Vec<_>>();
    let syllables = base.pinyin.split_ascii_whitespace().collect::<Vec<_>>();
    if base_chars.len() < 4 || base_chars.len() != syllables.len() {
        return Ok(());
    }
    let mut lookup = BTreeMap::<String, Vec<Candidate>>::new();
    for candidate in resolution
        .candidates
        .iter()
        .take(MAX_COMPOSITION_RERANK_CANDIDATES)
    {
        if candidate.pinyin != base.pinyin
            || candidate.term == base.term
            || base.base_log_score() - candidate.base_log_score() > 2.5
            || output
                .iter()
                .any(|choice| choice.candidate.term == candidate.term)
            || decoded_candidate_has_nonterminal_sentence_particle(candidate)
            || decoded_candidate_folds_particle_after_splitting_word(candidate, &base)
            || decoded_candidate_folds_terminal_particle_after_head_substitution(candidate, &base)
            || decoded_candidate_omits_terminal_particle_after_head_substitution(candidate, &base)
        {
            continue;
        }
        let chars = candidate.term.chars().collect::<Vec<_>>();
        if chars.len() != base_chars.len() {
            continue;
        }
        let preserves_head =
            candidate
                .terms
                .first()
                .zip(base.terms.first())
                .is_some_and(|(head, base_head)| {
                    head == base_head
                        || (head.starts_with(base_head)
                            && head.len() > base_head.len()
                            && lexical_coverage_is_not_worse(candidate, &base))
                });
        if !preserves_head {
            continue;
        }
        let first_word_unchanged = candidate.terms.first() == base.terms.first();
        let minimum_word_start = if first_word_unchanged {
            base.term_pinyin
                .first()
                .map_or(0, |reading| reading.split_ascii_whitespace().count())
        } else {
            0
        };
        let differences = chars
            .iter()
            .zip(&base_chars)
            .enumerate()
            .filter_map(|(index, (left, right))| (left != right).then_some(index))
            .collect::<Vec<_>>();
        let [changed] = differences.as_slice() else {
            continue;
        };
        // Preserve the leading text and a complete trailing anchor. This fills a bounded recall
        // slot; it neither changes the winner nor licenses an unrelated head or final particle.
        if *changed == 0 || *changed + 2 >= chars.len() {
            continue;
        }
        let mut supported = false;
        for start in changed.saturating_sub(3).max(minimum_word_start)..=*changed {
            for end in (*changed + 1).max(start + 2)..=(start + 4).min(chars.len()) {
                let key = syllables[start..end].join(" ");
                if !lookup.contains_key(&key) {
                    lookup.insert(
                        key.clone(),
                        lexicon.query_dictionary_key(&key, MAX_UI_CANDIDATES)?,
                    );
                }
                let text = chars[start..end].iter().collect::<String>();
                if lookup[&key].iter().any(|word| word.term == text) {
                    supported = true;
                    break;
                }
            }
            if supported {
                break;
            }
        }
        if supported && !unsupported_negated_alternative(lexicon, &base, candidate)? {
            push_product_decode_candidate(output, candidate.clone(), raw.len(), limit);
        }
    }
    Ok(())
}

fn same_frame_middle_word_alternative(base: &Candidate, alternative: &Candidate) -> bool {
    if base.terms.len() < 3
        || base.terms.len() != alternative.terms.len()
        || base.term_pinyin != alternative.term_pinyin
        || base.terms.first() != alternative.terms.first()
        || base.terms.last() != alternative.terms.last()
        || base.base_log_score() - alternative.base_log_score() > 2.5
        || !lexical_coverage_is_not_worse(alternative, base)
    {
        return false;
    }
    let changes = base
        .terms
        .iter()
        .zip(&alternative.terms)
        .filter(|(a, b)| a != b)
        .collect::<Vec<_>>();
    changes.len() == 1 && changes[0].0.chars().count() >= 2 && changes[0].1.chars().count() >= 2
}

pub fn rerank_comparison_payload(
    primary: &[ProductDecodeCandidate],
    reranked: &[ProductDecodeCandidate],
) -> ime_ipc_protocol::RerankPreviewPayload {
    let primary_ranks = product_candidate_ranks(primary);
    ime_ipc_protocol::RerankPreviewPayload {
        primary_ranks: reranked
            .iter()
            .map(|choice| {
                primary_ranks
                    .get(&choice.candidate.stable_id)
                    .copied()
                    .unwrap_or(0) as u8
            })
            .collect(),
        candidates: reranked
            .iter()
            .enumerate()
            .map(|(rank, choice)| DecodeCandidatePayload {
                stable_id: choice.candidate.stable_id,
                text: choice.candidate.term.clone(),
                score: choice.candidate.weight,
                base_rank: rank as u8,
                consumed_input_bytes: choice.consumed_input_bytes as u16,
            })
            .collect(),
    }
}

pub fn nearby_trusted_middle_homophone(candidate: &Candidate, base: &Candidate) -> bool {
    let candidate_chars = candidate.term.chars().collect::<Vec<_>>();
    let base_chars = base.term.chars().collect::<Vec<_>>();
    let frequency_gap = if candidate.score_kind == ime_lexicon::CandidateScoreKind::LexiconFrequency
        && base.score_kind == ime_lexicon::CandidateScoreKind::LexiconFrequency
    {
        // This is a recall gate between equal-length dictionary readings. Keep the
        // source-confidence bonus from erasing a frequency-near secondary spelling.
        (f64::from(base.weight.max(0.0001)).ln() - f64::from(candidate.weight.max(0.0001)).ln())
            .abs()
    } else {
        (base.base_log_score() - candidate.base_log_score()).abs()
    };
    candidate.source_role == LexiconLayerRole::RecallOnly
        && base.source_role == LexiconLayerRole::Trusted
        && candidate_is_direct_dictionary_term(candidate)
        && candidate_is_direct_dictionary_term(base)
        && candidate.pinyin == base.pinyin
        && candidate_chars.len() >= 3
        && candidate_chars.len() == base_chars.len()
        && candidate_chars.first() == base_chars.first()
        && candidate_chars.last() == base_chars.last()
        && candidate_chars
            .iter()
            .zip(&base_chars)
            .filter(|(left, right)| left != right)
            .count()
            == 1
        && frequency_gap <= f64::from(HEAD_BOUNDARY_MAX_BASE_SCORE_GAP)
}

pub fn bytes_to_upper_hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02X}");
    }
    output
}

pub fn decoded_candidate_is_coherent(candidate: &Candidate) -> bool {
    let coverage = candidate.lexical_coverage;
    coverage.total_syllables > 0
        && coverage.covered_syllables * MIN_DECODED_LEXICAL_COVERAGE_DENOMINATOR
            >= coverage.total_syllables * MIN_DECODED_LEXICAL_COVERAGE_NUMERATOR
}

pub fn structural_choice_is_bounded(
    candidate: &Candidate,
    base: Option<&Candidate>,
) -> bool {
    base.is_none_or(|base| {
        candidate.stable_id == base.stable_id
            || candidate.lexical_coverage.total_syllables <= base.lexical_coverage.total_syllables
            || candidate.base_log_score() + f64::from(COMPOSITION_FTRL_MAX_BASE_LOG_SCORE_GAP)
                >= base.base_log_score()
    })
}

pub fn decoded_candidate_has_strong_lexical_coverage(candidate: &Candidate) -> bool {
    let coverage = candidate.lexical_coverage;
    coverage.total_syllables > 0
        && coverage.covered_syllables * MIN_ALTERNATE_BOUNDARY_COVERAGE_DENOMINATOR
            >= coverage.total_syllables * MIN_ALTERNATE_BOUNDARY_COVERAGE_NUMERATOR
}

pub fn decoded_candidate_has_boundary_evidence(candidate: &Candidate) -> bool {
    if decoded_candidate_has_repeated_progressive_frame(candidate) {
        return true;
    }
    let total_syllables = candidate.lexical_coverage.total_syllables;
    if total_syllables <= 4 {
        decoded_candidate_is_coherent(candidate)
    } else {
        decoded_candidate_has_strong_lexical_coverage(candidate)
    }
}

pub fn decoded_candidate_has_repeated_progressive_frame(candidate: &Candidate) -> bool {
    candidate.lexical_coverage.total_syllables == 4
        && candidate.terms.len() == 4
        && candidate.term_pinyin.len() == 4
        && candidate.terms[0] == candidate.terms[2]
        && candidate.terms[1] == "着"
        && candidate.terms[3] == "着"
        && candidate.term_pinyin[0] == candidate.term_pinyin[2]
        && candidate.term_pinyin[1] == "zhe"
        && candidate.term_pinyin[3] == "zhe"
}

pub fn decoded_candidate_has_grammatical_frame(candidate: &Candidate) -> bool {
    let Some(first) = candidate.terms.first().map(String::as_str) else {
        return false;
    };
    let Some(last) = candidate.terms.last().map(String::as_str) else {
        return false;
    };
    let coverage = candidate.lexical_coverage;
    (3..=6).contains(&coverage.total_syllables)
        && candidate.terms.len() >= 3
        && candidate.terms.len() == candidate.term_pinyin.len()
        && matches!(first, "不" | "没" | "未" | "别" | "莫" | "勿")
        && matches!(last, "了" | "过" | "着" | "吗" | "呢" | "吧" | "啊" | "呀")
        && candidate.term_pinyin[1..candidate.term_pinyin.len() - 1]
            .iter()
            .any(|reading| reading.split_ascii_whitespace().count() >= 2)
}

pub fn decoded_candidate_has_productive_suffix_frame(candidate: &Candidate) -> bool {
    if candidate.terms.len() < 2
        || candidate.terms.len() != candidate.term_pinyin.len()
        || candidate.lexical_coverage.total_syllables == 0
    {
        return false;
    }
    let Some(last) = candidate.terms.last().map(String::as_str) else {
        return false;
    };
    let before_particle = &candidate.term_pinyin[..candidate.term_pinyin.len() - 1];
    let Some(productive_head_index) = before_particle
        .iter()
        .position(|reading| reading.split_ascii_whitespace().count() >= 2)
    else {
        return false;
    };
    // A productive particle can close a lexical predicate and may follow bounded leading
    // single-syllable grammar material. It cannot turn an uncovered singleton after that lexical
    // head into a sentence frame (`word | loose character | particle`). Such a path must earn its
    // place through the ordinary composition model instead of bypassing it structurally.
    let leading_prefix_is_single_syllable = before_particle[..productive_head_index]
        .iter()
        .all(|reading| reading.split_ascii_whitespace().count() == 1);
    let lexical_body_is_contiguous = before_particle[productive_head_index..]
        .iter()
        .all(|reading| reading.split_ascii_whitespace().count() >= 2);
    let grammatical_allowance = productive_head_index.saturating_add(1);
    leading_prefix_is_single_syllable
        && lexical_body_is_contiguous
        && candidate
            .lexical_coverage
            .covered_syllables
            .saturating_add(grammatical_allowance)
            >= candidate.lexical_coverage.total_syllables
        && matches!(
            last,
            "的" | "地" | "得" | "是" | "了" | "着" | "过" | "吗" | "呢" | "吧" | "啊" | "呀"
        )
}

pub fn decoded_candidate_has_nonterminal_sentence_particle(candidate: &Candidate) -> bool {
    candidate.terms.len() >= 2
        && candidate.terms[..candidate.terms.len() - 1]
            .iter()
            .any(|term| matches!(term.as_str(), "吗" | "呢" | "吧" | "啊" | "呀" | "嘛"))
}

/// A loose homophone must not borrow coverage by folding a grammatical particle
/// into the remainder of a stronger intact word, including in the middle of a sentence.
pub fn decoded_candidate_folds_particle_after_splitting_word(
    candidate: &Candidate,
    reference: &Candidate,
) -> bool {
    if candidate.term == reference.term
        || candidate.pinyin != reference.pinyin
        || candidate.base_log_score() >= reference.base_log_score()
        || !decoded_candidate_is_coherent(reference)
        || candidate.terms.len() != reference.terms.len()
        || candidate.terms.len() != candidate.term_pinyin.len()
        || reference.terms.len() != reference.term_pinyin.len()
    {
        return false;
    }
    let Some(index) = candidate
        .terms
        .iter()
        .zip(&reference.terms)
        .position(|(left, right)| left != right)
    else {
        return false;
    };
    if index + 1 >= reference.terms.len()
        || candidate.terms[index + 2..] != reference.terms[index + 2..]
        || !matches!(reference.terms[index + 1].as_str(), "的" | "地" | "得")
        || candidate.terms[index].chars().count() != 1
    {
        return false;
    }
    let word = &reference.terms[index];
    let reading = reference.term_pinyin[index]
        .split_ascii_whitespace()
        .collect::<Vec<_>>();
    if reading.len() < 2
        || word.chars().count() != reading.len()
        || candidate.term_pinyin[index] != reading[0]
        || candidate.terms[index].chars().next() == word.chars().next()
    {
        return false;
    }
    candidate.terms[index + 1]
        == format!(
            "{}{}",
            word.chars().skip(1).collect::<String>(),
            reference.terms[index + 1]
        )
        && candidate.term_pinyin[index + 1]
            == format!(
                "{} {}",
                reading[1..].join(" "),
                reference.term_pinyin[index + 1]
            )
}

pub fn decoded_candidate_folds_terminal_particle_after_head_substitution(
    candidate: &Candidate,
    reference: &Candidate,
) -> bool {
    if !decoded_candidate_has_productive_suffix_frame(reference)
        || candidate.pinyin != reference.pinyin
        || candidate.term_pinyin == reference.term_pinyin
        || candidate.terms.len() != 2
        || candidate.terms.len() != candidate.term_pinyin.len()
        || reference.terms.len() < 3
        || reference.terms.len() != reference.term_pinyin.len()
    {
        return false;
    }
    let Some(candidate_head) = candidate.terms.first() else {
        return false;
    };
    let Some(reference_head) = reference.terms.first() else {
        return false;
    };
    let Some(candidate_tail) = candidate.terms.last() else {
        return false;
    };
    let Some(reference_particle) = reference.terms.last() else {
        return false;
    };
    candidate_head != reference_head
        && candidate_head.chars().count() == 1
        && reference_head.chars().count() == 1
        && candidate_tail != reference_particle
        && candidate.term_pinyin.first() == reference.term_pinyin.first()
        && candidate_tail.ends_with(reference_particle)
}

pub fn decoded_candidate_omits_terminal_particle_after_head_substitution(
    candidate: &Candidate,
    reference: &Candidate,
) -> bool {
    if !decoded_candidate_has_productive_suffix_frame(reference)
        || candidate.terms.len() + 1 != reference.terms.len()
        || candidate.terms.len() != candidate.term_pinyin.len()
        || reference.terms.len() != reference.term_pinyin.len()
        || candidate.terms.len() < 2
    {
        return false;
    }
    let Some(candidate_head) = candidate.terms.first() else {
        return false;
    };
    let Some(reference_head) = reference.terms.first() else {
        return false;
    };
    let Some(candidate_tail) = candidate.terms.last() else {
        return false;
    };
    let Some(reference_tail) = reference.terms.get(reference.terms.len() - 2) else {
        return false;
    };
    candidate_head != reference_head
        && candidate_tail == reference_tail
        && candidate.term_pinyin == reference.term_pinyin[..reference.term_pinyin.len() - 1]
}

pub fn decoded_candidate_has_better_full_input_complete_chain(
    candidate: &Candidate,
    candidates: &[Candidate],
    raw_pinyin: &str,
) -> bool {
    candidates.iter().any(|alternate| {
        alternate.stable_id != candidate.stable_id
            && candidate_reading_matches_raw_pinyin(alternate, raw_pinyin)
            && decoded_candidate_is_complete_multiword_chain(alternate)
            && lexical_coverage_is_strictly_better(alternate, candidate)
    })
}

pub fn decoded_candidate_is_lower_score_same_boundary_head_substitution(
    candidate: &Candidate,
    reference: &Candidate,
) -> bool {
    candidate.weight < reference.weight
        && decoded_candidate_has_productive_suffix_frame(reference)
        && candidate.term_pinyin == reference.term_pinyin
        && candidate.terms.len() == reference.terms.len()
        && candidate.terms.len() >= 2
        && candidate
            .terms
            .iter()
            .zip(&reference.terms)
            .enumerate()
            .filter(|(_, (candidate_term, reference_term))| candidate_term != reference_term)
            .all(|(index, _)| index == 0)
        && candidate.terms.first() != reference.terms.first()
}

pub fn decoded_candidate_is_less_fragmented_complete_chain(
    candidate: &Candidate,
    productive_particle: &Candidate,
) -> bool {
    let candidate_coverage = candidate.lexical_coverage;
    let productive_coverage = productive_particle.lexical_coverage;
    candidate.stable_id != productive_particle.stable_id
        && candidate.term != productive_particle.term
        && candidate.source_role == LexiconLayerRole::Trusted
        && productive_particle.source_role == LexiconLayerRole::Trusted
        && decoded_candidate_is_complete_multiword_chain(candidate)
        && decoded_candidate_has_productive_suffix_frame(productive_particle)
        // Bound the ambiguity to one intact syllable split into two. This covers `gua` versus
        // `gu a` without turning every shorter segmentation into a preferred interpretation.
        && candidate_coverage.total_syllables.saturating_add(1)
            == productive_coverage.total_syllables
        && productive_coverage.covered_syllables.saturating_add(1)
            == productive_coverage.total_syllables
        && candidate_coverage.covered_syllables == productive_coverage.covered_syllables
        && candidate.terms.first() == productive_particle.terms.first()
        && candidate.term_pinyin.first() == productive_particle.term_pinyin.first()
        && candidate
            .pinyin
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .eq(productive_particle
                .pinyin
                .bytes()
                .filter(|byte| !byte.is_ascii_whitespace()))
        && productive_particle.weight - candidate.weight
            <= MAX_PRODUCT_COMPLETE_PARTICLE_BOUNDARY_LOG_SCORE_GAP
}

pub fn decoded_candidate_can_challenge_direct_exact(candidate: &Candidate) -> bool {
    decoded_candidate_has_strong_lexical_coverage(candidate)
        || decoded_candidate_has_productive_suffix_frame(candidate)
        || decoded_candidate_has_grammatical_frame(candidate)
        || decoded_candidate_has_repeated_progressive_frame(candidate)
}

pub fn decoded_candidate_is_complete_multiword_chain(candidate: &Candidate) -> bool {
    let coverage = candidate.lexical_coverage;
    coverage.total_syllables >= 4
        && coverage.covered_syllables == coverage.total_syllables
        && candidate.terms.len() >= 2
        && candidate.terms.len() == candidate.term_pinyin.len()
        && candidate
            .term_pinyin
            .iter()
            .all(|reading| reading.split_ascii_whitespace().count() >= 2)
}

pub fn trusted_complete_composition_support_for_direct<'a>(
    direct: &Candidate,
    candidates: &'a [Candidate],
) -> Option<&'a Candidate> {
    candidate_is_direct_dictionary_term(direct).then_some(())?;
    candidates.iter().find(|candidate| {
        candidate.stable_id == direct.stable_id
            && !candidate_is_direct_dictionary_term(candidate)
            && candidate.source_role == LexiconLayerRole::Trusted
            && decoded_candidate_is_complete_multiword_chain(candidate)
    })
}

pub fn decoded_candidate_can_show_as_full_word_alternate(
    candidate: &Candidate,
    preferred: &Candidate,
    raw_pinyin: &str,
) -> bool {
    let same_boundary_single_substitution = candidate.term_pinyin == preferred.term_pinyin
        && candidate.terms.len() == preferred.terms.len()
        && candidate
            .terms
            .iter()
            .zip(&preferred.terms)
            .filter(|(candidate_term, preferred_term)| candidate_term != preferred_term)
            .count()
            < 2;
    candidate.stable_id != preferred.stable_id
        && candidate.term != preferred.term
        && !same_boundary_single_substitution
        && candidate_reading_matches_raw_pinyin(candidate, raw_pinyin)
        && decoded_candidate_is_complete_multiword_chain(candidate)
        && candidate.lexical_coverage.total_syllables == preferred.lexical_coverage.total_syllables
        && candidate.terms.len() <= preferred.terms.len()
        && candidate.lexical_coverage == preferred.lexical_coverage
        && !decoded_candidate_has_weaker_fragmented_syllable_path(candidate, preferred)
        && !decoded_candidate_has_nonterminal_sentence_particle(candidate)
        && preferred.weight - candidate.weight
            <= MAX_PRODUCT_DECODED_FULL_WORD_ALTERNATE_LOG_SCORE_GAP
}

pub fn decoded_candidate_can_show_as_exact_recall_tail(
    candidate: &Candidate,
    raw_pinyin: &str,
) -> bool {
    if candidate_is_direct_dictionary_term(candidate)
        || candidate.source_role != LexiconLayerRole::Trusted
        || !candidate_reading_matches_raw_pinyin(candidate, raw_pinyin)
        || candidate.lexical_coverage.total_syllables != 2
        || candidate.terms.len() != 2
        || candidate.term_pinyin.len() != 2
        || candidate.term.chars().count() != 2
    {
        return false;
    }
    candidate
        .terms
        .iter()
        .zip(&candidate.term_pinyin)
        .all(|(term, reading)| {
            term.chars().count() == 1 && reading.split_ascii_whitespace().count() == 1
        })
}

pub fn decoded_candidate_can_show_as_same_boundary_final_single_tail_alternate(
    candidate: &Candidate,
    preferred: &Candidate,
) -> bool {
    if candidate.stable_id == preferred.stable_id
        || candidate.term == preferred.term
        || candidate.source_role != LexiconLayerRole::Trusted
        || candidate.pinyin != preferred.pinyin
        || candidate.term_pinyin != preferred.term_pinyin
        || candidate.terms.len() != 2
        || preferred.terms.len() != 2
        || decoded_candidate_has_productive_suffix_frame(preferred)
        || decoded_candidate_has_grammatical_frame(preferred)
        || candidate.terms.first() != preferred.terms.first()
        || candidate.lexical_coverage != preferred.lexical_coverage
        || preferred.weight - candidate.weight
            > MAX_PRODUCT_SAME_BOUNDARY_FINAL_SINGLE_ALTERNATE_LOG_SCORE_GAP
    {
        return false;
    }
    let head_syllables = candidate.term_pinyin[0].split_ascii_whitespace().count();
    let candidate_tail_is_single = candidate
        .terms
        .last()
        .is_some_and(|term| term.chars().count() == 1);
    let preferred_tail_is_single = preferred
        .terms
        .last()
        .is_some_and(|term| term.chars().count() == 1);
    let tail_reading_is_single = candidate.term_pinyin[1].split_ascii_whitespace().count() == 1;
    head_syllables >= 2
        && candidate_tail_is_single
        && preferred_tail_is_single
        && tail_reading_is_single
}

pub fn decoded_candidate_overrides_high_coverage_anchor_with_lower_score(
    candidate: &Candidate,
    preferred: &Candidate,
) -> bool {
    let preferred_coverage = preferred.lexical_coverage;
    candidate.weight < preferred.weight
        && preferred_coverage.total_syllables >= 5
        && preferred_coverage.covered_syllables.saturating_add(1)
            >= preferred_coverage.total_syllables
        && decoded_candidate_is_complete_multiword_chain(candidate)
        && lexical_coverage_is_strictly_better(candidate, preferred)
}

pub fn same_candidate_path(left: &Candidate, right: &Candidate) -> bool {
    left.term == right.term && left.pinyin == right.pinyin && left.term_pinyin == right.term_pinyin
}

pub fn contextual_full_candidate_pool(
    candidates: &[Candidate],
    raw_pinyin: &str,
    limit: usize,
) -> Vec<Candidate> {
    let mut output = Vec::<Candidate>::with_capacity(limit.min(candidates.len()));
    for candidate in candidates {
        if output.len() == limit {
            break;
        }
        let coverage = candidate.lexical_coverage;
        let has_contextual_structure = coverage.covered_syllables == coverage.total_syllables
            || decoded_candidate_has_repeated_progressive_frame(candidate)
            || (decoded_candidate_has_productive_suffix_frame(candidate)
                && decoded_candidate_has_strong_lexical_coverage(candidate));
        if candidate.source_role != LexiconLayerRole::Trusted
            || coverage.total_syllables < 2
            || !has_contextual_structure
            || !candidate_reading_matches_raw_pinyin(candidate, raw_pinyin)
            || candidate.terms.len() != candidate.term_pinyin.len()
            || output.iter().any(|current| {
                current.stable_id == candidate.stable_id || current.term == candidate.term
            })
        {
            continue;
        }
        output.push(candidate.clone());
    }
    output
}

pub fn trace_candidate_stage(stage: &str, raw_pinyin: &str, candidates: &[Candidate]) {
    if std::env::var_os("CNIME_TRACE_BOUNDARIES").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    for (rank, candidate) in candidates.iter().take(32).enumerate() {
        println!(
            "trace=boundaries stage={stage} raw={raw_pinyin} rank={} candidate={} terms={} readings={} base_score={:.6} coverage={}/{} score_kind={:?} base_log_score={:.6}",
            rank + 1,
            candidate.term,
            candidate.terms.join("|"),
            candidate.term_pinyin.join("|"),
            candidate.weight,
            candidate.lexical_coverage.covered_syllables,
            candidate.lexical_coverage.total_syllables,
            candidate.score_kind,
            candidate.base_log_score(),
        );
    }
}

pub fn candidate_is_direct_dictionary_term(candidate: &Candidate) -> bool {
    candidate.terms.len() == 1
        && candidate.term_pinyin.len() == 1
        && candidate.terms[0] == candidate.term
        && candidate.term_pinyin[0] == candidate.pinyin
}

pub fn candidate_reading_matches_raw_pinyin(
    candidate: &Candidate,
    raw_pinyin: &str,
) -> bool {
    ime_lexicon::pinyin_matches_raw_input(&candidate.pinyin, raw_pinyin)
}

pub fn candidate_has_product_homepage_confidence(
    candidate: &Candidate,
    strongest_exact_weight: f32,
    is_current_winner: bool,
) -> bool {
    is_current_winner
        || (candidate.source_role == LexiconLayerRole::Trusted
            && candidate.weight >= MIN_PRODUCT_HOMEPAGE_WHOLE_WEIGHT
            && candidate.weight
                >= strongest_exact_weight * MIN_PRODUCT_HOMEPAGE_WHOLE_RELATIVE_WEIGHT)
}

pub fn candidate_has_bounded_exact_tail_confidence(
    candidate: &Candidate,
    strongest_recall_only_weight: f32,
) -> bool {
    candidate.weight >= MIN_PRODUCT_HOMEPAGE_RECALL_ONLY_WEIGHT
        && (candidate.source_role == LexiconLayerRole::Trusted
            || candidate.weight
                >= strongest_recall_only_weight * MIN_PRODUCT_HOMEPAGE_RECALL_ONLY_RELATIVE_WEIGHT)
}

pub fn push_unique_whole_candidate(
    output: &mut Vec<Candidate>,
    candidate: Candidate,
    limit: usize,
) {
    if output.len() == limit
        || output.iter().any(|current| {
            current.stable_id == candidate.stable_id || current.term == candidate.term
        })
    {
        return;
    }
    output.push(candidate);
}

pub fn lexical_coverage_is_strictly_better(
    candidate: &Candidate,
    reference: &Candidate,
) -> bool {
    let candidate_coverage = candidate.lexical_coverage;
    let reference_coverage = reference.lexical_coverage;
    candidate_coverage.total_syllables > 0
        && reference_coverage.total_syllables > 0
        && candidate_coverage.covered_syllables * reference_coverage.total_syllables
            > reference_coverage.covered_syllables * candidate_coverage.total_syllables
}

pub fn lexical_coverage_is_not_worse(candidate: &Candidate, reference: &Candidate) -> bool {
    let candidate_coverage = candidate.lexical_coverage;
    let reference_coverage = reference.lexical_coverage;
    candidate_coverage.total_syllables > 0
        && reference_coverage.total_syllables > 0
        && candidate_coverage.covered_syllables * reference_coverage.total_syllables
            >= reference_coverage.covered_syllables * candidate_coverage.total_syllables
}

pub fn decoded_candidate_has_weaker_fragmented_syllable_path(
    candidate: &Candidate,
    reference: &Candidate,
) -> bool {
    let candidate_coverage = candidate.lexical_coverage;
    let reference_coverage = reference.lexical_coverage;
    candidate_coverage.total_syllables > reference_coverage.total_syllables
        && candidate
            .pinyin
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .eq(reference
                .pinyin
                .bytes()
                .filter(|byte| !byte.is_ascii_whitespace()))
        && !lexical_coverage_is_not_worse(candidate, reference)
}

pub fn semantic_leading_character(
    lexicon: &Lexicon,
    raw_pinyin: &str,
    whole: &Candidate,
) -> io::Result<Option<ProductDecodeCandidate>> {
    let Some(first_syllable) = whole.pinyin.split_ascii_whitespace().next() else {
        return Ok(None);
    };
    if !ime_lexicon::pinyin_is_raw_prefix(first_syllable, raw_pinyin) {
        return Ok(None);
    }
    let Some(first_character) = whole.term.chars().next() else {
        return Ok(None);
    };
    let expected = first_character.to_string();
    Ok(lexicon
        .query(first_syllable, MAX_PRODUCT_SEMANTIC_SINGLE_LOOKUP)?
        .into_iter()
        .find(|candidate| candidate.term == expected)
        .map(|candidate| ProductDecodeCandidate {
            candidate,
            consumed_input_bytes: ime_lexicon::raw_consumed_bytes_for_letters(
                raw_pinyin,
                first_syllable.len(),
            ),
            subtitle: None,
        }))
}

#[cfg(any(test, feature = "test-fixtures"))]
pub fn product_decode_candidates(
    lexicon: &Lexicon,
    raw_pinyin: &str,
    resolution: &CandidateResolution,
    limit: usize,
) -> io::Result<Vec<ProductDecodeCandidate>> {
    product_decode_candidates_with_semantic_winner(lexicon, raw_pinyin, resolution, limit, None, None)
}

pub fn product_decode_candidates_with_semantic_winner(
    lexicon: &Lexicon,
    raw_pinyin: &str,
    resolution: &CandidateResolution,
    limit: usize,
    semantic_winner: Option<u64>,
    protected_decoder_winner: Option<u64>,
) -> io::Result<Vec<ProductDecodeCandidate>> {
    if let Some((reading, removed_at, canonical)) =
        repeated_key_product_projection(raw_pinyin, resolution)
    {
        let mut candidates = product_decode_candidates_with_semantic_winner(
            lexicon,
            &reading,
            &canonical,
            limit,
            semantic_winner,
            protected_decoder_winner,
        )?;
        let mut alternate_ids = Vec::new();
        append_same_frame_middle_words(
            lexicon,
            &canonical,
            limit,
            &mut candidates,
            &mut alternate_ids,
        )?;
        append_supported_interior_homophones(
            lexicon,
            &reading,
            &canonical,
            limit,
            &mut candidates,
        )?;
        organize_decoded_product_homepage(&mut candidates, reading.len(), &alternate_ids);
        restore_repeated_key_consumption(&mut candidates, removed_at);
        return Ok(candidates);
    }
    let mut output = Vec::<ProductDecodeCandidate>::with_capacity(limit);
    let mut whole = Vec::<Candidate>::new();
    let mut deferred_whole = Vec::<Candidate>::new();
    let mut homepage_gate_active = false;
    let is_full_input = resolution.consumed_input_bytes == raw_pinyin.len();
    let is_abbreviation_input = is_abbreviation_input(raw_pinyin, resolution);

    if resolution.kind == CandidateResolutionKind::Exact
        && resolution.correction_count == 0
        && is_full_input
    {
        let single_syllable = resolution
            .candidates
            .first()
            .is_some_and(|candidate| candidate.pinyin.split_ascii_whitespace().count() == 1);
        let homepage_direct_limit = if single_syllable {
            MAX_PRODUCT_SINGLE_SYLLABLE_CANDIDATES
        } else {
            MAX_PRODUCT_WHOLE_CANDIDATES
        };
        let homepage_direct_limit = homepage_direct_limit.min(limit);
        let recall_limit = if single_syllable {
            homepage_direct_limit
        } else {
            limit
        };

        // Keep the decoder's semantic/context order among exact-reading candidates, including a
        // coherent composed winner, then refill any exact homophones that the bounded correction
        // competition displaced. A direct whole-word hit must not erase a better composition such
        // as `方向|的` or `分支|是` merely because imported frequency scales differ.
        // This makes valid input such as `hai` show `还/海/孩/...` ahead of `好(hao)` without
        // hard-coding either the syllable or a character.
        let exact_homophones = lexicon.query(raw_pinyin, recall_limit)?;
        let strongest_direct_dictionary_weight = resolution
            .candidates
            .iter()
            .filter(|candidate| {
                candidate_is_direct_dictionary_term(candidate)
                    && candidate_reading_matches_raw_pinyin(candidate, raw_pinyin)
            })
            .chain(exact_homophones.iter())
            .map(|candidate| candidate.weight)
            .fold(0.0_f32, f32::max);
        let strongest_recall_only_weight = resolution
            .candidates
            .iter()
            .chain(exact_homophones.iter())
            .filter(|candidate| {
                candidate_is_direct_dictionary_term(candidate)
                    && candidate_reading_matches_raw_pinyin(candidate, raw_pinyin)
                    && candidate.source_role == LexiconLayerRole::RecallOnly
            })
            .map(|candidate| candidate.weight)
            .fold(0.0_f32, f32::max);
        // `resolve` starts with exact lookup candidates on the raw dictionary-weight scale, then
        // appends decoder paths on a log-score scale. Never compare those numbers directly. The
        // caller carries the decoder-scale winner separately; a direct whole may keep that win only
        // after passing the same bounded confidence gate used for exact homepage recall.
        // docs/149: a long trusted entry that wins the decoder's own scale keeps the win (rule B4,
        // `DECODER_ENTRY_SYLLABLES`), since a long entry's weight is mostly a placeholder. The
        // experiment `CNIME_TEST_ENTRY_IDENTITY` (not adopted) also keeps a decoder-winning trusted
        // entry's own representation when a same-text composed path stands in for it.
        let decoder_entry_syllables =
            DECODER_ENTRY_SYLLABLES.load(std::sync::atomic::Ordering::Relaxed);
        let decoder_entry_keeps_win = |candidate: &Candidate| {
            decoder_entry_syllables > 0
                && candidate.source_role == LexiconLayerRole::Trusted
                && candidate_is_direct_dictionary_term(candidate)
                && candidate.pinyin.split_ascii_whitespace().count() >= decoder_entry_syllables
        };
        let entry_identity = ENTRY_IDENTITY.load(std::sync::atomic::Ordering::Relaxed);
        let protected_exact_decoder_candidate = protected_decoder_winner.and_then(|stable_id| {
            exact_homophones
                .iter()
                .find(|candidate| candidate.stable_id == stable_id)
                .filter(|candidate| {
                    candidate_has_product_homepage_confidence(
                        candidate,
                        strongest_direct_dictionary_weight,
                        false,
                    ) || candidate_has_bounded_exact_tail_confidence(
                        candidate,
                        strongest_recall_only_weight,
                    ) || decoder_entry_keeps_win(candidate)
                })
                .cloned()
                .or_else(|| {
                    let composed = resolution.candidates.iter().find(|candidate| {
                        candidate.stable_id == stable_id
                            && !candidate_is_direct_dictionary_term(candidate)
                            && candidate.source_role == LexiconLayerRole::Trusted
                            && decoded_candidate_can_challenge_direct_exact(candidate)
                    })?;
                    if entry_identity
                        && let Some(entry) = exact_homophones.iter().find(|candidate| {
                            candidate.stable_id == stable_id
                                && candidate.source_role == LexiconLayerRole::Trusted
                                && candidate_is_direct_dictionary_term(candidate)
                        })
                    {
                        return Some(entry.clone());
                    }
                    Some(composed.clone())
                })
        });
        let fallback_composed_decoder_winner = (strongest_direct_dictionary_weight
            < MIN_PRODUCT_HOMEPAGE_WHOLE_WEIGHT)
            .then(|| {
                resolution
                    .candidates
                    .iter()
                    .filter(|candidate| {
                        !candidate_is_direct_dictionary_term(candidate)
                            && candidate.source_role == LexiconLayerRole::Trusted
                            && candidate_reading_matches_raw_pinyin(candidate, raw_pinyin)
                            && decoded_candidate_can_challenge_direct_exact(candidate)
                    })
                    .max_by(|left, right| {
                        left.weight
                            .total_cmp(&right.weight)
                            .then_with(|| right.stable_id.cmp(&left.stable_id))
                    })
                    .map(|candidate| candidate.stable_id)
            })
            .flatten();
        let fallback_composed_candidate = fallback_composed_decoder_winner.and_then(|stable_id| {
            resolution
                .candidates
                .iter()
                .find(|candidate| candidate.stable_id == stable_id)
        });
        // A weak recall-only whole may normally yield to a trusted productive suffix. If that
        // exact surface also has an independently decoded, fully covered trusted word chain,
        // retain the chain instead: it preserves the useful internal boundaries and prevents a
        // partially covered `word | particle` homophone from winning on structure alone.
        let protected_exact_decoder_candidate =
            protected_exact_decoder_candidate.map(|candidate| {
                let fallback_would_preempt = candidate.source_role == LexiconLayerRole::RecallOnly
                    && fallback_composed_candidate.is_some_and(|fallback| {
                        decoded_candidate_has_productive_suffix_frame(fallback)
                            || decoded_candidate_has_grammatical_frame(fallback)
                    });
                if fallback_would_preempt
                    && let Some(support) = trusted_complete_composition_support_for_direct(
                        &candidate,
                        &resolution.candidates,
                    )
                {
                    let mut support = support.clone();
                    support.retain_stronger_score(&candidate);
                    support
                } else {
                    candidate
                }
            });
        // A recall-only exact fragment below the homepage confidence floor must not preempt a
        // trusted productive grammatical composition. Other recall-only wholes keep their
        // decoder order because a fully lexical alternate alone is not evidence that the direct
        // term is merely a corpus fragment.
        let fallback_preempts_protected =
            protected_exact_decoder_candidate
                .as_ref()
                .is_none_or(|candidate| {
                    candidate.source_role == LexiconLayerRole::RecallOnly
                        && fallback_composed_candidate.is_some_and(|fallback| {
                            decoded_candidate_has_productive_suffix_frame(fallback)
                                || decoded_candidate_has_grammatical_frame(fallback)
                        })
                });
        let protected_exact_decoder_id = protected_exact_decoder_candidate
            .as_ref()
            .map(|candidate| candidate.stable_id);
        let decoder_winner = if fallback_preempts_protected {
            fallback_composed_decoder_winner.or(protected_exact_decoder_id)
        } else {
            protected_exact_decoder_id.or(fallback_composed_decoder_winner)
        };
        let mut direct = Vec::<Candidate>::with_capacity(recall_limit);
        if fallback_preempts_protected {
            if let Some(candidate) = fallback_composed_candidate {
                push_unique_whole_candidate(&mut direct, candidate.clone(), recall_limit);
            }
            if let Some(candidate) = protected_exact_decoder_candidate.as_ref() {
                push_unique_whole_candidate(&mut direct, candidate.clone(), recall_limit);
            }
        } else {
            if let Some(candidate) = protected_exact_decoder_candidate.as_ref() {
                push_unique_whole_candidate(&mut direct, candidate.clone(), recall_limit);
            }
            if let Some(candidate) = fallback_composed_candidate {
                push_unique_whole_candidate(&mut direct, candidate.clone(), recall_limit);
            }
        }
        for candidate in &resolution.candidates {
            if !candidate_reading_matches_raw_pinyin(candidate, raw_pinyin) {
                continue;
            }
            if candidate_is_direct_dictionary_term(candidate)
                || decoder_winner == Some(candidate.stable_id)
            {
                push_unique_whole_candidate(&mut direct, candidate.clone(), recall_limit);
            } else if let Some(exact) = exact_homophones
                .iter()
                .find(|exact| exact.stable_id == candidate.stable_id)
            {
                // A same-surface composed representation may be gated by a strong direct whole.
                // Restore that direct candidate at the decoder's original position instead of
                // waiting for the later homophone refill and losing semantic order.
                push_unique_whole_candidate(&mut direct, exact.clone(), recall_limit);
            }
        }
        for candidate in &exact_homophones {
            push_unique_whole_candidate(&mut direct, candidate.clone(), recall_limit);
        }
        for candidate in resolution.candidates.iter().filter(|candidate| {
            candidate_is_direct_dictionary_term(candidate)
                && !candidate_reading_matches_raw_pinyin(candidate, raw_pinyin)
        }) {
            push_unique_whole_candidate(&mut direct, candidate.clone(), recall_limit);
        }

        if single_syllable {
            whole = direct;
        } else {
            let mut decoder_winner = decoder_winner.or_else(|| {
                resolution
                    .candidates
                    .first()
                    .map(|candidate| candidate.stable_id)
            });
            // Uncalibrated external `RecallOnly` whole entries must not preempt a same-reading
            // `Trusted` whole entry solely due to raw cross-layer weight inversion. Inspect
            // `exact_homophones` so exact entries whose `terms` were enriched by ephemeral
            // combinations (e.g. `床|前明月光`, `暗藏|杀机`) still retain their true dictionary
            // role and weight. Preserve explicit caller/contextual promotions where a lower-weight
            // `RecallOnly` candidate was deliberately placed ahead of a higher-weight `Trusted` one.
            let exact_entry_for = |cand: &Candidate| -> Option<&Candidate> {
                exact_homophones.iter().find(|exact| {
                    exact.stable_id == cand.stable_id
                        && candidate_reading_matches_raw_pinyin(exact, raw_pinyin)
                })
            };
            if let Some(first_exact) = direct.first().and_then(exact_entry_for)
                && first_exact.source_role == LexiconLayerRole::RecallOnly
            {
                let first_weight = first_exact.weight;
                let syllables = first_exact.pinyin.split_ascii_whitespace().count();
                let caller_promoted_over_stronger_trusted = direct.iter().skip(1).any(|cand| {
                    exact_entry_for(cand).is_some_and(|exact| {
                        exact.source_role == LexiconLayerRole::Trusted
                            && exact.weight > first_weight
                    })
                });
                let has_liftable_trusted = !caller_promoted_over_stronger_trusted
                    && direct.iter().skip(1).any(|cand| {
                        exact_entry_for(cand).is_some_and(|exact| {
                            exact.source_role == LexiconLayerRole::Trusted
                                && exact.weight <= first_weight
                                && (exact.weight > 200.0 || syllables >= 4)
                        })
                    });
                if has_liftable_trusted {
                    let leading_ro_count = direct
                        .iter()
                        .take_while(|cand| {
                            exact_entry_for(cand).is_some_and(|exact| {
                                exact.source_role == LexiconLayerRole::RecallOnly
                            })
                        })
                        .count();
                    let mut lifted_trusted = Vec::new();
                    let mut remaining = Vec::with_capacity(direct.len());
                    for (idx, cand) in direct.into_iter().enumerate() {
                        if idx >= leading_ro_count
                            && let Some(exact) = exact_entry_for(&cand)
                            && exact.source_role == LexiconLayerRole::Trusted
                            && exact.weight <= first_weight
                            && (exact.weight > 200.0 || syllables >= 4)
                        {
                            // Restore the direct exact entry if ephemeral decomposition reduced
                            // lexical coverage (e.g. partial 4/5 split vs 5/5 exact whole) or
                            // downgraded `source_role` via a `RecallOnly` sub-term.
                            if !candidate_is_direct_dictionary_term(&cand)
                                && (cand.source_role != LexiconLayerRole::Trusted
                                    || cand.lexical_coverage.covered_syllables
                                        < exact.lexical_coverage.covered_syllables)
                            {
                                lifted_trusted.push(exact.clone());
                            } else {
                                lifted_trusted.push(cand);
                            }
                        } else {
                            remaining.push(cand);
                        }
                    }
                    // Order lifted Trusted exact entries by descending dictionary weight so the
                    // strongest Trusted entry leads regardless of composed fallback insertion order.
                    lifted_trusted.sort_by(|a, b| {
                        let wa = exact_entry_for(a).map_or(a.weight, |e| e.weight);
                        let wb = exact_entry_for(b).map_or(b.weight, |e| e.weight);
                        wb.total_cmp(&wa)
                            .then_with(|| a.stable_id.cmp(&b.stable_id))
                    });
                    let lifted_winner_id = lifted_trusted.first().map(|cand| cand.stable_id);
                    lifted_trusted.extend(remaining);
                    direct = lifted_trusted;
                    if let Some(winner_id) = lifted_winner_id {
                        decoder_winner = Some(winner_id);
                    }
                }
            }
            let strongest_exact_weight = direct
                .iter()
                .filter(|candidate| {
                    candidate_is_direct_dictionary_term(candidate)
                        && candidate_reading_matches_raw_pinyin(candidate, raw_pinyin)
                })
                .map(|candidate| candidate.weight)
                .fold(0.0_f32, f32::max);
            let mut trusted_direct_rank = 0_usize;
            let mut qualified_exact_tail_count = 0_usize;
            let trusted_base = direct.iter().find_map(|candidate| {
                if decoder_winner != Some(candidate.stable_id) {
                    return None;
                }
                if candidate_is_direct_dictionary_term(candidate)
                    && candidate.source_role == LexiconLayerRole::Trusted
                {
                    return Some(candidate.clone());
                }
                exact_entry_for(candidate)
                    .filter(|exact| exact.source_role == LexiconLayerRole::Trusted)
                    .cloned()
            });
            for candidate in direct {
                let is_direct = candidate_is_direct_dictionary_term(&candidate);
                let is_trusted_exact = exact_entry_for(&candidate)
                    .is_some_and(|exact| exact.source_role == LexiconLayerRole::Trusted);
                let is_decoder_composed_winner = !is_direct
                    && (decoder_winner == Some(candidate.stable_id)
                        || fallback_composed_decoder_winner == Some(candidate.stable_id))
                    && candidate.source_role == LexiconLayerRole::Trusted
                    && (decoded_candidate_has_boundary_evidence(&candidate)
                        || decoded_candidate_has_productive_suffix_frame(&candidate));
                let is_trusted_direct = ((is_direct
                    && candidate.source_role == LexiconLayerRole::Trusted)
                    || is_trusted_exact)
                    && trusted_direct_rank < MIN_PRODUCT_TRUSTED_EXACT_WHOLES;
                let is_current_winner = decoder_winner == Some(candidate.stable_id);
                if (is_direct && candidate.source_role == LexiconLayerRole::Trusted)
                    || is_trusted_exact
                {
                    trusted_direct_rank += 1;
                }
                let has_homepage_confidence = is_direct
                    && candidate_has_product_homepage_confidence(
                        &candidate,
                        strongest_exact_weight,
                        is_current_winner,
                    );
                let uses_qualified_exact_tail_slot = is_direct
                    && !is_current_winner
                    && !is_trusted_direct
                    && !has_homepage_confidence
                    && (candidate_has_bounded_exact_tail_confidence(
                        &candidate,
                        strongest_recall_only_weight,
                    ) || trusted_base
                        .as_ref()
                        .is_some_and(|base| nearby_trusted_middle_homophone(&candidate, base)));
                if candidate_reading_matches_raw_pinyin(&candidate, raw_pinyin)
                    && (is_decoder_composed_winner
                        || is_trusted_direct
                        || has_homepage_confidence
                        || (uses_qualified_exact_tail_slot
                            && qualified_exact_tail_count
                                < MAX_PRODUCT_QUALIFIED_EXACT_TAIL_WHOLES))
                {
                    if uses_qualified_exact_tail_slot {
                        qualified_exact_tail_count += 1;
                    }
                    whole.push(candidate);
                } else {
                    deferred_whole.push(candidate);
                }
            }
            for candidate in resolution.candidates.iter().filter(|candidate| {
                decoded_candidate_can_show_as_exact_recall_tail(candidate, raw_pinyin)
            }) {
                if whole.iter().chain(&deferred_whole).any(|current| {
                    current.stable_id == candidate.stable_id || current.term == candidate.term
                }) {
                    continue;
                }
                push_unique_whole_candidate(&mut deferred_whole, candidate.clone(), limit);
            }
            homepage_gate_active = !deferred_whole.is_empty();
        }
    } else if resolution.kind == CandidateResolutionKind::Exact {
        whole.extend(
            resolution
                .candidates
                .iter()
                .take(MAX_PRODUCT_CORRECTED_CANDIDATES)
                .cloned(),
        );
    } else if resolution.kind == CandidateResolutionKind::Completion || is_abbreviation_input {
        let cap = if ime_types::is_single_consonant_initial_query(raw_pinyin) {
            MAX_PRODUCT_SINGLE_SYLLABLE_CANDIDATES.min(limit)
        } else {
            MAX_PRODUCT_WHOLE_CANDIDATES
        };
        whole.extend(resolution.candidates.iter().take(cap).cloned());
    } else {
        let protected_decoder_candidate = protected_decoder_winner.and_then(|stable_id| {
            resolution
                .candidates
                .iter()
                .find(|candidate| candidate.stable_id == stable_id)
        });
        let semantic_preferred_candidate = semantic_winner
            .and_then(|stable_id| {
                resolution
                    .candidates
                    .iter()
                    .find(|candidate| candidate.stable_id == stable_id)
            })
            .filter(|candidate| {
                protected_decoder_candidate.is_none_or(|decoder| {
                    !decoded_candidate_is_lower_score_same_boundary_head_substitution(
                        candidate, decoder,
                    )
                })
            });
        let preferred_candidate = semantic_preferred_candidate
            .or_else(|| {
                protected_decoder_candidate.filter(|decoder| {
                    decoded_candidate_has_productive_suffix_frame(decoder)
                        && !decoded_candidate_has_better_full_input_complete_chain(
                            decoder,
                            &resolution.candidates,
                            raw_pinyin,
                        )
                        && resolution.candidates.iter().any(|candidate| {
                            candidate.stable_id != decoder.stable_id
                                && decoded_candidate_is_lower_score_same_boundary_head_substitution(
                                    candidate, decoder,
                                )
                        })
                })
            })
            .or_else(|| {
                resolution
                    .candidates
                    .first()
                    .filter(|candidate| decoded_candidate_has_grammatical_frame(candidate))
            })
            .or_else(|| {
                resolution
                    .candidates
                    .iter()
                    .find(|candidate| decoded_candidate_has_repeated_progressive_frame(candidate))
            })
            .or_else(|| {
                resolution.candidates.iter().find(|candidate| {
                    decoded_candidate_has_productive_suffix_frame(candidate)
                        && structural_choice_is_bounded(candidate, protected_decoder_candidate)
                        && protected_decoder_candidate.is_none_or(|decoder| {
                            !decoded_candidate_is_lower_score_same_boundary_head_substitution(
                                candidate, decoder,
                            )
                        })
                        && !decoded_candidate_has_better_full_input_complete_chain(
                            candidate,
                            &resolution.candidates,
                            raw_pinyin,
                        )
                })
            })
            .or_else(|| {
                resolution.candidates.iter().find(|candidate| {
                    decoded_candidate_is_coherent(candidate)
                        && structural_choice_is_bounded(candidate, protected_decoder_candidate)
                })
            })
            .or(protected_decoder_candidate);
        if let Some(preferred) = preferred_candidate {
            let preferred_has_grammatical_frame =
                decoded_candidate_has_grammatical_frame(preferred);
            whole.push(preferred.clone());
            if is_full_input && resolution.correction_count == 0 {
                for candidate in resolution
                    .candidates
                    .iter()
                    .filter(|candidate| decoded_candidate_has_repeated_progressive_frame(candidate))
                {
                    push_unique_whole_candidate(
                        &mut whole,
                        candidate.clone(),
                        MAX_PRODUCT_WHOLE_CANDIDATES,
                    );
                }
            }
            // A split terminal-particle reading and an intact fully lexical reading are both
            // legitimate interpretations of the same continuous pinyin. Keep the alternate
            // complete candidate ahead of prefix/single-character fallbacks regardless of which
            // boundary family won the contextual comparison.
            if is_full_input
                && resolution.correction_count == 0
                && let Some(alternate) = resolution.candidates.iter().find(|candidate| {
                    decoded_candidate_is_less_fragmented_complete_chain(candidate, preferred)
                        || decoded_candidate_is_less_fragmented_complete_chain(preferred, candidate)
                })
            {
                whole.push(alternate.clone());
            }
            if is_full_input
                && resolution.correction_count == 0
                && !decoded_candidate_has_grammatical_frame(preferred)
                && !decoded_candidate_has_productive_suffix_frame(preferred)
            {
                for candidate in &resolution.candidates {
                    if whole.len() >= MAX_PRODUCT_DECODED_FULL_WORD_ALTERNATES {
                        break;
                    }
                    if decoded_candidate_can_show_as_full_word_alternate(
                        candidate, preferred, raw_pinyin,
                    ) {
                        push_unique_whole_candidate(
                            &mut whole,
                            candidate.clone(),
                            MAX_PRODUCT_DECODED_FULL_WORD_ALTERNATES,
                        );
                    }
                }
            }
            // Semantic reranking may legitimately promote another word-boundary family, but it
            // must never erase the decoder's original coherent Top-1. Keep that base candidate on
            // the first page as a bounded fallback so a model mistake changes order, not recall.
            if is_full_input
                && resolution.correction_count == 0
                && let Some(stable_id) = protected_decoder_winner
                && stable_id != preferred.stable_id
                && let Some(candidate) = resolution.candidates.iter().find(|candidate| {
                    candidate.stable_id == stable_id
                        && decoded_candidate_is_coherent(candidate)
                        && lexical_coverage_is_not_worse(candidate, preferred)
                        && candidate.weight - preferred.weight
                            > COMPOSITION_FTRL_MAX_BASE_LOG_SCORE_GAP
                        && candidate_reading_matches_raw_pinyin(candidate, raw_pinyin)
                })
            {
                whole.push(candidate.clone());
            }
            if is_full_input && resolution.correction_count == 0 {
                let mut same_boundary_tail_alternates = 0_usize;
                for candidate in &resolution.candidates {
                    if same_boundary_tail_alternates
                        == MAX_PRODUCT_SAME_BOUNDARY_FINAL_SINGLE_ALTERNATES
                    {
                        break;
                    }
                    if decoded_candidate_can_show_as_same_boundary_final_single_tail_alternate(
                        candidate, preferred,
                    ) {
                        push_unique_whole_candidate(
                            &mut whole,
                            candidate.clone(),
                            MAX_PRODUCT_WHOLE_CANDIDATES,
                        );
                        same_boundary_tail_alternates += 1;
                    }
                }
            }
            // Boundary ambiguity is a decoder property, not a raw-string-length property. Short
            // three-syllable input such as `qing xi shuo` must be able to compare
            // `清晰|说` with `请|细说`. Require trusted lexical coverage and a calibrated base-score
            // margin instead of requiring identical single-syllable positions.
            let mut alternate_boundaries = Vec::<&[String]>::new();
            for candidate in &resolution.candidates {
                if candidate.stable_id == preferred.stable_id
                    || candidate.term_pinyin == preferred.term_pinyin
                    || !decoded_candidate_has_boundary_evidence(candidate)
                    || (preferred_has_grammatical_frame
                        && !decoded_candidate_has_grammatical_frame(candidate))
                    // Equal-coverage boundary families already competed in semantic reranking.
                    // Expose only their winner; a second family is useful to the UI only when it
                    // adds strictly stronger lexical coverage.
                    || !lexical_coverage_is_strictly_better(candidate, preferred)
                    || decoded_candidate_overrides_high_coverage_anchor_with_lower_score(
                        candidate, preferred,
                    )
                    || preferred.weight - candidate.weight
                        > MAX_PRODUCT_ALTERNATE_BOUNDARY_LOG_SCORE_GAP
                    || decoded_candidate_folds_terminal_particle_after_head_substitution(
                        candidate, preferred,
                    )
                    || decoded_candidate_folds_particle_after_splitting_word(candidate, preferred)
                    || decoded_candidate_omits_terminal_particle_after_head_substitution(
                        candidate, preferred,
                    )
                    || alternate_boundaries.contains(&candidate.term_pinyin.as_slice())
                {
                    continue;
                }
                alternate_boundaries.push(candidate.term_pinyin.as_slice());
                whole.push(candidate.clone());
                if alternate_boundaries.len() == MAX_PRODUCT_ALTERNATE_BOUNDARY_FAMILIES {
                    break;
                }
            }
        }
        if let Some(preferred) = preferred_candidate
            && preferred.lexical_coverage.covered_syllables
                < preferred.lexical_coverage.total_syllables
            && let Some(higher_coverage) = resolution.candidates.iter().find(|candidate| {
                candidate.stable_id != preferred.stable_id
                    && decoded_candidate_is_coherent(candidate)
                    && lexical_coverage_is_strictly_better(candidate, preferred)
                    && candidate.term_pinyin == preferred.term_pinyin
                    && candidate.terms.len() <= preferred.terms.len()
            })
        {
            whole.push(higher_coverage.clone());
        }
    }

    if let Some(base) = whole.first().cloned() {
        let mut retained = Vec::with_capacity(whole.len());
        for candidate in whole {
            if !unsupported_negated_alternative(lexicon, &base, &candidate)? {
                retained.push(candidate);
            }
        }
        whole = retained;
    }
    for candidate in whole.iter().cloned() {
        push_product_decode_candidate(
            &mut output,
            candidate,
            resolution.consumed_input_bytes,
            limit,
        );
    }

    // Real prefix words sit between the complete rows and the single characters (docs/22). An
    // exact dictionary hit (`gerenxiang` -> 个人想) is no exception, or a different phrase could
    // only be built one character at a time. Its prefix words use only the first-page rows left
    // after the leading characters of the first syllable (他/她/它 for ta); the others follow
    // that page (docs/116).
    let exact_prefix_words = resolution.kind == CandidateResolutionKind::Exact
        && resolution.correction_count == 0
        && is_full_input;
    let mut later_prefixes = Vec::new();
    if (exact_prefix_words
        || (resolution.kind == CandidateResolutionKind::Decoded && !is_abbreviation_input))
        && let Some(candidate) = whole.first()
    {
        let prefixes = lexicon.query_decoded_prefix_terms(
            &candidate.term,
            &candidate.pinyin,
            ime_lexicon::MAX_PREFIX_WORD_SYLLABLES,
            MAX_PRODUCT_PREFIX_CANDIDATES,
        )?;
        let strongest_prefix_weight = prefixes
            .iter()
            .map(|prefix| prefix.candidate.weight)
            .fold(0.0_f32, f32::max);
        for mut prefix in prefixes {
            prefix.consumed_input_bytes = ime_lexicon::raw_consumed_bytes_for_letters(
                raw_pinyin,
                prefix.consumed_input_bytes,
            );
            let is_aligned_prefix = candidate.term.starts_with(&prefix.candidate.term);
            let has_homepage_confidence = candidate_has_product_homepage_confidence(
                &prefix.candidate,
                strongest_prefix_weight,
                false,
            );
            if !is_aligned_prefix && !has_homepage_confidence {
                continue;
            }
            // A weak lexicon fragment (来分 of 来分享, 他的妻 of 他的妻子) is no first-page word.
            if exact_prefix_words
                && (!has_homepage_confidence
                    || output.len() + EXACT_PAGE_LEADING_SINGLES >= CANDIDATE_PAGE_SIZE)
            {
                later_prefixes.push(prefix);
                continue;
            }
            push_product_decode_candidate(
                &mut output,
                prefix.candidate,
                prefix.consumed_input_bytes,
                limit,
            );
        }
    }

    if !is_abbreviation_input
        && let Some(semantic) = whole
            .first()
            .map(|candidate| semantic_leading_character(lexicon, raw_pinyin, candidate))
            .transpose()?
            .flatten()
    {
        push_product_decode_candidate(
            &mut output,
            semantic.candidate,
            semantic.consumed_input_bytes,
            limit,
        );
    }

    let leading_singles = if is_abbreviation_input {
        Vec::new()
    } else {
        lexicon.query_leading_single_characters(
            raw_pinyin,
            if homepage_gate_active {
                CANDIDATE_PAGE_SIZE
            } else {
                MAX_PRODUCT_SINGLE_CANDIDATES
            },
        )?
    };
    if homepage_gate_active {
        let homepage_limit = CANDIDATE_PAGE_SIZE.min(limit);
        for single in leading_singles.iter().cloned() {
            if output.len() >= homepage_limit {
                break;
            }
            push_product_decode_candidate(
                &mut output,
                single.candidate,
                single.consumed_input_bytes,
                limit,
            );
        }
        // Dictionary-valid but weak exact words are still selectable on a later page. They no
        // longer consume the first page merely because the lexicon happens to contain them.
        for candidate in deferred_whole {
            push_product_decode_candidate(
                &mut output,
                candidate,
                resolution.consumed_input_bytes,
                limit,
            );
        }
        for prefix in later_prefixes {
            push_product_decode_candidate(
                &mut output,
                prefix.candidate,
                prefix.consumed_input_bytes,
                limit,
            );
        }
        for single in leading_singles {
            push_product_decode_candidate(
                &mut output,
                single.candidate,
                single.consumed_input_bytes,
                limit,
            );
        }
    } else {
        for single in leading_singles {
            push_product_decode_candidate(
                &mut output,
                single.candidate,
                single.consumed_input_bytes,
                limit,
            );
        }
        for prefix in later_prefixes {
            push_product_decode_candidate(
                &mut output,
                prefix.candidate,
                prefix.consumed_input_bytes,
                limit,
            );
        }
    }

    if output.is_empty()
        && let Some(candidate) = resolution.candidates.first()
    {
        push_product_decode_candidate(
            &mut output,
            candidate.clone(),
            resolution.consumed_input_bytes,
            limit,
        );
    }
    Ok(output)
}

fn unsupported_negated_alternative(
    lexicon: &Lexicon,
    base: &Candidate,
    alternative: &Candidate,
) -> io::Result<bool> {
    if base.terms.len() != alternative.terms.len() || base.term_pinyin != alternative.term_pinyin {
        return Ok(false);
    }
    for index in 1..base.terms.len() {
        if matches!(
            base.terms[index - 1].as_str(),
            "不" | "没" | "未" | "别" | "无"
        ) && base.terms[index - 1] == alternative.terms[index - 1]
            && base.terms[index] != alternative.terms[index]
        {
            let reading = format!(
                "{} {}",
                base.term_pinyin[index - 1],
                base.term_pinyin[index]
            );
            if reading.split_ascii_whitespace().count() > 4 {
                continue;
            }
            let words = lexicon.query_dictionary_key(&reading, 16)?;
            let base_word = format!("{}{}", base.terms[index - 1], base.terms[index]);
            let alternate_word = format!(
                "{}{}",
                alternative.terms[index - 1],
                alternative.terms[index]
            );
            if words
                .iter()
                .any(|word| word.term == base_word && word.source_role.is_trusted())
                && !words
                    .iter()
                    .any(|word| word.term == alternate_word && word.source_role.is_trusted())
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c1_4_append_same_frame_head_word_alternatives_is_bounded_and_trusted_only() {
        let lex_bytes = ime_lexicon::encode_layered(&[
            ime_lexicon::LayeredSourceEntry {
                entry: ime_lexicon::SourceEntry {
                    term: "本级".into(),
                    pinyin: "ben ji".into(),
                    weight: 16_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: ime_lexicon::SourceEntry {
                    term: "本机".into(),
                    pinyin: "ben ji".into(),
                    weight: 22_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: ime_lexicon::SourceEntry {
                    term: "本季".into(),
                    pinyin: "ben ji".into(),
                    weight: 20_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: ime_lexicon::SourceEntry {
                    term: "本集".into(),
                    pinyin: "ben ji".into(),
                    weight: 18_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: ime_lexicon::SourceEntry {
                    term: "本纪".into(),
                    pinyin: "ben ji".into(),
                    weight: 1_200.0, // below 5,000 threshold -> skipped
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: ime_lexicon::SourceEntry {
                    term: "笨鸡".into(),
                    pinyin: "ben ji".into(),
                    weight: 9_000.0, // RecallOnly -> skipped
                },
                role: LexiconLayerRole::RecallOnly,
            },
        ])
        .expect("encode layered lexicon");
        let lex = Lexicon::from_bytes(lex_bytes).expect("open lexicon");

        let raw = "benjiminglinghang";
        let mk = |id: u64, head: &str, score: f32| Candidate {
            stable_id: id,
            term: format!("{head}命令行"),
            pinyin: "ben ji ming ling hang".into(),
            weight: score,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 5,
                total_syllables: 5,
            },
            terms: vec![head.into(), "命令行".into()],
            term_pinyin: vec!["ben ji".into(), "ming ling hang".into()],
        };
        let top = mk(1, "本级", 20.0);
        let ro_alt = mk(2, "笨鸡", 19.8);
        let low_alt = mk(3, "本纪", 19.7);
        let alt1 = mk(4, "本机", 19.6);
        let alt2 = mk(5, "本季", 19.5);
        let alt3 = mk(6, "本集", 19.4);

        let resolution = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: raw.len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![top.clone(), ro_alt, low_alt, alt1, alt2, alt3],
        };
        let prefix = ProductDecodeCandidate {
            candidate: Candidate {
                stable_id: 99,
                term: "本级".into(),
                pinyin: "ben ji".into(),
                weight: 16_000.0,
                score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 2,
                    total_syllables: 2,
                },
                terms: vec!["本级".into()],
                term_pinyin: vec!["ben ji".into()],
            },
            consumed_input_bytes: 5,
            subtitle: None,
        };
        let mut output = vec![
            ProductDecodeCandidate {
                candidate: top,
                consumed_input_bytes: raw.len(),
                subtitle: None,
            },
            prefix,
        ];

        append_same_frame_head_word_alternatives(&lex, raw, &resolution, 9, &mut output)
            .expect("append alternatives");
        let texts: Vec<&str> = output.iter().map(|c| c.candidate.term.as_str()).collect();
        // Top-1 unchanged; RecallOnly `笨鸡` & low-weight `本纪` skipped; at most 2 trusted
        // alternatives appended before prefix row `本级`.
        assert_eq!(texts, vec!["本级命令行", "本机命令行", "本季命令行", "本级"]);
    }
}
