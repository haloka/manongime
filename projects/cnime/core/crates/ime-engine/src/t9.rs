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
    CandidateSource, EngineWeights, NeuralLanguageModel, RankedCandidate, context_has_han_tail,
    decode_result_to_candidate, ends_stranded, han, representation_score, run_neural_tree,
    whole_entry,
};

const MAX_TAIL_HINTS_HIGH_LIMIT: usize = 3;
const MAX_TAIL_HINTS_LOW_LIMIT: usize = 2;
const TRUSTED_WHOLE_ENTRY_BONUS: f32 = 0.4;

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
    pub path_priors: &'a BTreeMap<String, f32>,
    pub path_is_tail: &'a BTreeMap<String, bool>,
    pub has_exact_paths: bool,
    pub full_consumed_units: usize,
    pub limit: usize,
    pub weights: EngineWeights,
    pub locks_first: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct T9RankedCandidate {
    pub candidate: Candidate,
    pub consumed_units: usize,
    pub is_tail_completion: bool,
}

struct T9PoolContext<'a> {
    lexicon: &'a Lexicon,
    path_penalties: &'a BTreeMap<String, f32>,
    min_syls: usize,
}

fn insert_t9_pool_cand(
    ctx: &T9PoolContext<'_>,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    cand: Candidate,
    source: CandidateSource,
    primary_rank: Option<usize>,
) -> io::Result<()> {
    if cand.term.is_empty() || !cand.term.chars().all(han) {
        return Ok(());
    }
    let mut cand = cand;
    let mut base_lex = match representation_score(ctx.lexicon, &cand, ctx.min_syls)? {
        Some(score) => score,
        None if source == CandidateSource::Primary && primary_rank.is_some() => {
            (cand.base_log_score() as f32).clamp(-50.0, 50.0)
        }
        None => return Ok(()),
    };
    // Upgrade low-weight `>=3`-syllable whole-entry placeholders (e.g. `新输入法 w=100.0`) to
    // their strongest clean non-stranded 2-term decomposition (`["新", "输入法"]`) when the
    // decomposition scores higher in the lexicon, so zombie placeholders never drag a valid
    // phrase behind competing T9 readings (`音输入法`).
    if cand.terms.len() == 1 {
        let mut best_upgrade: Option<(Candidate, f32)> = None;
        {
            let chars: Vec<char> = cand.term.chars().collect();
            let syls: Vec<&str> = cand.pinyin.split_ascii_whitespace().collect();
            if chars.len() >= 3
                && chars.len() == syls.len()
                && ctx
                    .lexicon
                    .term_weight(&cand.term, &cand.pinyin)?
                    .is_some_and(|w| w <= 250.0)
            {
                for split in 1..=(chars.len() - 2) {
                    let left_t: String = chars[..split].iter().collect();
                    let right_t: String = chars[split..].iter().collect();
                    let left_r = syls[..split].join(" ");
                    let right_r = syls[split..].join(" ");
                    let split_terms = [left_t, right_t];
                    let split_readings = [left_r, right_r];
                    if let Ok(Some(rebuilt)) =
                        ctx.lexicon.compose_exact_path(&split_terms, &split_readings)
                        && let Some(rebuilt_lex) =
                            representation_score(ctx.lexicon, &rebuilt, ctx.min_syls)?
                        && rebuilt_lex > base_lex
                    {
                        base_lex = rebuilt_lex;
                        best_upgrade = Some((rebuilt, rebuilt_lex));
                    }
                }
            }
        }
        if let Some((rebuilt, rebuilt_lex)) = best_upgrade {
            cand = rebuilt;
            base_lex = rebuilt_lex;
        }
    }
    let penalty = ctx.path_penalties.get(&cand.pinyin).copied().unwrap_or(0.0);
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
        let same_py = cand.pinyin == pool[existing_idx].0.pinyin;
        let existing_stranded = ends_stranded(&pool[existing_idx].0.terms);
        let cand_stranded = ends_stranded(&cand.terms);
        let upgrade_from_stranded = same_py && existing_stranded && !cand_stranded;
        let block_downgrade_to_stranded = same_py && !existing_stranded && cand_stranded;
        if upgrade_from_stranded || (!block_downgrade_to_stranded && lex_score > pool[existing_idx].3) {
            let best_lex = lex_score.max(pool[existing_idx].3);
            let mut merged = cand;
            if same_py {
                merged.lexical_coverage.covered_syllables = merged
                    .lexical_coverage
                    .covered_syllables
                    .max(pool[existing_idx].0.lexical_coverage.covered_syllables);
            }
            pool[existing_idx] = (merged, keep_source, keep_rank, best_lex);
        } else {
            if same_py {
                pool[existing_idx].0.lexical_coverage.covered_syllables = pool[existing_idx]
                    .0
                    .lexical_coverage
                    .covered_syllables
                    .max(cand.lexical_coverage.covered_syllables);
            }
            if block_downgrade_to_stranded {
                pool[existing_idx].3 = pool[existing_idx].3.max(lex_score);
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

fn score_t9_pool(
    req: &T9EngineRequest<'_>,
    pool: Vec<(Candidate, CandidateSource, Option<usize>, f32)>,
    whole_trusted: &HashMap<(String, String), bool>,
    combined_ctx: &str,
    ctx_tokens: &[String],
    syllables: usize,
    held_by_dictionary: bool,
) -> Vec<RankedCandidate> {
    let (c1, c2) = req.hybrid_lm.char_context_state(combined_ctx);
    let (w1, w2) = req.hybrid_lm.word_context_state(combined_ctx);
    let mut vshang_cache = HashMap::<String, f32>::new();
    let mut weight_cache = HashMap::<(String, String), Option<f32>>::new();
    let mut wan_cache = HashMap::<String, Option<(String, f32)>>::new();
    let mut ranked = Vec::<RankedCandidate>::with_capacity(pool.len());
    for (cand, source, primary_rank, lex_score) in pool {
        let (char_lp, unknown_chars) = req.hybrid_lm.score_char_with_state(c1, c2, &cand.term);
        let word_pmi = req
            .hybrid_lm
            .score_word_pmi_with_state(w1, w2, &cand.terms);
        let syl_prior_term = req.path_priors.get(&cand.pinyin).copied().unwrap_or(0.0);
        let has_whole_entry = whole_entry(&cand);
        let cand_syl_cnt = cand.pinyin.split_ascii_whitespace().count();
        let whole_entry_bonus = if has_whole_entry
            && cand.source_role.is_trusted()
            && whole_trusted
                .get(&(cand.term.clone(), cand.pinyin.clone()))
                .copied()
                .unwrap_or(false)
            && cand_syl_cnt >= 2
        {
            TRUSTED_WHOLE_ENTRY_BONUS
        } else {
            0.0
        };
        let (neg_shang_pen, neg_shang_chimera) = crate::negation_locative_shang_penalty(
            req.lexicon,
            &cand,
            &mut vshang_cache,
            &mut weight_cache,
        )
        .unwrap_or((0.0, false));
        let (temp_pen, temp_chimera) = crate::past_temporal_prospective_clash_penalty(
            req.lexicon,
            &cand,
            &mut wan_cache,
        )
        .unwrap_or((0.0, false));
        let grammar_pen = neg_shang_pen + temp_pen;
        let stage1 = lex_score
            + req.weights.lm_weight * char_lp
            + req.weights.collocation_weight * word_pmi
            + syl_prior_term
            + whole_entry_bonus
            - grammar_pen;
        let is_personal = req.personal_term_ids.contains(&cand.stable_id);
        let covered_syllables = cand.lexical_coverage.covered_syllables;
        ranked.push(RankedCandidate {
            candidate: cand,
            source,
            primary_rank,
            lexical_score: lex_score,
            char_lp,
            unknown_chars,
            covered_syllables,
            stage1_score: stage1,
            struct_bonus: syl_prior_term + whole_entry_bonus - grammar_pen,
            neural_score: 0.0,
            user_score: 0.0,
            subword_user_score: 0.0,
            final_score: stage1,
            is_personal,
            has_whole_entry,
            chimera_penalized: neg_shang_chimera || temp_chimera,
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
    if req.weights.neural_weight > 0.0 && req.neural.is_some() {
        run_neural_tree(
            req.neural,
            combined_ctx,
            &mut ranked,
            &stage1_order,
            req.weights.neural_top_k,
            req.weights.neural_edge_budget,
            syllables,
        );
    }

    for rc in &mut ranked {
        let user_boost = if let Some(ud) = req.user_data {
            let compact_py = rc.candidate.pinyin.replace(' ', "");
            let g = ud.candidate_boost(rc.candidate.stable_id, false);
            let c = ud.contextual_candidate_boost_with_tokens(
                req.time_bucket,
                req.context,
                ctx_tokens,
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
            rc.lexical_score + 1.25 * rc.char_lp + rc.struct_bonus + 0.25 * rc.neural_score
        } else {
            rc.stage1_score + req.weights.neural_weight * rc.neural_score
        };
        rc.final_score = base_score + req.weights.user_weight * user_boost;
    }

    ranked
}

fn collect_whole_trusted(
    lexicon: &Lexicon,
    candidates: &[&Candidate],
) -> HashMap<(String, String), bool> {
    let mut whole_trusted = HashMap::<(String, String), bool>::new();
    let mut queried_readings = HashSet::<&str>::new();
    for &c in candidates {
        if !queried_readings.insert(c.pinyin.as_str()) || queried_readings.len() > 12 {
            continue;
        }
        if let Ok(entries) = lexicon.query_dictionary_key(&c.pinyin, 16) {
            for &cand in candidates {
                if cand.pinyin != c.pinyin {
                    continue;
                }
                if let Some(entry) = entries
                    .iter()
                    .find(|e| e.term == cand.term && e.pinyin == cand.pinyin)
                {
                    let syl_cnt = cand.pinyin.split_ascii_whitespace().count();
                    whole_trusted
                        .entry((cand.term.clone(), cand.pinyin.clone()))
                        .or_insert_with(|| {
                            entry.source_role.is_trusted()
                                && (entry.weight > 200.0 || syl_cnt >= 4)
                        });
                }
            }
        }
    }
    whole_trusted
}

/// Multi-reading contextual ranking & strict three-tier window formatting for Chinese 9-key (T9):
/// Tier 0 (Exact full-input matches) > Tier 1 (TailCompletion predictions, limited to 2-3 trailing
/// hints when exact paths exist, promoted to main candidates otherwise) > Tier 2 (Prefix rows).
pub fn rank_t9_candidates(req: T9EngineRequest<'_>) -> io::Result<Vec<T9RankedCandidate>> {
    let is_tail_py = |py: &str| req.path_is_tail.get(py).copied().unwrap_or(false);
    let passthrough = || {
        req.baseline_rows
            .iter()
            .chain(req.prefix_rows)
            .take(req.limit)
            .map(|(c, cons)| T9RankedCandidate {
                is_tail_completion: *cons == req.full_consumed_units && is_tail_py(&c.pinyin),
                candidate: c.clone(),
                consumed_units: *cons,
            })
            .collect()
    };

    if req.limit == 0 || (req.baseline_rows.is_empty() && req.prefix_rows.is_empty()) {
        return Ok(passthrough());
    }

    let complete_rows: Vec<(usize, &Candidate)> = req
        .baseline_rows
        .iter()
        .enumerate()
        .filter(|(_, (c, cons))| *cons == req.full_consumed_units && c.term.chars().all(han))
        .map(|(idx, (c, _))| (idx, c))
        .collect();

    if complete_rows.first().is_none_or(|(idx, _)| *idx != 0) {
        return Ok(passthrough());
    }

    let ref_cand = complete_rows
        .iter()
        .find(|(_, c)| !is_tail_py(&c.pinyin))
        .map(|(_, c)| *c)
        .unwrap_or(complete_rows[0].1);
    let syllables = ref_cand
        .pinyin
        .split_ascii_whitespace()
        .count()
        .max(1);
    let zero_pen_min = req
        .path_penalties
        .iter()
        .filter(|(k, pen)| **pen <= 0.01 && (!req.has_exact_paths || !is_tail_py(k)))
        .map(|(k, _)| k.split_ascii_whitespace().count())
        .min();
    let any_pen_min = req
        .path_penalties
        .keys()
        .filter(|k| !req.has_exact_paths || !is_tail_py(k))
        .map(|k| k.split_ascii_whitespace().count())
        .min();
    let min_syls = match zero_pen_min {
        Some(z) => z.max(1),
        None => any_pen_min.unwrap_or(syllables).min(syllables).max(1),
    };

    let combined_ctx = format!("{}{}", req.context, req.converted_prefix);
    let han_ctx = context_has_han_tail(&combined_ctx);
    let exact_res = req.baseline.kind == CandidateResolutionKind::Exact;

    let mut exact_pool = Vec::<(Candidate, CandidateSource, Option<usize>, f32)>::new();
    let mut exact_idx = HashMap::<String, usize>::new();
    let mut tail_pool = Vec::<(Candidate, CandidateSource, Option<usize>, f32)>::new();
    let mut tail_idx = HashMap::<String, usize>::new();

    let pool_ctx = T9PoolContext {
        lexicon: req.lexicon,
        path_penalties: req.path_penalties,
        min_syls,
    };

    for &(rank, cand) in &complete_rows {
        if is_tail_py(&cand.pinyin) {
            insert_t9_pool_cand(
                &pool_ctx,
                &mut tail_pool,
                &mut tail_idx,
                cand.clone(),
                CandidateSource::Primary,
                Some(rank),
            )?;
        } else {
            insert_t9_pool_cand(
                &pool_ctx,
                &mut exact_pool,
                &mut exact_idx,
                cand.clone(),
                CandidateSource::Primary,
                Some(rank),
            )?;
        }
    }

    for cand in req.recall_candidates {
        if is_tail_py(&cand.pinyin) {
            insert_t9_pool_cand(
                &pool_ctx,
                &mut tail_pool,
                &mut tail_idx,
                cand.clone(),
                CandidateSource::Recall,
                None,
            )?;
        } else {
            insert_t9_pool_cand(
                &pool_ctx,
                &mut exact_pool,
                &mut exact_idx,
                cand.clone(),
                CandidateSource::Recall,
                None,
            )?;
        }
    }

    // Optional language-guided recall on top zero-initial-penalty non-tail T9 paths.
    if han_ctx && (3..=16).contains(&syllables) && req.has_exact_paths {
        let mut guided_readings = Vec::<Vec<String>>::new();
        let primary: Vec<String> = ref_cand
            .pinyin
            .split_ascii_whitespace()
            .map(str::to_owned)
            .collect();
        if !is_tail_py(&ref_cand.pinyin) {
            guided_readings.push(primary);
        }
        let mut sorted_paths: Vec<(&String, &f32)> = req
            .path_penalties
            .iter()
            .filter(|(py, pen)| **pen <= 0.01 && !is_tail_py(py))
            .collect();
        sorted_paths.sort_by(|a, b| a.1.total_cmp(b.1).then_with(|| a.0.cmp(b.0)));
        for (py, _) in sorted_paths {
            if guided_readings.len() >= 2 {
                break;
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
                        &pool_ctx,
                        &mut exact_pool,
                        &mut exact_idx,
                        cand,
                        CandidateSource::Guided,
                        None,
                    )?;
                }
            }
        }
    }

    let (main_pool, hint_tail_pool, main_is_mixed_tail) = if req.has_exact_paths && !exact_pool.is_empty() {
        (exact_pool, tail_pool, false)
    } else if !tail_pool.is_empty() || !exact_pool.is_empty() {
        let mut combined = tail_pool;
        combined.extend(exact_pool);
        (combined, Vec::new(), true)
    } else {
        return Ok(passthrough());
    };

    let main_cand_refs: Vec<&Candidate> = main_pool.iter().map(|(c, _, _, _)| c).collect();
    let whole_trusted = collect_whole_trusted(req.lexicon, &main_cand_refs);
    let has_tail = main_is_mixed_tail || !hint_tail_pool.is_empty();
    let all_main_whole_trusted = !main_is_mixed_tail
        && main_pool.iter().all(|(c, _, _, _)| {
            whole_entry(c)
                && whole_trusted
                    .get(&(c.term.clone(), c.pinyin.clone()))
                    .copied()
                    .unwrap_or(false)
        });
    let held_by_dictionary =
        exact_res && !has_tail && !han_ctx && syllables < 3 && all_main_whole_trusted;

    let ctx_tokens: Vec<String> = if req.user_data.is_some() {
        ContextFeaturesV2::extract(req.context).units().to_vec()
    } else {
        Vec::new()
    };

    let ranked = score_t9_pool(
        &req,
        main_pool,
        &whole_trusted,
        &combined_ctx,
        &ctx_tokens,
        syllables,
        held_by_dictionary,
    );

    let has_non_stranded_known = ranked
        .iter()
        .any(|rc| !rc.unknown_chars && !ends_stranded(&rc.candidate.terms));
    let has_zero_pen_exact = !main_is_mixed_tail
        && ranked.iter().any(|rc| {
            !rc.unknown_chars
                && req
                    .path_penalties
                    .get(&rc.candidate.pinyin)
                    .copied()
                    .unwrap_or(0.0)
                    <= 0.01
        });
    let mut order: Vec<usize> = (0..ranked.len()).collect();
    order.sort_by(|&a, &b| {
        let ra = &ranked[a];
        let rb = &ranked[b];
        ra.unknown_chars
            .cmp(&rb.unknown_chars)
            .then_with(|| {
                if has_zero_pen_exact && !ra.unknown_chars && !rb.unknown_chars {
                    let pa = !ra.is_personal
                        && req
                            .path_penalties
                            .get(&ra.candidate.pinyin)
                            .copied()
                            .unwrap_or(0.0)
                            > 0.01;
                    let pb = !rb.is_personal
                        && req
                            .path_penalties
                            .get(&rb.candidate.pinyin)
                            .copied()
                            .unwrap_or(0.0)
                            > 0.01;
                    pa.cmp(&pb)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| {
                if has_non_stranded_known && !ra.unknown_chars && !rb.unknown_chars {
                    let sa = !ra.is_personal && ends_stranded(&ra.candidate.terms);
                    let sb = !rb.is_personal && ends_stranded(&rb.candidate.terms);
                    sa.cmp(&sb)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| rb.final_score.total_cmp(&ra.final_score))
            .then_with(|| a.cmp(&b))
    });

    // Deterministic priorities:
    // 1. locks_first (primary rank 0 is locked personal/user term) or personal_term_ids;
    // 2. Otherwise pure joint fair score across competing readings (NO single-reading rank0 moat!).
    let top_idx = if req.locks_first && !main_is_mixed_tail {
        ranked
            .iter()
            .position(|rc| rc.primary_rank == Some(0))
            .unwrap_or(order[0])
    } else if let Some(p_idx) = order.iter().copied().find(|&i| ranked[i].is_personal) {
        p_idx
    } else {
        order[0]
    };

    let mut out = Vec::<T9RankedCandidate>::with_capacity(req.limit);
    let mut seen_terms = HashSet::<String>::new();
    let push_full = |rc: &RankedCandidate,
                     is_tail_completion: bool,
                     out: &mut Vec<T9RankedCandidate>,
                     seen_terms: &mut HashSet<String>|
     -> bool {
        if out.len() >= req.limit || !seen_terms.insert(rc.candidate.term.clone()) {
            return false;
        }
        let mut cand = rc.candidate.clone();
        cand.weight = rc.final_score;
        cand.score_kind = CandidateScoreKind::DecoderLogScore;
        out.push(T9RankedCandidate {
            candidate: cand,
            consumed_units: req.full_consumed_units,
            is_tail_completion,
        });
        true
    };

    let top = &ranked[top_idx];
    let top_score = top.final_score;
    push_full(
        top,
        main_is_mixed_tail && is_tail_py(&top.candidate.pinyin),
        &mut out,
        &mut seen_terms,
    );

    let max_tail_hints = if main_is_mixed_tail || hint_tail_pool.is_empty() {
        0
    } else {
        let cap = if req.limit >= 12 {
            MAX_TAIL_HINTS_HIGH_LIMIT
        } else {
            MAX_TAIL_HINTS_LOW_LIMIT
        };
        cap.min(hint_tail_pool.len()).min(req.limit.saturating_sub(1))
    };

    let max_complete_total = if req.prefix_rows.is_empty() {
        req.limit.saturating_sub(max_tail_hints).max(1)
    } else if exact_res {
        let reserved_prefix = if syllables >= 2 { 4 } else { 0 };
        req.limit
            .saturating_sub(reserved_prefix + max_tail_hints)
            .max(6)
            .min(req.limit)
    } else {
        let reserved_tail_and_prefix = max_tail_hints.saturating_add(3);
        req.limit
            .saturating_sub(reserved_tail_and_prefix)
            .max(6)
            .min(req.limit)
    };
    let comp_window = (1.80 * syllables as f32).clamp(8.0, 12.0);
    let has_clean_non_chimera = ranked
        .iter()
        .any(|rc| !rc.unknown_chars && !rc.chimera_penalized);
    let is_dangling_content_tail = |terms: &[String]| -> bool {
        terms.len() >= 2
            && terms[..terms.len() - 1]
                .iter()
                .any(|t| t.chars().count() >= 2)
            && terms.last().is_some_and(|last| {
                let mut cs = last.chars();
                matches!((cs.next(), cs.next()), (Some(ch), None) if !matches!(
                    ch,
                    '了' | '吗' | '呢' | '吧' | '啊' | '呀' | '哦' | '嘛' | '啦' | '的' | '地' | '得' | '着' | '过' | '们' | '儿'
                ))
            })
    };
    let mut composed_alts = usize::from(!whole_entry(&top.candidate));

    // Tier 0 (or promoted Tier 1 + Lane C jianpin when no exact Lane-A candidates exist).
    for idx in order {
        if out.len() >= max_complete_total {
            break;
        }
        if idx == top_idx {
            continue;
        }
        let rc = &ranked[idx];
        if rc.unknown_chars && !rc.is_personal {
            continue;
        }
        // Apply `ends_stranded` consistently to ALL candidates (including `CandidateSource::Primary`)
        // when non-stranded known alternatives exist.
        if has_non_stranded_known && !rc.is_personal && ends_stranded(&rc.candidate.terms) {
            continue;
        }
        let gap = top_score - rc.final_score;
        let is_whole = whole_entry(&rc.candidate);
        if !is_whole && !rc.is_personal && has_clean_non_chimera && rc.chimera_penalized {
            continue;
        }
        // Structure-aware fragmented competing-reading noise filter (syllables >= 3):
        // never drops full-coverage multi-word phrases (e.g. `["可我", "没连上"]` 5/5), while
        // filtering uncovered competing-reading chimeras with dangling single-char tails
        // (`["新输入", "大"]`, `["普及", "大"]`) or strictly lower coverage than `top`
        // (`["喜欢", "神", "热点"]` 4/5 vs `["喜欢", "深色调"]` 5/5).
        if !is_whole
            && !rc.is_personal
            && syllables >= 3
            && rc.candidate.pinyin != top.candidate.pinyin
            && rc.covered_syllables < syllables
        {
            let char_drop = top.char_lp - rc.char_lp;
            let dangling_noise =
                is_dangling_content_tail(&rc.candidate.terms) && char_drop >= 2.5 && gap >= 2.0;
            let lower_cov_noise =
                rc.covered_syllables < top.covered_syllables && char_drop >= 2.0 && gap >= 1.5;
            let severe_frag_noise = char_drop >= 3.2 && gap >= 3.0;
            if dangling_noise || lower_cov_noise || severe_frag_noise {
                continue;
            }
        }
        if is_whole {
            if !rc.is_personal && gap > req.weights.word_window {
                continue;
            }
        } else if composed_alts >= req.weights.max_composed_alternatives.max(8)
            || (!rc.is_personal && gap > comp_window)
        {
            continue;
        }
        if push_full(
            rc,
            main_is_mixed_tail && is_tail_py(&rc.candidate.pinyin),
            &mut out,
            &mut seen_terms,
        ) && !is_whole
        {
            composed_alts += 1;
        }
    }

    // Tier 1: trailing TailCompletion hints (strictly after Tier 0, capped at 2-3 rows).
    if max_tail_hints > 0 && out.len() < req.limit {
        let hint_refs: Vec<&Candidate> = hint_tail_pool.iter().map(|(c, _, _, _)| c).collect();
        let hint_trusted = collect_whole_trusted(req.lexicon, &hint_refs);
        let hint_ranked = score_t9_pool(
            &req,
            hint_tail_pool,
            &hint_trusted,
            &combined_ctx,
            &ctx_tokens,
            syllables,
            false,
        );
        let mut hint_order: Vec<usize> = (0..hint_ranked.len()).collect();
        hint_order.sort_by(|&a, &b| {
            hint_ranked[a]
                .unknown_chars
                .cmp(&hint_ranked[b].unknown_chars)
                .then_with(|| hint_ranked[b].final_score.total_cmp(&hint_ranked[a].final_score))
                .then_with(|| a.cmp(&b))
        });
        let mut hints_pushed = 0_usize;
        for idx in hint_order {
            if hints_pushed >= max_tail_hints || out.len() >= req.limit {
                break;
            }
            if push_full(&hint_ranked[idx], true, &mut out, &mut seen_terms) {
                hints_pushed += 1;
            }
        }
    }

    // Tier 2: partial multi-character prefix words aligned with Top-1 first, then strong
    // other-reading words (>= 10_000), then leading single characters, then any remaining
    // trusted prefixes if slots remain.
    for (cand, consumed) in req.prefix_rows {
        if out.len() >= req.limit {
            break;
        }
        if *consumed < req.full_consumed_units
            && cand.term.chars().count() >= 2
            && top.candidate.term.starts_with(&cand.term)
            && seen_terms.insert(cand.term.clone())
        {
            out.push(T9RankedCandidate {
                candidate: cand.clone(),
                consumed_units: *consumed,
                is_tail_completion: false,
            });
        }
    }
    for (cand, consumed) in req.prefix_rows {
        if out.len() >= req.limit {
            break;
        }
        if *consumed < req.full_consumed_units
            && cand.term.chars().count() >= 2
            && cand.source_role.is_trusted()
            && cand.weight >= 10_000.0
            && seen_terms.insert(cand.term.clone())
        {
            out.push(T9RankedCandidate {
                candidate: cand.clone(),
                consumed_units: *consumed,
                is_tail_completion: false,
            });
        }
    }
    for (cand, consumed) in req.prefix_rows {
        if out.len() >= req.limit {
            break;
        }
        if *consumed < req.full_consumed_units
            && cand.term.chars().count() == 1
            && seen_terms.insert(cand.term.clone())
        {
            out.push(T9RankedCandidate {
                candidate: cand.clone(),
                consumed_units: *consumed,
                is_tail_completion: false,
            });
        }
    }
    for (cand, consumed) in req.prefix_rows {
        if out.len() >= req.limit {
            break;
        }
        if *consumed < req.full_consumed_units
            && cand.source_role.is_trusted()
            && seen_terms.insert(cand.term.clone())
        {
            out.push(T9RankedCandidate {
                candidate: cand.clone(),
                consumed_units: *consumed,
                is_tail_completion: false,
            });
        }
    }

    out.truncate(req.limit);
    Ok(out)
}

/// Backwards-compatible wrapper returning `(Candidate, consumed_units)` tuples.
pub fn rank_t9_and_format(req: T9EngineRequest<'_>) -> io::Result<Vec<(Candidate, usize)>> {
    Ok(rank_t9_candidates(req)?
        .into_iter()
        .map(|row| (row.candidate, row.consumed_units))
        .collect())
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
            path_priors: &t9.path_priors,
            path_is_tail: &t9.path_is_tail,
            has_exact_paths: t9.has_exact_paths,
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
            path_priors: &t9.path_priors,
            path_is_tail: &t9.path_is_tail,
            has_exact_paths: t9.has_exact_paths,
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
            path_priors: &t9.path_priors,
            path_is_tail: &t9.path_is_tail,
            has_exact_paths: t9.has_exact_paths,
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
            path_priors: &t9.path_priors,
            path_is_tail: &t9.path_is_tail,
            has_exact_paths: t9.has_exact_paths,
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

    #[test]
    fn t9_engine_enforces_three_tiers_tail_promotion_and_fair_multireading_ranking() {
        // 1) Three-tier isolation + fair multi-reading ranking using path_priors + char_lp
        //    (without a bogus single-reading rank0 moat, plus stranded filtering on Primary).
        let entries = vec![
            SourceEntry { term: "甲".into(), pinyin: "pu".into(), weight: 50_000.0 },
            SourceEntry { term: "乙".into(), pinyin: "ji".into(), weight: 50_000.0 },
            SourceEntry { term: "丙".into(), pinyin: "da".into(), weight: 500_000.0 },
            SourceEntry { term: "甲乙".into(), pinyin: "pu ji".into(), weight: 250_000.0 },
            SourceEntry { term: "丁".into(), pinyin: "qu".into(), weight: 400_000.0 },
            SourceEntry { term: "戊".into(), pinyin: "li".into(), weight: 100_000.0 },
            SourceEntry { term: "己".into(), pinyin: "fa".into(), weight: 100_000.0 },
            SourceEntry { term: "戊己".into(), pinyin: "li fa".into(), weight: 180_000.0 },
            // Very high-weight TailCompletion word (extra digit).
            SourceEntry { term: "甲乙庚".into(), pinyin: "pu ji dao".into(), weight: 900_000.0 },
            SourceEntry { term: "庚".into(), pinyin: "dao".into(), weight: 50_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("甲乙".into(), 0.05, 0.5),
                ("丙".into(), 0.01, 0.5),
                ("丁".into(), 0.05, 0.5),
                ("戊己".into(), 0.05, 0.5),
                ("甲乙庚".into(), 0.1, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('甲', 0.05, 0.5),
                ('乙', 0.05, 0.5),
                ('丙', 0.05, 0.5),
                ('丁', 0.05, 0.5),
                ('戊', 0.05, 0.5),
                ('己', 0.05, 0.5),
                ('庚', 0.05, 0.5),
            ],
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 3, 0.5, 0.2),
                (3, 4, 0.01, 0.8),
                (5, 6, 0.7, 0.2),
                (6, 7, 0.7, 0.2),
            ],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let t9 = decoder
            .resolve_t9(&lexicon, &[], "785432", 16, 16, T9Weights::default())
            .unwrap();
        let baseline = t9.resolution.as_ref().unwrap();
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), 6))
            .collect();
        let personal = HashSet::new();

        let ranked = rank_t9_candidates(T9EngineRequest {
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
            path_priors: &t9.path_priors,
            path_is_tail: &t9.path_is_tail,
            has_exact_paths: t9.has_exact_paths,
            full_consumed_units: 6,
            limit: 12,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();

        assert_eq!(ranked[0].candidate.term, "丁戊己", "ranked={ranked:?}");
        assert!(!ranked[0].is_tail_completion);
        let first_tail = ranked
            .iter()
            .position(|r| r.is_tail_completion)
            .expect("tail hint present");
        let first_prefix = ranked
            .iter()
            .position(|r| r.consumed_units < 6)
            .expect("prefix present");
        let last_exact = ranked
            .iter()
            .rposition(|r| !r.is_tail_completion && r.consumed_units == 6)
            .expect("exact present");
        assert!(last_exact < first_tail, "Tier 0 must precede Tier 1: {ranked:?}");
        assert!(first_tail < first_prefix, "Tier 1 must precede Tier 2: {ranked:?}");
        assert!(ranked.iter().filter(|r| r.is_tail_completion).count() <= 3);

        // locks_first keeps baseline rank 0 on top when explicitly locked.
        let locked_top_term = baseline_rows[0].0.term.clone();
        let locked = rank_t9_candidates(T9EngineRequest {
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
            path_priors: &t9.path_priors,
            path_is_tail: &t9.path_is_tail,
            has_exact_paths: t9.has_exact_paths,
            full_consumed_units: 6,
            limit: 12,
            weights: EngineWeights::default(),
            locks_first: true,
        })
        .unwrap();
        assert_eq!(locked[0].candidate.term, locked_top_term);

        // 2) When has_exact_paths == false (only tail path `ma nong` for `62666`), Tier 1 promotes to Top-1.
        let tail_only_lex = Lexicon::from_bytes(
            encode(&[
                SourceEntry { term: "码".into(), pinyin: "ma".into(), weight: 1_000.0 },
                SourceEntry { term: "农".into(), pinyin: "nong".into(), weight: 1_000.0 },
                SourceEntry { term: "码农".into(), pinyin: "ma nong".into(), weight: 50_000.0 },
            ])
            .unwrap(),
        )
        .unwrap();
        let t9_tail = decoder
            .resolve_t9(&tail_only_lex, &[], "62666", 8, 16, T9Weights::default())
            .unwrap();
        assert!(!t9_tail.has_exact_paths);
        let tail_base = t9_tail.resolution.as_ref().unwrap();
        let tail_rows: Vec<(Candidate, usize)> = tail_base
            .candidates
            .iter()
            .map(|c| (c.clone(), 5))
            .collect();
        let promoted = rank_t9_candidates(T9EngineRequest {
            lexicon: &tail_only_lex,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal,
            context: "",
            converted_prefix: "",
            baseline: tail_base,
            recall_candidates: &t9_tail.recall_candidates,
            baseline_rows: &tail_rows,
            prefix_rows: &t9_tail.prefix_candidates,
            path_penalties: &t9_tail.path_penalties,
            path_priors: &t9_tail.path_priors,
            path_is_tail: &t9_tail.path_is_tail,
            has_exact_paths: t9_tail.has_exact_paths,
            full_consumed_units: 5,
            limit: 8,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();
        assert_eq!(promoted[0].candidate.term, "码农");
        assert!(promoted[0].is_tail_completion);
    }

    #[test]
    fn t9_engine_zombie_placeholder_competing_fluency_filter_and_prefix_priority() {
        let entries = vec![
            SourceEntry { term: "新".into(), pinyin: "xin".into(), weight: 220_000.0 },
            SourceEntry { term: "音".into(), pinyin: "yin".into(), weight: 180_000.0 },
            SourceEntry { term: "因".into(), pinyin: "yin".into(), weight: 190_000.0 },
            SourceEntry { term: "输".into(), pinyin: "shu".into(), weight: 40_000.0 },
            SourceEntry { term: "入".into(), pinyin: "ru".into(), weight: 60_000.0 },
            SourceEntry { term: "法".into(), pinyin: "fa".into(), weight: 200_000.0 },
            SourceEntry { term: "大".into(), pinyin: "da".into(), weight: 500_000.0 },
            SourceEntry { term: "输入法".into(), pinyin: "shu ru fa".into(), weight: 90_000.0 },
            SourceEntry { term: "新输入".into(), pinyin: "xin shu ru".into(), weight: 20_000.0 },
            SourceEntry { term: "因输".into(), pinyin: "yin shu".into(), weight: 2_000.0 },
            // Zombie low-weight 4-char whole entry: multi-word `新|输入法` must replace it.
            SourceEntry { term: "新输入法".into(), pinyin: "xin shu ru fa".into(), weight: 100.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("新".into(), 0.04, 0.5),
                ("音".into(), 0.02, 0.5),
                ("输入法".into(), 0.05, 0.5),
                ("新输入".into(), 0.005, 0.5),
                ("大".into(), 0.05, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('新', 0.05, 0.5),
                ('音', 0.04, 0.5),
                ('输', 0.04, 0.5),
                ('入', 0.04, 0.5),
                ('法', 0.05, 0.5),
                ('大', 0.05, 0.5),
            ],
            word_bigrams: vec![(2, 4, 0.45, 0.2)],
            word_trigrams: vec![],
            // Strong `新->输->入->法`, weak `入->大` so `新输入大` hits the competing-reading cliff.
            char_bigrams: vec![
                (2, 4, 0.40, 0.2),
                (3, 4, 0.15, 0.4),
                (4, 5, 0.80, 0.2),
                (5, 6, 0.85, 0.2),
                (5, 7, 0.002, 0.9),
            ],
            char_trigrams: vec![(4, 5, 6, 0.90)],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let t9 = decoder
            .resolve_t9(&lex, &[], "9467487832", 16, 16, T9Weights::default())
            .unwrap();
        let baseline = t9.resolution.as_ref().unwrap();
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), 10))
            .collect();
        let personal = HashSet::new();

        let ranked = rank_t9_candidates(T9EngineRequest {
            lexicon: &lex,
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
            path_priors: &t9.path_priors,
            path_is_tail: &t9.path_is_tail,
            has_exact_paths: t9.has_exact_paths,
            full_consumed_units: 10,
            limit: 12,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();

        assert_eq!(ranked[0].candidate.term, "新输入法", "ranked={ranked:?}");
        assert!(
            !ranked.iter().any(|r| r.candidate.term == "新输入大"),
            "low-fluency competing-reading `新输入大` must be filtered: {ranked:?}"
        );
        let pos_xinshuru = ranked
            .iter()
            .position(|r| r.candidate.term == "新输入")
            .expect("top-aligned prefix `新输入` must appear");
        let pos_xin = ranked
            .iter()
            .position(|r| r.candidate.term == "新")
            .expect("leading single char `新` must appear");
        assert!(pos_xinshuru < pos_xin, "top-aligned prefix must precede single char");
        if let Some(pos_yinshu) = ranked.iter().position(|r| r.candidate.term == "因输") {
            assert!(
                pos_yinshu > pos_xin,
                "mid-weight other-reading prefix `因输` must not precede single chars: {ranked:?}"
            );
        }
    }

    #[test]
    fn t9_engine_negation_locative_shang_guard_prefers_vshang_over_lianshang() {
        let entries = vec![
            SourceEntry { term: "没".into(), pinyin: "mei".into(), weight: 500_000.0 },
            SourceEntry { term: "脸".into(), pinyin: "lian".into(), weight: 200_000.0 },
            SourceEntry { term: "连".into(), pinyin: "lian".into(), weight: 180_000.0 },
            SourceEntry { term: "上".into(), pinyin: "shang".into(), weight: 600_000.0 },
            SourceEntry { term: "脸上".into(), pinyin: "lian shang".into(), weight: 180_000.0 },
            SourceEntry { term: "连上".into(), pinyin: "lian shang".into(), weight: 35_000.0 },
            SourceEntry { term: "没脸".into(), pinyin: "mei lian".into(), weight: 40_000.0 },
            SourceEntry { term: "没连上".into(), pinyin: "mei lian shang".into(), weight: 5_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("没".into(), 0.05, 0.5),
                ("脸上".into(), 0.05, 0.5),
                ("连上".into(), 0.01, 0.5),
                ("没连上".into(), 0.005, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('没', 0.06, 0.5),
                ('脸', 0.05, 0.5),
                ('连', 0.04, 0.5),
                ('上', 0.06, 0.5),
            ],
            word_bigrams: vec![],
            word_trigrams: vec![],
            // Deliberate double-overlap hallucination: `没->脸` and `脸->上` both strong!
            char_bigrams: vec![
                (2, 3, 0.70, 0.2),
                (3, 5, 0.85, 0.2),
                (2, 4, 0.05, 0.5),
                (4, 5, 0.15, 0.4),
            ],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let t9 = decoder
            .resolve_t9(&lex, &[], "634542674264", 16, 16, T9Weights::default())
            .unwrap();
        let baseline = t9.resolution.as_ref().unwrap();
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), 12))
            .collect();
        let personal = HashSet::new();

        let ranked = rank_t9_candidates(T9EngineRequest {
            lexicon: &lex,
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
            path_priors: &t9.path_priors,
            path_is_tail: &t9.path_is_tail,
            has_exact_paths: t9.has_exact_paths,
            full_consumed_units: 12,
            limit: 10,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();

        assert_eq!(ranked[0].candidate.term, "没连上", "ranked={ranked:?}");
        assert!(
            !ranked.iter().any(|r| r.candidate.term == "没脸上"),
            "ungrammatical `没脸上` chimera must be filtered out: {ranked:?}"
        );
    }

    #[test]
    fn t9_engine_structure_aware_filter_drops_lower_cov_noise_and_keeps_full_cov_alt() {
        // 1. Lower-coverage competing-reading noise (`喜欢神热点` 4/5) is dropped behind full-coverage
        //    `喜欢深色调` (5/5) even with `neural: None` (real Android local T9 path).
        let entries = vec![
            SourceEntry { term: "喜欢".into(), pinyin: "xi huan".into(), weight: 800_000.0 },
            SourceEntry { term: "深色调".into(), pinyin: "shen se diao".into(), weight: 50_000.0 },
            SourceEntry { term: "神".into(), pinyin: "shen".into(), weight: 300_000.0 },
            SourceEntry { term: "热点".into(), pinyin: "re dian".into(), weight: 300_000.0 },
            SourceEntry { term: "可我".into(), pinyin: "ke wo".into(), weight: 40_000.0 },
            SourceEntry { term: "了我".into(), pinyin: "le wo".into(), weight: 80_000.0 },
            SourceEntry { term: "没连上".into(), pinyin: "mei lian shang".into(), weight: 35_000.0 },
            SourceEntry { term: "没见上".into(), pinyin: "mei jian shang".into(), weight: 80_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("喜欢".into(), 0.05, 0.5),
                ("深色调".into(), 0.03, 0.5),
                ("神".into(), 0.03, 0.5),
                ("热点".into(), 0.04, 0.5),
                ("可我".into(), 0.02, 0.5),
                ("了我".into(), 0.03, 0.5),
                ("没连上".into(), 0.02, 0.5),
                ("没见上".into(), 0.04, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('喜', 0.05, 0.5),
                ('欢', 0.05, 0.5),
                ('深', 0.05, 0.5),
                ('色', 0.05, 0.5),
                ('调', 0.05, 0.5),
                ('神', 0.01, 0.5),
                ('热', 0.01, 0.5),
                ('点', 0.01, 0.5),
                ('可', 0.04, 0.5),
                ('了', 0.05, 0.5),
                ('我', 0.06, 0.5),
                ('没', 0.06, 0.5),
                ('连', 0.01, 0.5),
                ('见', 0.05, 0.5),
                ('上', 0.06, 0.5),
            ],
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 3, 0.85, 0.2),
                (3, 4, 0.40, 0.3),
                (4, 5, 0.80, 0.2),
                (5, 6, 0.70, 0.2),
                (11, 12, 0.65, 0.2),
                (12, 13, 0.65, 0.2),
                (13, 15, 0.65, 0.2),
                (15, 16, 0.65, 0.2),
                (10, 12, 0.15, 0.4),
                (13, 14, 0.05, 0.5),
                (14, 16, 0.10, 0.5),
            ],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let personal = HashSet::new();

        // Part A: `喜欢深色调` (5/5) suppresses lower-coverage competing-reading `喜欢神热点` (4/5).
        let c_good = Candidate {
            stable_id: 1,
            term: "喜欢深色调".into(),
            pinyin: "xi huan shen se diao".into(),
            weight: 18.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: ime_lexicon::LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 5,
                total_syllables: 5,
            },
            terms: vec!["喜欢".into(), "深色调".into()],
            term_pinyin: vec!["xi huan".into(), "shen se diao".into()],
        };
        let c_noise = Candidate {
            stable_id: 2,
            term: "喜欢神热点".into(),
            pinyin: "xi huan shen re dian".into(),
            weight: 16.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: ime_lexicon::LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 4,
                total_syllables: 5,
            },
            terms: vec!["喜欢".into(), "神".into(), "热点".into()],
            term_pinyin: vec!["xi huan".into(), "shen".into(), "re dian".into()],
        };
        let base_a = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 16,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_good.clone(), c_noise.clone()],
        };
        let rows_a = vec![(c_good, 16), (c_noise, 16)];
        let pen_a = BTreeMap::from([
            ("xi huan shen se diao".into(), 0.0),
            ("xi huan shen re dian".into(), 0.0),
        ]);
        let pri_a = BTreeMap::from([
            ("xi huan shen se diao".into(), -5.0),
            ("xi huan shen re dian".into(), -5.0),
        ]);
        let tail_a = BTreeMap::from([
            ("xi huan shen se diao".into(), false),
            ("xi huan shen re dian".into(), false),
        ]);
        let ranked_a = rank_t9_candidates(T9EngineRequest {
            lexicon: &lex,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal,
            context: "",
            converted_prefix: "",
            baseline: &base_a,
            recall_candidates: &[],
            baseline_rows: &rows_a,
            prefix_rows: &[],
            path_penalties: &pen_a,
            path_priors: &pri_a,
            path_is_tail: &tail_a,
            has_exact_paths: true,
            full_consumed_units: 16,
            limit: 10,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();
        assert_eq!(ranked_a[0].candidate.term, "喜欢深色调");
        assert!(
            !ranked_a.iter().any(|r| r.candidate.term == "喜欢神热点"),
            "lower-coverage competing-reading noise must be filtered: {ranked_a:?}"
        );

        // Part B: full-coverage competing-reading `可我没连上` (5/5) must NOT be deleted behind
        // `了我没见上` (5/5) even when its `char_lp` is lower!
        let c_jian = Candidate {
            stable_id: 3,
            term: "了我没见上".into(),
            pinyin: "le wo mei jian shang".into(),
            weight: 19.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: ime_lexicon::LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 5,
                total_syllables: 5,
            },
            terms: vec!["了我".into(), "没见上".into()],
            term_pinyin: vec!["le wo".into(), "mei jian shang".into()],
        };
        let c_lian = Candidate {
            stable_id: 4,
            term: "可我没连上".into(),
            pinyin: "ke wo mei lian shang".into(),
            weight: 18.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: ime_lexicon::LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 5,
                total_syllables: 5,
            },
            terms: vec!["可我".into(), "没连上".into()],
            term_pinyin: vec!["ke wo".into(), "mei lian shang".into()],
        };
        let base_b = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 16,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_jian.clone(), c_lian.clone()],
        };
        let rows_b = vec![(c_jian, 16), (c_lian, 16)];
        let pen_b = BTreeMap::from([
            ("le wo mei jian shang".into(), 0.0),
            ("ke wo mei lian shang".into(), 0.0),
        ]);
        let pri_b = BTreeMap::from([
            ("le wo mei jian shang".into(), -5.0),
            ("ke wo mei lian shang".into(), -5.0),
        ]);
        let tail_b = BTreeMap::from([
            ("le wo mei jian shang".into(), false),
            ("ke wo mei lian shang".into(), false),
        ]);
        let ranked_b = rank_t9_candidates(T9EngineRequest {
            lexicon: &lex,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal,
            context: "",
            converted_prefix: "",
            baseline: &base_b,
            recall_candidates: &[],
            baseline_rows: &rows_b,
            prefix_rows: &[],
            path_penalties: &pen_b,
            path_priors: &pri_b,
            path_is_tail: &tail_b,
            has_exact_paths: true,
            full_consumed_units: 16,
            limit: 10,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();
        assert!(
            ranked_b.iter().any(|r| r.candidate.term == "可我没连上"),
            "full-coverage competing-reading phrase `可我没连上` must be preserved: {ranked_b:?}"
        );
    }
}
