use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::sync::Mutex;

use ime_context::ContextFeaturesV2;
use ime_lexicon::hybrid_lm::HybridLanguageModel;
use ime_lexicon::{
    Candidate, CandidateResolution, CandidateResolutionKind, CandidateScoreKind,
    LanguageGuidedOptions, Lexicon,
};
use ime_user_data::UserData;

use crate::{
    CandidateSource, EngineRequest, EngineWeights, NeuralLanguageModel, RankedCandidate,
    context_has_han_tail, decode_result_to_candidate, ends_stranded, han, representation_score,
    run_neural_tree, select_top_candidate, whole_entry,
};

pub struct T9EngineRequest<'a> {
    pub lexicon: &'a Lexicon,
    pub hybrid_lm: &'a HybridLanguageModel,
    pub neural: Option<&'a Mutex<NeuralLanguageModel>>,
    pub user_data: Option<&'a UserData>,
    pub time_bucket: u32,
    pub personal_term_ids: &'a HashSet<u64>,
    pub context: &'a str,
    pub converted_prefix: &'a str,
    pub baseline: &'a CandidateResolution,
    pub recall_candidates: &'a [Candidate],
    pub baseline_rows: &'a [(Candidate, usize)],
    pub prefix_rows: &'a [(Candidate, usize)],
    pub path_penalties: &'a BTreeMap<String, f32>,
    pub full_consumed_units: usize,
    pub limit: usize,
    pub weights: EngineWeights,
    pub locks_first: bool,
}

fn insert_t9_pool_cand(
    lexicon: &Lexicon,
    path_penalties: &BTreeMap<String, f32>,
    min_syls: usize,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    cand: Candidate,
    source: CandidateSource,
    primary_rank: Option<usize>,
) -> io::Result<()> {
    if cand.term.is_empty() || !cand.term.chars().all(han) {
        return Ok(());
    }
    let base_lex = match representation_score(lexicon, &cand, min_syls)? {
        Some(score) => score,
        None if source == CandidateSource::Primary && primary_rank.is_some() => {
            (cand.base_log_score() as f32).clamp(-50.0, 50.0)
        }
        None => return Ok(()),
    };
    let penalty = path_penalties.get(&cand.pinyin).copied().unwrap_or(0.0);
    let lex_score = base_lex - penalty;

    if let Some(&existing_idx) = best_idx_by_term.get(&cand.term) {
        let keep_rank = pool[existing_idx].2.or(primary_rank);
        let keep_source = if pool[existing_idx].1 == CandidateSource::Primary
            || source == CandidateSource::Primary
        {
            CandidateSource::Primary
        } else {
            pool[existing_idx].1
        };
        if lex_score > pool[existing_idx].3 {
            let mut merged = cand;
            if merged.pinyin == pool[existing_idx].0.pinyin {
                merged.lexical_coverage.covered_syllables = merged
                    .lexical_coverage
                    .covered_syllables
                    .max(pool[existing_idx].0.lexical_coverage.covered_syllables);
            }
            pool[existing_idx] = (merged, keep_source, keep_rank, lex_score);
        } else {
            if cand.pinyin == pool[existing_idx].0.pinyin {
                pool[existing_idx].0.lexical_coverage.covered_syllables = pool[existing_idx]
                    .0
                    .lexical_coverage
                    .covered_syllables
                    .max(cand.lexical_coverage.covered_syllables);
            }
            pool[existing_idx].1 = keep_source;
            pool[existing_idx].2 = keep_rank;
        }
    } else {
        let idx = pool.len();
        best_idx_by_term.insert(cand.term.clone(), idx);
        pool.push((cand, source, primary_rank, lex_score));
    }
    Ok(())
}

/// Multi-reading contextual ranking & window formatting for Chinese 9-key (T9).
/// Preserves candidates across all competing T9 syllable readings (e.g. `ni hao` vs `mi gao`),
/// incorporates per-reading T9 penalties, and appends partial prefix/single-character rows.
pub fn rank_t9_and_format(req: T9EngineRequest<'_>) -> io::Result<Vec<(Candidate, usize)>> {
    if req.limit == 0 || (req.baseline_rows.is_empty() && req.prefix_rows.is_empty()) {
        return Ok(req
            .baseline_rows
            .iter()
            .chain(req.prefix_rows)
            .take(req.limit)
            .cloned()
            .collect());
    }

    let complete_rows: Vec<(usize, &Candidate)> = req
        .baseline_rows
        .iter()
        .enumerate()
        .filter(|(_, (c, cons))| *cons == req.full_consumed_units && c.term.chars().all(han))
        .map(|(idx, (c, _))| (idx, c))
        .collect();

    if complete_rows.first().is_none_or(|(idx, _)| *idx != 0) {
        return Ok(req
            .baseline_rows
            .iter()
            .chain(req.prefix_rows)
            .take(req.limit)
            .cloned()
            .collect());
    }

    let syllables = complete_rows[0]
        .1
        .pinyin
        .split_ascii_whitespace()
        .count()
        .max(1);
    let zero_pen_min = req
        .path_penalties
        .iter()
        .filter(|(_, pen)| **pen <= 0.01)
        .map(|(k, _)| k.split_ascii_whitespace().count())
        .min();
    let any_pen_min = req
        .path_penalties
        .keys()
        .map(|k| k.split_ascii_whitespace().count())
        .min();
    let min_syls = match zero_pen_min {
        Some(z) => z.max(1),
        None => any_pen_min.unwrap_or(syllables).min(syllables).max(1),
    };

    let combined_ctx = format!("{}{}", req.context, req.converted_prefix);
    let han_ctx = context_has_han_tail(&combined_ctx);
    let exact_res = req.baseline.kind == CandidateResolutionKind::Exact;

    // Collect whole_trusted across ALL competing readings in complete_rows, not just complete_rows[0].pinyin!
    let mut whole_trusted = HashMap::<String, bool>::new();
    let mut queried_readings = HashSet::<&str>::new();
    for &(_, c) in &complete_rows {
        if !queried_readings.insert(c.pinyin.as_str()) || queried_readings.len() > 8 {
            continue;
        }
        if let Ok(entries) = req.lexicon.query_dictionary_key(&c.pinyin, 16) {
            for &(_, cand) in &complete_rows {
                if cand.pinyin != c.pinyin {
                    continue;
                }
                if let Some(entry) = entries
                    .iter()
                    .find(|e| e.term == cand.term && e.pinyin == cand.pinyin)
                {
                    let syl_cnt = cand.pinyin.split_ascii_whitespace().count();
                    whole_trusted.entry(cand.term.clone()).or_insert_with(|| {
                        entry.source_role.is_trusted() && (entry.weight > 200.0 || syl_cnt >= 4)
                    });
                }
            }
        }
    }

    let mut pool = Vec::<(Candidate, CandidateSource, Option<usize>, f32)>::new();
    let mut best_idx_by_term = HashMap::<String, usize>::new();

    for &(rank, cand) in &complete_rows {
        insert_t9_pool_cand(
            req.lexicon,
            req.path_penalties,
            min_syls,
            &mut pool,
            &mut best_idx_by_term,
            cand.clone(),
            CandidateSource::Primary,
            Some(rank),
        )?;
    }

    for cand in req.recall_candidates {
        insert_t9_pool_cand(
            req.lexicon,
            req.path_penalties,
            min_syls,
            &mut pool,
            &mut best_idx_by_term,
            cand.clone(),
            CandidateSource::Recall,
            None,
        )?;
    }

    // Optional language-guided recall on top zero-initial-penalty T9 paths when left context is rich.
    if han_ctx && (3..=16).contains(&syllables) {
        let mut guided_readings = Vec::<Vec<String>>::new();
        let primary: Vec<String> = complete_rows[0]
            .1
            .pinyin
            .split_ascii_whitespace()
            .map(str::to_owned)
            .collect();
        guided_readings.push(primary);
        let mut sorted_paths: Vec<(&String, &f32)> = req.path_penalties.iter().collect();
        sorted_paths.sort_by(|a, b| a.1.total_cmp(b.1).then_with(|| a.0.cmp(b.0)));
        for (py, &pen) in sorted_paths {
            if guided_readings.len() >= 2 {
                break;
            }
            if pen > 0.01 {
                continue;
            }
            let syls: Vec<String> = py.split_ascii_whitespace().map(str::to_owned).collect();
            if (3..=16).contains(&syls.len()) && !guided_readings.contains(&syls) {
                guided_readings.push(syls);
            }
        }
        for syl_vec in &guided_readings {
            let path_syls = syl_vec.len();
            if let Ok(guided) = req.lexicon.decode_language_guided(
                syl_vec,
                &combined_ctx,
                req.hybrid_lm,
                LanguageGuidedOptions {
                    beam_width: if path_syls >= 10 { 12 } else { 16 },
                    edge_limit: 12,
                    language_weight: req.weights.guided_language_weight,
                    top_k: 6,
                },
            ) {
                for res in guided {
                    let py = res.pinyin.clone();
                    let cand = decode_result_to_candidate(res, py);
                    insert_t9_pool_cand(
                        req.lexicon,
                        req.path_penalties,
                        min_syls,
                        &mut pool,
                        &mut best_idx_by_term,
                        cand,
                        CandidateSource::Guided,
                        None,
                    )?;
                }
            }
        }
    }

    if pool.is_empty() {
        return Ok(req
            .baseline_rows
            .iter()
            .chain(req.prefix_rows)
            .take(req.limit)
            .cloned()
            .collect());
    }

    let (c1, c2) = req.hybrid_lm.char_context_state(&combined_ctx);
    let (w1, w2) = req.hybrid_lm.word_context_state(&combined_ctx);
    let mut ranked = Vec::<RankedCandidate>::with_capacity(pool.len());
    for (cand, source, primary_rank, lex_score) in pool {
        let (char_lp, unknown_chars) = req.hybrid_lm.score_char_with_state(c1, c2, &cand.term);
        let word_pmi = req
            .hybrid_lm
            .score_word_pmi_with_state(w1, w2, &cand.terms);
        let stage1 = lex_score
            + req.weights.lm_weight * char_lp
            + req.weights.collocation_weight * word_pmi;
        let is_personal = req.personal_term_ids.contains(&cand.stable_id);
        let covered_syllables = cand.lexical_coverage.covered_syllables;
        let has_whole_entry = whole_entry(&cand);
        ranked.push(RankedCandidate {
            candidate: cand,
            source,
            primary_rank,
            lexical_score: lex_score,
            char_lp,
            unknown_chars,
            covered_syllables,
            stage1_score: stage1,
            struct_bonus: 0.0,
            neural_score: 0.0,
            user_score: 0.0,
            final_score: stage1,
            is_personal,
            has_whole_entry,
            chimera_penalized: false,
            spoken_total_bonus: 0.0,
        });
    }

    let mut stage1_order: Vec<usize> = (0..ranked.len()).collect();
    stage1_order.sort_by(|&a, &b| {
        ranked[b]
            .stage1_score
            .total_cmp(&ranked[a].stage1_score)
            .then_with(|| a.cmp(&b))
    });
    if req.weights.neural_weight > 0.0 {
        run_neural_tree(
            req.neural,
            &combined_ctx,
            &mut ranked,
            &stage1_order,
            req.weights.neural_top_k,
            req.weights.neural_edge_budget,
            syllables,
        );
    }

    let ctx_tokens: Vec<String> = if req.user_data.is_some() {
        ContextFeaturesV2::extract(req.context).units().to_vec()
    } else {
        Vec::new()
    };
    let held_by_dictionary = exact_res && !han_ctx && syllables < 3;

    for rc in &mut ranked {
        let user_boost = if let Some(ud) = req.user_data {
            let compact_py = rc.candidate.pinyin.replace(' ', "");
            let g = ud.candidate_boost(rc.candidate.stable_id, false);
            let c = ud.contextual_candidate_boost_with_tokens(
                req.time_bucket,
                req.context,
                &ctx_tokens,
                &compact_py,
                &rc.candidate.term,
                false,
            );
            (g + c).clamp(-4.0, 4.0)
        } else {
            0.0
        };
        rc.user_score = user_boost;
        let base_score = if held_by_dictionary {
            rc.lexical_score + 1.25 * rc.char_lp + 0.25 * rc.neural_score
        } else {
            rc.stage1_score + req.weights.neural_weight * rc.neural_score
        };
        rc.final_score = base_score + req.weights.user_weight * user_boost;
    }

    let dummy_req = EngineRequest {
        lexicon: req.lexicon,
        hybrid_lm: req.hybrid_lm,
        neural: req.neural,
        user_data: req.user_data,
        time_bucket: req.time_bucket,
        personal_term_ids: req.personal_term_ids,
        raw_pinyin: "",
        context: req.context,
        converted_prefix: req.converted_prefix,
        document_right_context: "",
        baseline: req.baseline,
        recall_candidates: req.recall_candidates,
        baseline_rows: req.baseline_rows,
        limit: req.limit,
        weights: req.weights,
        locks_first: req.locks_first,
        locks_homepage: false,
        association_scorer: None,
        explicit_literal_in_context: false,
        ephemeral_penalties: None,
        spoken_collocations: None,
    };
    let top_idx = select_top_candidate(
        &dummy_req,
        &ranked,
        &whole_trusted,
        &combined_ctx,
        han_ctx,
        syllables,
    );

    let mut out = Vec::<(Candidate, usize)>::with_capacity(req.limit);
    let mut seen_terms = HashSet::<String>::new();
    let push_complete = |rc: &RankedCandidate,
                         out: &mut Vec<(Candidate, usize)>,
                         seen_terms: &mut HashSet<String>|
     -> bool {
        if out.len() >= req.limit || !seen_terms.insert(rc.candidate.term.clone()) {
            return false;
        }
        let mut cand = rc.candidate.clone();
        cand.weight = rc.final_score;
        cand.score_kind = CandidateScoreKind::DecoderLogScore;
        out.push((cand, req.full_consumed_units));
        true
    };

    let top = &ranked[top_idx];
    let top_score = top.final_score;
    push_complete(top, &mut out, &mut seen_terms);

    let rank0_idx = ranked
        .iter()
        .position(|c| c.primary_rank == Some(0))
        .unwrap_or(0);
    let mut composed_alts = 0_usize;
    if rank0_idx != top_idx {
        let rank0 = &ranked[rank0_idx];
        let keep_displaced = (top_score - rank0.final_score) <= req.weights.fallback_window
            || whole_trusted.contains_key(&rank0.candidate.term);
        if keep_displaced
            && push_complete(rank0, &mut out, &mut seen_terms)
            && rank0.candidate.terms.len() >= 2
        {
            composed_alts += 1;
        }
    }

    let mut order: Vec<usize> = (0..ranked.len()).collect();
    order.sort_by(|&a, &b| {
        ranked[b]
            .final_score
            .total_cmp(&ranked[a].final_score)
            .then_with(|| a.cmp(&b))
    });

    let max_complete_total = if req.prefix_rows.is_empty() {
        req.limit
    } else if exact_res {
        let reserved_prefix = if syllables >= 2 { 4 } else { 0 };
        req.limit.saturating_sub(reserved_prefix).max(6).min(req.limit)
    } else {
        (req.limit * 2 / 3).max(10).min(req.limit)
    };
    let comp_window = (2.0 * syllables as f32).clamp(8.0, 16.0);

    for idx in order {
        if out.len() >= max_complete_total {
            break;
        }
        if idx == top_idx || idx == rank0_idx {
            continue;
        }
        let rc = &ranked[idx];
        if rc.unknown_chars {
            continue;
        }
        if rc.source != CandidateSource::Primary && ends_stranded(&rc.candidate.terms) {
            continue;
        }
        let gap = top_score - rc.final_score;
        let is_whole = whole_entry(&rc.candidate);
        if is_whole {
            if !rc.is_personal && gap > req.weights.word_window {
                continue;
            }
        } else {
            if composed_alts >= req.weights.max_composed_alternatives.max(8)
                || (!rc.is_personal && gap > comp_window)
            {
                continue;
            }
        }
        if push_complete(rc, &mut out, &mut seen_terms) && !is_whole {
            composed_alts += 1;
        }
    }

    // Append partial multi-character prefix words then interleaved leading single characters.
    for (cand, consumed) in req.prefix_rows {
        if out.len() >= req.limit {
            break;
        }
        if *consumed < req.full_consumed_units
            && cand.term.chars().count() >= 2
            && seen_terms.insert(cand.term.clone())
        {
            out.push((cand.clone(), *consumed));
        }
    }
    for (cand, consumed) in req.prefix_rows {
        if out.len() >= req.limit {
            break;
        }
        if *consumed < req.full_consumed_units && seen_terms.insert(cand.term.clone()) {
            out.push((cand.clone(), *consumed));
        }
    }

    out.truncate(req.limit);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_lexicon::hybrid_lm::encode_hybrid_lm;
    use ime_lexicon::{IncrementalDecoder, SourceEntry, T9Weights, encode};

    #[test]
    fn t9_engine_context_and_personal_data_disambiguate_competing_readings() {
        let entries = vec![
            SourceEntry { term: "你".into(), pinyin: "ni".into(), weight: 9_500.0 },
            SourceEntry { term: "米".into(), pinyin: "mi".into(), weight: 6_500.0 },
            SourceEntry { term: "好".into(), pinyin: "hao".into(), weight: 9_500.0 },
            SourceEntry { term: "糕".into(), pinyin: "gao".into(), weight: 4_000.0 },
            SourceEntry { term: "你好".into(), pinyin: "ni hao".into(), weight: 90_000.0 },
            SourceEntry { term: "米糕".into(), pinyin: "mi gao".into(), weight: 15_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("吃一块".into(), 0.02, 0.5),
                ("你好".into(), 0.03, 0.5),
                ("米糕".into(), 0.03, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('吃', 0.02, 0.5),
                ('一', 0.04, 0.5),
                ('块', 0.02, 0.5),
                ('你', 0.04, 0.5),
                ('好', 0.04, 0.5),
                ('米', 0.03, 0.5),
                ('糕', 0.02, 0.5),
            ],
            // Char IDs: 0=<unk>, 1=<s>, 2=吃, 3=一, 4=块, 5=你, 6=好, 7=米, 8=糕
            word_bigrams: vec![(2, 4, 0.85, 0.2)],
            word_trigrams: vec![],
            char_bigrams: vec![
                (4, 7, 0.85, 0.2),
                (7, 8, 0.85, 0.2),
                (4, 5, 0.001, 0.9),
            ],
            char_trigrams: vec![(3, 4, 7, 0.80), (4, 7, 8, 0.80)],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let t9 = decoder
            .resolve_t9(&lexicon, &[], "64426", 16, 16, T9Weights::default())
            .unwrap();
        let baseline = t9.resolution.as_ref().unwrap();
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), baseline.consumed_input_bytes))
            .collect();
        let personal = HashSet::new();

        // Empty context keeps 你好 #1 while retaining 米糕.
        let neutral = rank_t9_and_format(T9EngineRequest {
            lexicon: &lexicon,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal,
            context: "",
            converted_prefix: "",
            baseline,
            recall_candidates: &t9.recall_candidates,
            baseline_rows: &baseline_rows,
            prefix_rows: &t9.prefix_candidates,
            path_penalties: &t9.path_penalties,
            full_consumed_units: 5,
            limit: 12,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();
        assert_eq!(neutral[0].0.term, "你好");
        assert!(neutral.iter().any(|(c, _)| c.term == "米糕"));

        // Left context "吃一块" promotes 米糕 to #1.
        let with_ctx = rank_t9_and_format(T9EngineRequest {
            lexicon: &lexicon,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal,
            context: "吃一块",
            converted_prefix: "",
            baseline,
            recall_candidates: &t9.recall_candidates,
            baseline_rows: &baseline_rows,
            prefix_rows: &t9.prefix_candidates,
            path_penalties: &t9.path_penalties,
            full_consumed_units: 5,
            limit: 12,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();
        assert_eq!(with_ctx[0].0.term, "米糕");

        // Personal ID promotes 米糕 even with neutral context.
        let migao_id = baseline
            .candidates
            .iter()
            .find(|c| c.term == "米糕")
            .unwrap()
            .stable_id;
        let personal_migao = HashSet::from([migao_id]);
        let with_personal = rank_t9_and_format(T9EngineRequest {
            lexicon: &lexicon,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal_migao,
            context: "",
            converted_prefix: "",
            baseline,
            recall_candidates: &t9.recall_candidates,
            baseline_rows: &baseline_rows,
            prefix_rows: &t9.prefix_candidates,
            path_penalties: &t9.path_penalties,
            full_consumed_units: 5,
            limit: 12,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();
        assert_eq!(with_personal[0].0.term, "米糕");

        // Custom personal user term (absent from system lexicon) must survive ranking!
        let mut custom_cand = baseline.candidates[0].clone();
        custom_cand.stable_id = 0xDEAD_BEEF;
        custom_cand.term = "霓虹".into();
        custom_cand.pinyin = "ni hao".into();
        custom_cand.terms = vec!["霓虹".into()];
        custom_cand.term_pinyin = vec!["ni hao".into()];
        custom_cand.weight = 12.0;
        let mut custom_rows = baseline_rows.clone();
        custom_rows.push((custom_cand, baseline.consumed_input_bytes));
        let personal_custom = HashSet::from([0xDEAD_BEEF]);
        let with_custom = rank_t9_and_format(T9EngineRequest {
            lexicon: &lexicon,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal_custom,
            context: "",
            converted_prefix: "",
            baseline,
            recall_candidates: &t9.recall_candidates,
            baseline_rows: &custom_rows,
            prefix_rows: &t9.prefix_candidates,
            path_penalties: &t9.path_penalties,
            full_consumed_units: 5,
            limit: 12,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();
        assert!(
            with_custom.iter().any(|(c, _)| c.term == "霓虹"),
            "custom personal term missing from T9 output: {with_custom:?}"
        );
    }
}
