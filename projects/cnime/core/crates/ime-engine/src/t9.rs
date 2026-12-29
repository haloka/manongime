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
    CandidateSource, EngineWeights, NeuralClosureMode, NeuralLanguageModel, RankedCandidate,
    Stage1Hints, context_has_han_tail, decode_result_to_candidate, ends_stranded,
    ends_stranded_with_lm, han, representation_score_cached, run_neural_tree_with_hints,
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
    pub path_raw_ends: &'a BTreeMap<String, Vec<usize>>,
    pub locked_syllable_count: usize,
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
    weight_cache: HashMap<(String, String), Option<f32>>,
    trusted_weight_cache: HashMap<(String, String), Option<f32>>,
    processed_raw: HashSet<(String, String, Vec<String>, Vec<String>)>,
}

fn is_t9_modal_or_struct_tail(ch: char) -> bool {
    matches!(
        ch,
        '了' | '吗' | '呢' | '吧' | '啊' | '呀' | '哦' | '嘛' | '啦' | '的' | '地' | '得' | '着'
            | '过' | '们' | '儿'
    )
}

fn is_t9_dangling_content_tail(terms: &[String]) -> bool {
    terms.len() >= 2
        && terms[..terms.len() - 1]
            .iter()
            .any(|t| t.chars().count() >= 2)
        && terms.last().is_some_and(|last| {
            let mut cs = last.chars();
            matches!((cs.next(), cs.next()), (Some(ch), None) if !is_t9_modal_or_struct_tail(ch))
        })
}

fn cached_t9_trusted_weight(
    lexicon: &Lexicon,
    term: &str,
    reading: &str,
    cache: &mut HashMap<(String, String), Option<f32>>,
) -> io::Result<Option<f32>> {
    let key = (term.to_owned(), reading.to_owned());
    if let Some(&hit) = cache.get(&key) {
        return Ok(hit);
    }
    let val = lexicon.trusted_term_weight(term, reading)?;
    cache.insert(key, val);
    Ok(val)
}

fn insert_t9_pool_cand(
    ctx: &mut T9PoolContext<'_>,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    cand: Candidate,
    source: CandidateSource,
    primary_rank: Option<usize>,
) -> io::Result<()> {
    if cand.term.is_empty() || !cand.term.chars().all(han) {
        return Ok(());
    }
    let raw_key = (
        cand.term.clone(),
        cand.pinyin.clone(),
        cand.terms.clone(),
        cand.term_pinyin.clone(),
    );
    if !ctx.processed_raw.insert(raw_key)
        && source != CandidateSource::Primary
        && primary_rank.is_none()
    {
        return Ok(());
    }
    let mut cand = cand;
    let (mut base_lex, has_lex_repr) = match representation_score_cached(
        ctx.lexicon,
        &cand,
        ctx.min_syls,
        &mut ctx.weight_cache,
    )? {
        Some(score) => (score, true),
        None if source == CandidateSource::Primary && primary_rank.is_some() => {
            ((cand.base_log_score() as f32).clamp(-50.0, 50.0), false)
        }
        None => return Ok(()),
    };
    // Upgrade low-weight `>=3`-syllable whole-entry placeholders (e.g. `新输入法 w=100.0`) to
    // their strongest clean non-stranded 2-term decomposition (`["新", "输入法"]`) when the
    // decomposition scores higher in the lexicon, so zombie placeholders never drag a valid
    // phrase behind competing T9 readings (`音输入法`).
    if has_lex_repr && cand.terms.len() == 1 {
        let mut best_upgrade: Option<(Candidate, f32)> = None;
        {
            let chars: Vec<char> = cand.term.chars().collect();
            let syls: Vec<&str> = cand.pinyin.split_ascii_whitespace().collect();
            if chars.len() >= 3
                && chars.len() == syls.len()
                && cached_t9_term_weight(
                    ctx.lexicon,
                    &cand.term,
                    &cand.pinyin,
                    &mut ctx.weight_cache,
                )?
                .is_some_and(|w| w <= 250.0)
            {
                for split in 1..=(chars.len() - 2) {
                    let left_t: String = chars[..split].iter().collect();
                    let right_t: String = chars[split..].iter().collect();
                    let left_r = syls[..split].join(" ");
                    let right_r = syls[split..].join(" ");
                    let split_terms = [left_t, right_t];
                    let split_readings = [left_r, right_r];
                    if let Ok(Some(rebuilt)) = ctx
                        .lexicon
                        .compose_exact_path_with_min_syls(&split_terms, &split_readings, ctx.min_syls)
                        && let Some(rebuilt_lex) = representation_score_cached(
                            ctx.lexicon,
                            &rebuilt,
                            ctx.min_syls,
                            &mut ctx.weight_cache,
                        )?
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
    // Coalesce adjacent fragmented terms into attested `Trusted` multi-syllable lexicon words
    // (e.g. `["习惯", "深", "色调"]` -> `["习惯", "深色调"]`, `["博", "物", "之间"]` -> `["博物", "之间"]`,
    // `["暗", "物质", "见"]` -> `["暗物质", "见"]`) whenever the coalesced segmentation scores
    // strictly higher in the lexicon without introducing a stranded or newly-dangling tail.
    // Uses cached lexical scoring directly so unrelated edges never block valid merges and
    // `RecallOnly` entries can never escalate to trusted whole-entry status.
    if has_lex_repr && cand.terms.len() >= 2 && cand.terms.len() == cand.term_pinyin.len() {
        for _ in 0..4 {
            let n_terms = cand.terms.len();
            if n_terms < 2 || n_terms != cand.term_pinyin.len() {
                break;
            }
            let was_stranded = ends_stranded(&cand.terms);
            let was_dangling = is_t9_dangling_content_tail(&cand.terms);
            // `(merged_terms, merged_readings, lex_score, now_dangling)`
            let mut best_merge: Option<(Vec<String>, Vec<String>, f32, bool)> = None;
            for i in 0..(n_terms - 1) {
                let mut span_syls = cand.term_pinyin[i].split_ascii_whitespace().count();
                for j in (i + 2)..=n_terms.min(i + 4) {
                    span_syls += cand.term_pinyin[j - 1].split_ascii_whitespace().count();
                    if span_syls > 4 {
                        break;
                    }
                    let joined_term = cand.terms[i..j].concat();
                    let joined_py = cand.term_pinyin[i..j].join(" ");
                    if !cached_t9_trusted_weight(
                        ctx.lexicon,
                        &joined_term,
                        &joined_py,
                        &mut ctx.trusted_weight_cache,
                    )?
                    .is_some_and(|w| w >= 250.0)
                    {
                        continue;
                    }
                    let mut merged_terms = Vec::with_capacity(n_terms - (j - i) + 1);
                    let mut merged_readings = Vec::with_capacity(n_terms - (j - i) + 1);
                    merged_terms.extend_from_slice(&cand.terms[..i]);
                    merged_terms.push(joined_term);
                    merged_terms.extend_from_slice(&cand.terms[j..]);
                    if !was_stranded && ends_stranded(&merged_terms) {
                        continue;
                    }
                    let now_dangling =
                        merged_terms.len() >= 2 && is_t9_dangling_content_tail(&merged_terms);
                    if !was_dangling && now_dangling {
                        continue;
                    }
                    merged_readings.extend_from_slice(&cand.term_pinyin[..i]);
                    merged_readings.push(joined_py);
                    merged_readings.extend_from_slice(&cand.term_pinyin[j..]);
                    let rebuilt_lex = ctx.lexicon.path_lexical_score_with(
                        &merged_terms,
                        &merged_readings,
                        ctx.min_syls,
                        |term, reading| {
                            cached_t9_term_weight(ctx.lexicon, term, reading, &mut ctx.weight_cache)
                        },
                    )?;
                    if let Some(rebuilt_lex) = rebuilt_lex
                        && rebuilt_lex > base_lex
                    {
                        let better = match &best_merge {
                            None => true,
                            Some((_, _, best_lex, best_dangling)) => {
                                // Prefer a merge that clears a dangling tail over one that leaves
                                // a dangling tail; break ties by higher lexical score.
                                (!now_dangling && *best_dangling)
                                    || (now_dangling == *best_dangling && rebuilt_lex > *best_lex)
                            }
                        };
                        if better {
                            best_merge =
                                Some((merged_terms, merged_readings, rebuilt_lex, now_dangling));
                        }
                    }
                }
            }
            if let Some((merged_terms, merged_readings, rebuilt_lex, _)) = best_merge {
                let covered: usize = merged_readings
                    .iter()
                    .map(|r| r.split_ascii_whitespace().count())
                    .filter(|&cnt| cnt >= 2)
                    .sum();
                cand.terms = merged_terms;
                cand.term_pinyin = merged_readings;
                cand.lexical_coverage.covered_syllables = covered;
                cand.weight = rebuilt_lex;
                if cand.terms.len() == 1 {
                    cand.source_role = ime_lexicon::LexiconLayerRole::Trusted;
                }
                base_lex = rebuilt_lex;
            } else {
                break;
            }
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
        let existing_dangling = is_t9_dangling_content_tail(&pool[existing_idx].0.terms);
        let cand_dangling = is_t9_dangling_content_tail(&cand.terms);
        let existing_cov = pool[existing_idx].0.lexical_coverage.covered_syllables;
        let cand_cov = cand.lexical_coverage.covered_syllables;
        let upgrade_from_dangling =
            same_py && existing_dangling && !cand_dangling && cand_cov >= existing_cov;
        let block_downgrade_to_dangling =
            same_py && !existing_dangling && cand_dangling && cand_cov <= existing_cov;
        let upgrade_struct = upgrade_from_stranded || upgrade_from_dangling;
        let block_struct = block_downgrade_to_stranded || block_downgrade_to_dangling;
        if upgrade_struct || (!block_struct && lex_score > pool[existing_idx].3) {
            let best_lex = lex_score.max(pool[existing_idx].3);
            let mut merged = cand;
            if same_py {
                merged.lexical_coverage.covered_syllables =
                    merged.lexical_coverage.covered_syllables.max(existing_cov);
            }
            pool[existing_idx] = (merged, keep_source, keep_rank, best_lex);
        } else {
            if same_py {
                pool[existing_idx].0.lexical_coverage.covered_syllables =
                    existing_cov.max(cand_cov);
            }
            if block_struct {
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

fn is_interior_function_char(ch: char) -> bool {
    matches!(
        ch,
        '的' | '地' | '得' | '了' | '着' | '过' | '和' | '与' | '及' | '或' | '而' | '但'
            | '却' | '也' | '都' | '就' | '才' | '又' | '再' | '还' | '不' | '没' | '别'
            | '在' | '从' | '向' | '到' | '把' | '被' | '让' | '给' | '为' | '对' | '于'
            | '以' | '是' | '有' | '无' | '这' | '那' | '哪' | '我' | '你' | '他' | '她'
            | '它' | '谁' | '啥' | '么' | '能' | '会' | '要' | '想' | '可' | '敢' | '肯'
            | '该' | '应' | '须' | '里' | '上' | '下' | '中' | '内' | '外' | '前' | '后'
            | '很' | '最' | '更' | '太' | '挺' | '极' | '只' | '仅' | '已' | '正' | '刚'
            | '先' | '常' | '总' | '仍' | '并' | '且' | '则' | '便' | '即' | '若' | '如'
            | '虽' | '连' | '跟' | '比' | '按' | '照' | '往' | '朝' | '离' | '由' | '将'
            | '用' | '拿' | '各' | '每' | '某' | '全' | '半' | '一' | '两' | '几'
    )
}

/// Detects an interior single-character content token `L (>=2) | u (1) | R (>=2)` that is
/// detached on BOTH sides by signed word/char transition PMI and char-LM continuation (using
/// true MKN bigram `P(v0 | u)` without `<BOS>` contamination). Used strictly as a lower-coverage
/// filter signal behind a full-coverage anchor, never as an unconditional score penalty.
fn has_double_detached_interior_single_char(
    hybrid_lm: &HybridLanguageModel,
    cand: &Candidate,
) -> bool {
    if cand.terms.len() < 3 || cand.terms.len() != cand.term_pinyin.len() {
        return false;
    }
    for i in 1..(cand.terms.len() - 1) {
        let prev = &cand.terms[i - 1];
        let u = &cand.terms[i];
        let v = &cand.terms[i + 1];
        if prev.chars().count() < 2 || u.chars().count() != 1 || v.chars().count() < 2 {
            continue;
        }
        let u_syls = cand.term_pinyin[i].split_ascii_whitespace().count();
        let v_syls = cand.term_pinyin[i + 1].split_ascii_whitespace().count();
        if u_syls != 1 || v_syls < 2 {
            continue;
        }
        let Some(u_ch) = u.chars().next() else {
            continue;
        };
        if is_interior_function_char(u_ch) {
            continue;
        }
        let Some(v_first) = v.chars().next() else {
            continue;
        };
        let prev2 = (i >= 2).then(|| cand.terms[i - 2].as_str());
        let wb_l = ime_lexicon::WordTransitionModel::transition_score(
            hybrid_lm,
            prev2,
            Some(prev),
            u,
        );
        let wb_r = ime_lexicon::WordTransitionModel::transition_score(
            hybrid_lm,
            Some(prev),
            Some(u),
            v,
        );
        if wb_l <= -0.30 && wb_r <= -0.30 && (wb_l + wb_r) <= -1.30 {
            let (lp_in, unk_in) = hybrid_lm.char_continuation_score(prev, u);
            let mut v0_buf = [0_u8; 4];
            let v0_str: &str = v_first.encode_utf8(&mut v0_buf);
            let mut prev_u = String::with_capacity(8);
            if let Some(p_last) = prev.chars().next_back() {
                prev_u.push(p_last);
            }
            prev_u.push(u_ch);
            let (lp_out, unk_out) = hybrid_lm.char_continuation_score(&prev_u, v0_str);
            let Some(lp_u_v0) = hybrid_lm.char_bigram_log_prob(u_ch, v_first) else {
                continue;
            };
            if !unk_in && !unk_out && lp_in < -7.5 && lp_out < -7.5 && lp_u_v0 < -7.5 {
                return true;
            }
        }
    }
    false
}

fn cached_t9_term_weight(
    lexicon: &Lexicon,
    term: &str,
    reading: &str,
    cache: &mut HashMap<(String, String), Option<f32>>,
) -> io::Result<Option<f32>> {
    let key = (term.to_owned(), reading.to_owned());
    if let Some(&hit) = cache.get(&key) {
        return Ok(hit);
    }
    let val = lexicon.term_weight(term, reading)?;
    cache.insert(key, val);
    Ok(val)
}

#[cfg(test)]
fn score_t9_pool(
    req: &T9EngineRequest<'_>,
    pool: Vec<(Candidate, CandidateSource, Option<usize>, f32)>,
    whole_trusted: &HashMap<(String, String), bool>,
    combined_ctx: &str,
    ctx_tokens: &[String],
    syllables: usize,
    held_by_dictionary: bool,
) -> (Vec<RankedCandidate>, Vec<f32>) {
    let mut weight_cache = HashMap::<(String, String), Option<f32>>::new();
    score_t9_pool_with_cache(
        req,
        pool,
        whole_trusted,
        combined_ctx,
        ctx_tokens,
        syllables,
        held_by_dictionary,
        &Stage1Hints::default(),
        &mut weight_cache,
    )
}

#[allow(clippy::too_many_arguments)]
fn score_t9_pool_with_cache(
    req: &T9EngineRequest<'_>,
    pool: Vec<(Candidate, CandidateSource, Option<usize>, f32)>,
    whole_trusted: &HashMap<(String, String), bool>,
    combined_ctx: &str,
    ctx_tokens: &[String],
    syllables: usize,
    held_by_dictionary: bool,
    stage1_hints: &Stage1Hints,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
) -> (Vec<RankedCandidate>, Vec<f32>) {
    let (c1, c2) = req.hybrid_lm.char_context_state(combined_ctx);
    let (w1, w2) = req.hybrid_lm.word_context_state(combined_ctx);
    let mut vshang_cache = HashMap::<String, f32>::new();
    let mut span_peek_cache = HashMap::<String, Option<f32>>::new();
    let mut wan_cache = HashMap::<String, Option<(String, f32)>>::new();
    let mut delim_stem_cache = HashMap::<(String, String, bool), bool>::new();
    let mut precomputed_stage1 = Vec::<(f32, bool, f32, f32)>::with_capacity(pool.len());
    let needs_xia_pool_scores = pool.iter().any(|(cand, _, _, _)| cand.term.ends_with('下'));
    let mut pool_scores = if needs_xia_pool_scores {
        HashMap::<(String, String), (f32, f32, f32)>::with_capacity(pool.len())
    } else {
        HashMap::new()
    };
    let ctx_tail_han = combined_ctx.chars().next_back().filter(|&c| han(c));
    for (cand, _, _, lex_score) in &pool {
        let (char_lp, unknown_chars) = req.hybrid_lm.score_char_with_state(c1, c2, &cand.term);
        let mut suppress_pos_pmi = vec![false; cand.terms.len()];
        let mut single_into_multi_pen = 0.0_f32;
        if cand.terms.len() >= 2 && cand.terms.len() == cand.term_pinyin.len() {
            for i in 0..(cand.terms.len() - 1) {
                let u = &cand.terms[i];
                let v = &cand.terms[i + 1];
                let u_py = &cand.term_pinyin[i];
                let v_py = &cand.term_pinyin[i + 1];
                let u_syls = u_py.split_ascii_whitespace().count();
                let v_syls = v_py.split_ascii_whitespace().count();
                if u_syls + v_syls <= 4 {
                    let joined_term = format!("{u}{v}");
                    let joined_py = format!("{u_py} {v_py}");
                    if cached_t9_term_weight(req.lexicon, &joined_term, &joined_py, weight_cache)
                        .ok()
                        .flatten()
                        .is_some_and(|w| w >= 250.0)
                    {
                        suppress_pos_pmi[i + 1] = true;
                    }
                }
                if u_syls == 1
                    && v_syls >= 2
                    && u.chars().count() == 1
                    && v.chars().count() >= 2
                    && let Some(u_ch) = u.chars().next()
                    && let Some(v_first) = v.chars().next()
                    && let Some(v_first_syl) = v_py.split_ascii_whitespace().next()
                {
                    let prev_ch = if i > 0 {
                        cand.terms[i - 1].chars().next_back()
                    } else {
                        ctx_tail_han
                    };
                    let excess = req
                        .hybrid_lm
                        .unattested_single_into_multi_char_bigram_excess(prev_ch, u_ch, v);
                    if excess > 0.0 {
                        let cross_pair = format!("{u_ch}{v_first}");
                        let cross_py = format!("{u_py} {v_first_syl}");
                        let cross_w = cached_t9_term_weight(
                            req.lexicon,
                            &cross_pair,
                            &cross_py,
                            weight_cache,
                        )
                        .ok()
                        .flatten()
                        .unwrap_or(0.0);
                        if cross_w >= 10_000.0 {
                            let span_py = format!("{u_py} {v_py}");
                            let has_competing_span_word = if let Some(&cached) =
                                span_peek_cache.get(&span_py)
                            {
                                cached.is_some_and(|w| w >= 1_500.0)
                            } else {
                                let fetched = req
                                    .lexicon
                                    .peek_top_weight(&span_py)
                                    .ok()
                                    .flatten()
                                    .map(|(w, _)| w);
                                span_peek_cache.insert(span_py, fetched);
                                fetched.is_some_and(|w| w >= 1_500.0)
                            };
                            let u_dominated = req
                                .lexicon
                                .single_char_entry_weight(u_ch, u_py)
                                .ok()
                                .flatten()
                                .is_some_and(|(w_self, top1_w)| top1_w >= 2.0 * w_self.max(1.0));
                            if has_competing_span_word || u_dominated {
                                single_into_multi_pen += excess;
                            }
                        }
                    }
                }
            }
        }
        let word_pmi = req.hybrid_lm.score_word_pmi_cross_term_with_state(
            w1,
            w2,
            &cand.terms,
            &suppress_pos_pmi,
        );
        precomputed_stage1.push((char_lp, unknown_chars, word_pmi, single_into_multi_pen));
        if needs_xia_pool_scores && cand.term.ends_with('下') {
            pool_scores.insert(
                (cand.term.clone(), cand.pinyin.clone()),
                (*lex_score, char_lp, word_pmi),
            );
        }
    }
    let mut ranked = Vec::<RankedCandidate>::with_capacity(pool.len());
    let mut single_into_multi_pens = Vec::<f32>::with_capacity(pool.len());
    let mut zai_aspect_soft_penalized = Vec::<bool>::with_capacity(pool.len());

    for (
        (cand, source, primary_rank, lex_score),
        (char_lp, unknown_chars, word_pmi, single_into_multi_pen),
    ) in pool.into_iter().zip(precomputed_stage1)
    {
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
            weight_cache,
        )
        .unwrap_or((0.0, false));
        let (temp_pen, temp_chimera) = crate::past_temporal_prospective_clash_penalty(
            req.lexicon,
            &cand,
            &mut wan_cache,
        )
        .unwrap_or((0.0, false));
        let (zai_pen, zai_chimera) = crate::progressive_delimitative_and_cataphoric_xia_penalty(
            req.lexicon,
            req.hybrid_lm,
            &cand,
            lex_score,
            char_lp,
            word_pmi,
            req.weights.lm_weight,
            req.weights.collocation_weight,
            if req.neural.is_some() {
                req.weights.neural_weight
            } else {
                0.0
            },
            &pool_scores,
            (c1, c2),
            None,
            true,
            &mut delim_stem_cache,
            weight_cache,
        )
        .unwrap_or((0.0, false));
        let grammar_pen = neg_shang_pen + temp_pen + zai_pen + single_into_multi_pen;
        let stage1 = lex_score
            + req.weights.lm_weight * char_lp
            + req.weights.collocation_weight * word_pmi
            + syl_prior_term
            + whole_entry_bonus
            - grammar_pen;
        let is_personal = req.personal_term_ids.contains(&cand.stable_id);
        let covered_syllables = cand.lexical_coverage.covered_syllables;
        single_into_multi_pens.push(single_into_multi_pen);
        zai_aspect_soft_penalized.push(zai_pen > 0.0 && !zai_chimera);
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
            neural_evaluated: false,
            neural_closure: None,
            neural_eos: None,
            neural_closure_bonus: 0.0,
            user_score: 0.0,
            subword_user_score: 0.0,
            final_score: stage1,
            is_personal,
            has_whole_entry,
            chimera_penalized: neg_shang_chimera || temp_chimera || zai_chimera,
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
        run_neural_tree_with_hints(
            req.neural,
            combined_ctx,
            &mut ranked,
            &stage1_order,
            req.weights.neural_top_k,
            req.weights.neural_edge_budget,
            syllables,
            stage1_hints,
            NeuralClosureMode::None,
            1.0,
            1.0,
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
    if !held_by_dictionary && req.neural.is_some() {
        crate::apply_zai_twin_neural_prior_calibration(
            &mut ranked,
            &zai_aspect_soft_penalized,
            req.weights.neural_weight,
            combined_ctx.chars().any(han),
        );
    }

    (ranked, single_into_multi_pens)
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

fn has_attested_overlapping_tail(
    lexicon: &Lexicon,
    hybrid_lm: &HybridLanguageModel,
    cand: &Candidate,
    cache: &mut HashMap<(String, String), Option<f32>>,
) -> bool {
    let terms = &cand.terms;
    // Protect overlapping-morpheme compounds (e.g. `["喜欢", "淡妆", "容"]` where the tail
    // char of `prev` + `last` = `妆容` IS an attested lexicon word with strong local
    // continuation `>= -5.5`), while keeping unattested bound tails (`暗物质|见` where `质见`
    // is NOT a lexicon word) strictly filtered.
    if terms.len() >= 2
        && terms.len() == cand.term_pinyin.len()
        && let Some(last) = terms.last()
        && last.chars().count() == 1
        && let Some(prev) = terms.get(terms.len() - 2)
        && prev.chars().count() >= 2
        && let Some(prev_last_ch) = prev.chars().next_back()
        && let Some(prev_last_syl) = cand.term_pinyin[terms.len() - 2]
            .split_ascii_whitespace()
            .last()
        && let Some(last_syl) = cand.term_pinyin[terms.len() - 1]
            .split_ascii_whitespace()
            .next()
    {
        let overlap_word = format!("{prev_last_ch}{last}");
        let overlap_py = format!("{prev_last_syl} {last_syl}");
        let attested = cached_t9_term_weight(lexicon, &overlap_word, &overlap_py, cache)
            .ok()
            .flatten()
            .is_some_and(|w| w >= 1_000.0);
        if attested {
            let prefix = terms[..terms.len() - 1].concat();
            let (local_lp, unk) = hybrid_lm.char_continuation_score(&prefix, last);
            if !unk && local_lp >= -5.5 {
                return true;
            }
        }
    }
    false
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

    let mut pool_ctx = T9PoolContext {
        lexicon: req.lexicon,
        path_penalties: req.path_penalties,
        min_syls,
        weight_cache: HashMap::new(),
        trusted_weight_cache: HashMap::new(),
        processed_raw: HashSet::new(),
    };

    for &(rank, cand) in &complete_rows {
        if is_tail_py(&cand.pinyin) {
            insert_t9_pool_cand(
                &mut pool_ctx,
                &mut tail_pool,
                &mut tail_idx,
                cand.clone(),
                CandidateSource::Primary,
                Some(rank),
            )?;
        } else {
            insert_t9_pool_cand(
                &mut pool_ctx,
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
                &mut pool_ctx,
                &mut tail_pool,
                &mut tail_idx,
                cand.clone(),
                CandidateSource::Recall,
                None,
            )?;
        } else {
            insert_t9_pool_cand(
                &mut pool_ctx,
                &mut exact_pool,
                &mut exact_idx,
                cand.clone(),
                CandidateSource::Recall,
                None,
            )?;
        }
    }

    // Language-guided recall on top score-ranked zero-penalty non-tail T9 paths (fixes
    // alphabetical blind selection and adds light empty-context guidance on 3..=16 syllables).
    if (3..=16).contains(&syllables) && req.has_exact_paths {
        let mut best_path_score = HashMap::<&str, f32>::new();
        for (cand, _, _, lex_s) in &exact_pool {
            let prior = req.path_priors.get(&cand.pinyin).copied().unwrap_or(0.0);
            let s = *lex_s + prior;
            best_path_score
                .entry(cand.pinyin.as_str())
                .and_modify(|cur| *cur = cur.max(s))
                .or_insert(s);
        }
        let mut ranked_paths: Vec<(&str, f32)> = req
            .path_penalties
            .iter()
            .filter(|(py, pen)| **pen <= 0.01 && !is_tail_py(py))
            .map(|(py, _)| {
                let s = best_path_score
                    .get(py.as_str())
                    .copied()
                    .unwrap_or_else(|| {
                        -100.0 + req.path_priors.get(py).copied().unwrap_or(-20.0)
                    });
                (py.as_str(), s)
            })
            .collect();
        ranked_paths.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));

        let max_guided_paths = 3_usize;
        let mut guided_readings = Vec::<Vec<String>>::new();
        if !is_tail_py(&ref_cand.pinyin) {
            let primary: Vec<String> = ref_cand
                .pinyin
                .split_ascii_whitespace()
                .map(str::to_owned)
                .collect();
            if (3..=16).contains(&primary.len()) {
                guided_readings.push(primary);
            }
        }
        for (py, _) in ranked_paths {
            if guided_readings.len() >= max_guided_paths {
                break;
            }
            let syls: Vec<String> = py.split_ascii_whitespace().map(str::to_owned).collect();
            if (3..=16).contains(&syls.len()) && !guided_readings.contains(&syls) {
                guided_readings.push(syls);
            }
        }
        for syl_vec in &guided_readings {
            let path_syls = syl_vec.len();
            let options = if han_ctx {
                LanguageGuidedOptions {
                    beam_width: if path_syls >= 10 { 12 } else { 16 },
                    edge_limit: 12,
                    language_weight: req.weights.guided_language_weight,
                    top_k: 6,
                }
            } else {
                // Lightweight empty-context guidance (keeps edge_limit = 12 so standalone
                // extension activates identically to Desktop).
                LanguageGuidedOptions {
                    beam_width: if path_syls >= 10 { 8 } else { 12 },
                    edge_limit: 12,
                    language_weight: 0.65,
                    top_k: 4,
                }
            };
            if let Ok(guided) = req
                .lexicon
                .decode_language_guided(syl_vec, &combined_ctx, req.hybrid_lm, options)
            {
                for res in guided {
                    let py = res.pinyin.clone();
                    let cand = decode_result_to_candidate(res, py);
                    insert_t9_pool_cand(
                        &mut pool_ctx,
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

    // Symmetric `<Pron>在 -> <Pron>再 / <Pron>|再`, `在<V> -> 再<V> / 再|<V>`, bare `在 -> 再`
    // before `下`, and `<V>以下 -> <V>一下 / <V>|一下` recall for T9 `exact_pool` (O(1) pre-gated).
    let mut t9_stage1_hints = Stage1Hints::default();
    if syllables >= 4 && req.has_exact_paths && !exact_pool.is_empty() {
        let zai_bases: Vec<Candidate> = exact_pool
            .iter()
            .filter(|(c, _, _, _)| {
                c.term.ends_with('下')
                    && (c.pinyin.split_ascii_whitespace().any(|s| s == "zai")
                        || c.term.ends_with("以下"))
            })
            .take(12)
            .map(|(c, _, _, _)| c.clone())
            .collect();
        let mut t9_stem_cache = HashMap::<(String, String, bool), bool>::new();
        for base in &zai_bases {
            if base.terms.len() != base.term_pinyin.len() || base.terms.is_empty() {
                continue;
            }
            let skip_non_delim_bare_xia = base.term.ends_with('下')
                && !base.term.ends_with("一下")
                && !base.term.ends_with("以下")
                && match base.terms.len() {
                    2 if base.terms[1].chars().count() == 2
                        && base.terms[1].ends_with('下')
                        && base.term_pinyin[1].ends_with(" xia")
                        && !base.terms[1].starts_with(['该', '某', '各', '每']) =>
                    {
                        let stem = base.terms[1].strip_suffix('下').unwrap_or("");
                        let stem_py = base.term_pinyin[1].strip_suffix(" xia").unwrap_or("");
                        !crate::is_delimitative_verb_stem(
                            req.lexicon,
                            req.hybrid_lm,
                            stem,
                            stem_py,
                            true,
                            &mut t9_stem_cache,
                            &mut pool_ctx.weight_cache,
                        )?
                    }
                    3 if base.terms[2] == "下"
                        && base.term_pinyin[2] == "xia"
                        && (1..=2).contains(&base.terms[1].chars().count()) =>
                    {
                        !crate::is_delimitative_verb_stem(
                            req.lexicon,
                            req.hybrid_lm,
                            &base.terms[1],
                            &base.term_pinyin[1],
                            true,
                            &mut t9_stem_cache,
                            &mut pool_ctx.weight_cache,
                        )?
                    }
                    _ => false,
                };
            let try_insert = |nt: &[String],
                              nr: &[String],
                              pool_ctx: &mut T9PoolContext<'_>,
                              exact_pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32)>,
                              exact_idx: &mut HashMap<String, usize>,
                              priority_terms: &mut HashSet<String>|
             -> io::Result<()> {
                if let Ok(Some(rebuilt)) = req.lexicon.compose_selectable_path_with_min_syls(
                    nt,
                    nr,
                    min_syls,
                    crate::STAGE1_RECALL_ONLY_MIN_WEIGHT,
                ) {
                    priority_terms.insert(rebuilt.term.clone());
                    insert_t9_pool_cand(
                        pool_ctx,
                        exact_pool,
                        exact_idx,
                        rebuilt,
                        CandidateSource::Recall,
                        None,
                    )?;
                }
                Ok(())
            };
            // 1. Leading 2-char `<Pron>在` or 3-char `<Pron>们在` -> `<Pron>[们]再` (if Trusted) or `<Pron>[们] | 再`.
            if base.terms.len() >= 2 && !skip_non_delim_bare_xia {
                let t0 = &base.terms[0];
                let r0 = &base.term_pinyin[0];
                let r0_syls: Vec<&str> = r0.split_ascii_whitespace().collect();
                let mut cs = t0.chars();
                if let (Some(pron_ch), Some('在'), None) = (cs.next(), cs.next(), cs.next())
                    && matches!(pron_ch, '我' | '你' | '您' | '他' | '她' | '它' | '咱' | '谁')
                    && r0_syls.len() == 2
                    && r0_syls[1] == "zai"
                {
                    let pron_zai2 = format!("{pron_ch}再");
                    if req.lexicon.trusted_term_weight(&pron_zai2, r0)?.is_some() {
                        let mut nt = base.terms.clone();
                        nt[0] = pron_zai2;
                        try_insert(
                            &nt,
                            &base.term_pinyin,
                            &mut pool_ctx,
                            &mut exact_pool,
                            &mut exact_idx,
                            &mut t9_stage1_hints.priority_neural_terms,
                        )?;
                    } else {
                        let mut nt = Vec::with_capacity(base.terms.len() + 1);
                        let mut nr = Vec::with_capacity(base.term_pinyin.len() + 1);
                        nt.push(pron_ch.to_string());
                        nr.push(r0_syls[0].to_owned());
                        nt.push("再".to_owned());
                        nr.push("zai".to_owned());
                        nt.extend_from_slice(&base.terms[1..]);
                        nr.extend_from_slice(&base.term_pinyin[1..]);
                        try_insert(
                            &nt,
                            &nr,
                            &mut pool_ctx,
                            &mut exact_pool,
                            &mut exact_idx,
                            &mut t9_stage1_hints.priority_neural_terms,
                        )?;
                    }
                } else if t0.chars().count() == 3
                    && let Some(pron_pl) = t0.strip_suffix('在')
                    && matches!(pron_pl, "我们" | "你们" | "他们" | "她们" | "它们" | "咱们")
                    && r0_syls.len() == 3
                    && r0_syls[1] == "men"
                    && r0_syls[2] == "zai"
                {
                    let pron_zai2 = format!("{pron_pl}再");
                    if req.lexicon.trusted_term_weight(&pron_zai2, r0)?.is_some() {
                        let mut nt = base.terms.clone();
                        nt[0] = pron_zai2;
                        try_insert(
                            &nt,
                            &base.term_pinyin,
                            &mut pool_ctx,
                            &mut exact_pool,
                            &mut exact_idx,
                            &mut t9_stage1_hints.priority_neural_terms,
                        )?;
                    } else {
                        let mut nt = Vec::with_capacity(base.terms.len() + 1);
                        let mut nr = Vec::with_capacity(base.term_pinyin.len() + 1);
                        nt.push(pron_pl.to_owned());
                        nr.push(format!("{} men", r0_syls[0]));
                        nt.push("再".to_owned());
                        nr.push("zai".to_owned());
                        nt.extend_from_slice(&base.terms[1..]);
                        nr.extend_from_slice(&base.term_pinyin[1..]);
                        try_insert(
                            &nt,
                            &nr,
                            &mut pool_ctx,
                            &mut exact_pool,
                            &mut exact_idx,
                            &mut t9_stage1_hints.priority_neural_terms,
                        )?;
                    }
                }
                let mut cs2 = t0.chars();
                if (matches!(
                    (cs2.next(), cs2.next(), cs2.next()),
                    (Some('我' | '你' | '您' | '他' | '她' | '它' | '咱' | '谁'), Some('再'), None)
                ) || t0
                    .strip_suffix('再')
                    .is_some_and(|p| matches!(p, "我们" | "你们" | "他们" | "她们" | "它们" | "咱们")))
                    && r0.ends_with(" zai")
                {
                    t9_stage1_hints.priority_neural_terms.insert(base.term.clone());
                }
            }
            // 2. 3-char `在<V>` -> `再<V>` (if in lexicon) and `再 | <V>`, plus bare `"在" -> "再"`
            //    before `下` at slot 0 or after singular/plural personal pronouns.
            for k in 0..base.terms.len() {
                let tk = &base.terms[k];
                let rk = &base.term_pinyin[k];
                if tk.chars().count() == 3
                    && let Some(v_term) = tk.strip_prefix('在')
                {
                    let syls_k: Vec<&str> = rk.split_ascii_whitespace().collect();
                    if syls_k.len() == 3 && syls_k[0] == "zai" {
                        let v_py = format!("{} {}", syls_k[1], syls_k[2]);
                        if req
                            .lexicon
                            .trusted_term_weight(v_term, &v_py)?
                            .is_some_and(|w| w >= 1_000.0)
                        {
                            let zai2_v = format!("再{v_term}");
                            if cached_t9_term_weight(
                                req.lexicon,
                                &zai2_v,
                                rk,
                                &mut pool_ctx.weight_cache,
                            )?
                            .is_some_and(|w| w >= crate::STAGE1_RECALL_ONLY_MIN_WEIGHT)
                            {
                                let mut nt = base.terms.clone();
                                nt[k] = zai2_v;
                                try_insert(
                                    &nt,
                                    &base.term_pinyin,
                                    &mut pool_ctx,
                                    &mut exact_pool,
                                    &mut exact_idx,
                                    &mut t9_stage1_hints.priority_neural_terms,
                                )?;
                            }
                            let mut nt = Vec::with_capacity(base.terms.len() + 1);
                            let mut nr = Vec::with_capacity(base.term_pinyin.len() + 1);
                            nt.extend_from_slice(&base.terms[..k]);
                            nr.extend_from_slice(&base.term_pinyin[..k]);
                            nt.push("再".to_owned());
                            nr.push("zai".to_owned());
                            nt.push(v_term.to_owned());
                            nr.push(v_py);
                            nt.extend_from_slice(&base.terms[k + 1..]);
                            nr.extend_from_slice(&base.term_pinyin[k + 1..]);
                            try_insert(
                                &nt,
                                &nr,
                                &mut pool_ctx,
                                &mut exact_pool,
                                &mut exact_idx,
                                &mut t9_stage1_hints.priority_neural_terms,
                            )?;
                        }
                    }
                } else if tk == "在"
                    && rk == "zai"
                    && base.term.ends_with('下')
                    && (k == 0
                        || crate::is_singular_or_plural_personal_pronoun_term(&base.terms[k - 1]))
                {
                    let skip_step2_non_delim_2c_xia = k + 2 == base.terms.len()
                        && base.terms[k + 1].chars().count() == 2
                        && base.terms[k + 1].ends_with('下')
                        && base.term_pinyin[k + 1].ends_with(" xia")
                        && !base.terms[k + 1].starts_with(['该', '某', '各', '每'])
                        && {
                            let stem = base.terms[k + 1].strip_suffix('下').unwrap_or("");
                            let stem_py =
                                base.term_pinyin[k + 1].strip_suffix(" xia").unwrap_or("");
                            !crate::is_delimitative_verb_stem(
                                req.lexicon,
                                req.hybrid_lm,
                                stem,
                                stem_py,
                                true,
                                &mut t9_stem_cache,
                                &mut pool_ctx.weight_cache,
                            )?
                        };
                    if !skip_step2_non_delim_2c_xia {
                        let mut nt = base.terms.clone();
                        nt[k] = "再".to_owned();
                        try_insert(
                            &nt,
                            &base.term_pinyin,
                            &mut pool_ctx,
                            &mut exact_pool,
                            &mut exact_idx,
                            &mut t9_stage1_hints.priority_neural_terms,
                        )?;
                    }
                }
            }
            // 3. Clause-final (`>= 5` syl) `<V>以下` / `以下` -> `<V>一下` / `<V> | 一下` aligned with
            //    M2-A word boundaries, cascading leading `在 -> 再`.
            let base_syls = base.pinyin.split_ascii_whitespace().count();
            if syllables >= 5
                && base_syls >= 5
                && let (Some(last_t), Some(last_r)) = (base.terms.last(), base.term_pinyin.last())
                && last_t.ends_with("以下")
                && last_r.ends_with(" yi xia")
                && let Some(prefix) = last_t.strip_suffix("以下")
            {
                let prefix_len = prefix.chars().count();
                let last_syls: Vec<&str> = last_r.split_ascii_whitespace().collect();
                let mut yixia_variants: Vec<(Vec<String>, Vec<String>)> = Vec::new();
                if prefix_len == 0 && last_syls.len() == 2 {
                    let prev_ok = base.terms.len() >= 2 && {
                        let prev_t = &base.terms[base.terms.len() - 2];
                        let prev_len = prev_t.chars().count();
                        let head_is_bound = prev_t
                            .chars()
                            .next_back()
                            .is_some_and(|ch| crate::BOUND_RANGE_YIXIA_HEAD_CHARS.contains(ch));
                        !head_is_bound
                            && (prev_len <= 2
                                || (prev_len == 3 && prev_t.starts_with(['在', '再', '请'])))
                    };
                    if prev_ok {
                        let mut nt = base.terms.clone();
                        *nt.last_mut().unwrap() = "一下".to_owned();
                        yixia_variants.push((nt, base.term_pinyin.clone()));
                    }
                } else if (1..=2).contains(&prefix_len) && last_syls.len() == prefix_len + 2 {
                    let good_glued = format!("{prefix}一下");
                    if cached_t9_term_weight(
                        req.lexicon,
                        &good_glued,
                        last_r,
                        &mut pool_ctx.weight_cache,
                    )?
                    .is_some_and(|w| w >= crate::STAGE1_RECALL_ONLY_MIN_WEIGHT)
                    {
                        let mut nt = base.terms.clone();
                        *nt.last_mut().unwrap() = good_glued;
                        yixia_variants.push((nt, base.term_pinyin.clone()));
                    }
                    let prefix_py = last_syls[..prefix_len].join(" ");
                    let mut nt = base.terms[..base.terms.len() - 1].to_vec();
                    let mut nr = base.term_pinyin[..base.term_pinyin.len() - 1].to_vec();
                    nt.push(prefix.to_owned());
                    nr.push(prefix_py);
                    nt.push("一下".to_owned());
                    nr.push("yi xia".to_owned());
                    yixia_variants.push((nt, nr));
                }
                for (vt, vr) in yixia_variants {
                    let mut dummy = HashSet::new();
                    let target_prio = if base.term.starts_with('在') {
                        &mut dummy
                    } else {
                        &mut t9_stage1_hints.priority_neural_terms
                    };
                    try_insert(
                        &vt,
                        &vr,
                        &mut pool_ctx,
                        &mut exact_pool,
                        &mut exact_idx,
                        target_prio,
                    )?;
                    if vt.is_empty() {
                        continue;
                    }
                    let t0 = &vt[0];
                    let r0 = &vr[0];
                    let r0_syls: Vec<&str> = r0.split_ascii_whitespace().collect();
                    if t0 == "在" && r0 == "zai" {
                        let mut ct = vt.clone();
                        ct[0] = "再".to_owned();
                        try_insert(
                            &ct,
                            &vr,
                            &mut pool_ctx,
                            &mut exact_pool,
                            &mut exact_idx,
                            &mut t9_stage1_hints.priority_neural_terms,
                        )?;
                        if vt.len() >= 3 && vt[1].chars().count() == 2 {
                            let glued = format!("再{}", vt[1]);
                            let glued_py = format!("zai {}", vr[1]);
                            if cached_t9_term_weight(
                                req.lexicon,
                                &glued,
                                &glued_py,
                                &mut pool_ctx.weight_cache,
                            )?
                            .is_some_and(|w| w >= crate::STAGE1_RECALL_ONLY_MIN_WEIGHT)
                            {
                                let mut gt = Vec::with_capacity(vt.len() - 1);
                                let mut gr = Vec::with_capacity(vr.len() - 1);
                                gt.push(glued);
                                gr.push(glued_py);
                                gt.extend_from_slice(&vt[2..]);
                                gr.extend_from_slice(&vr[2..]);
                                try_insert(
                                    &gt,
                                    &gr,
                                    &mut pool_ctx,
                                    &mut exact_pool,
                                    &mut exact_idx,
                                    &mut t9_stage1_hints.priority_neural_terms,
                                )?;
                            }
                        }
                    } else if t0.chars().count() == 3
                        && let Some(v_stem) = t0.strip_prefix('在')
                        && r0_syls.len() == 3
                        && r0_syls[0] == "zai"
                    {
                        let zai2_v = format!("再{v_stem}");
                        if cached_t9_term_weight(
                            req.lexicon,
                            &zai2_v,
                            r0,
                            &mut pool_ctx.weight_cache,
                        )?
                        .is_some_and(|w| w >= crate::STAGE1_RECALL_ONLY_MIN_WEIGHT)
                        {
                            let mut ct = vt.clone();
                            ct[0] = zai2_v;
                            try_insert(
                                &ct,
                                &vr,
                                &mut pool_ctx,
                                &mut exact_pool,
                                &mut exact_idx,
                                &mut t9_stage1_hints.priority_neural_terms,
                            )?;
                        }
                        let mut st = Vec::with_capacity(vt.len() + 1);
                        let mut sr = Vec::with_capacity(vr.len() + 1);
                        st.push("再".to_owned());
                        sr.push("zai".to_owned());
                        st.push(v_stem.to_owned());
                        sr.push(format!("{} {}", r0_syls[1], r0_syls[2]));
                        st.extend_from_slice(&vt[1..]);
                        sr.extend_from_slice(&vr[1..]);
                        try_insert(
                            &st,
                            &sr,
                            &mut pool_ctx,
                            &mut exact_pool,
                            &mut exact_idx,
                            &mut t9_stage1_hints.priority_neural_terms,
                        )?;
                    } else if t0.chars().count() == 2
                        && t0.ends_with('在')
                        && t0.starts_with(['我', '你', '您', '他', '她', '它', '咱', '谁'])
                        && r0_syls.len() == 2
                        && r0_syls[1] == "zai"
                    {
                        let pron_ch = t0.chars().next().unwrap();
                        let pron_zai2 = format!("{pron_ch}再");
                        if req.lexicon.trusted_term_weight(&pron_zai2, r0)?.is_some() {
                            let mut ct = vt.clone();
                            ct[0] = pron_zai2;
                            try_insert(
                                &ct,
                                &vr,
                                &mut pool_ctx,
                                &mut exact_pool,
                                &mut exact_idx,
                                &mut t9_stage1_hints.priority_neural_terms,
                            )?;
                        } else {
                            let mut ct = Vec::with_capacity(vt.len() + 1);
                            let mut cr = Vec::with_capacity(vr.len() + 1);
                            ct.push(pron_ch.to_string());
                            cr.push(r0_syls[0].to_owned());
                            ct.push("再".to_owned());
                            cr.push("zai".to_owned());
                            ct.extend_from_slice(&vt[1..]);
                            cr.extend_from_slice(&vr[1..]);
                            try_insert(
                                &ct,
                                &cr,
                                &mut pool_ctx,
                                &mut exact_pool,
                                &mut exact_idx,
                                &mut t9_stage1_hints.priority_neural_terms,
                            )?;
                        }
                    } else if t0.chars().count() == 3
                        && let Some(pron_pl) = t0.strip_suffix('在')
                        && matches!(pron_pl, "我们" | "你们" | "他们" | "她们" | "它们" | "咱们")
                        && r0_syls.len() == 3
                        && r0_syls[1] == "men"
                        && r0_syls[2] == "zai"
                    {
                        let pron_zai2 = format!("{pron_pl}再");
                        if req.lexicon.trusted_term_weight(&pron_zai2, r0)?.is_some() {
                            let mut ct = vt.clone();
                            ct[0] = pron_zai2;
                            try_insert(
                                &ct,
                                &vr,
                                &mut pool_ctx,
                                &mut exact_pool,
                                &mut exact_idx,
                                &mut t9_stage1_hints.priority_neural_terms,
                            )?;
                        } else {
                            let mut ct = Vec::with_capacity(vt.len() + 1);
                            let mut cr = Vec::with_capacity(vr.len() + 1);
                            ct.push(pron_pl.to_owned());
                            cr.push(format!("{} men", r0_syls[0]));
                            ct.push("再".to_owned());
                            cr.push("zai".to_owned());
                            ct.extend_from_slice(&vt[1..]);
                            cr.extend_from_slice(&vr[1..]);
                            try_insert(
                                &ct,
                                &cr,
                                &mut pool_ctx,
                                &mut exact_pool,
                                &mut exact_idx,
                                &mut t9_stage1_hints.priority_neural_terms,
                            )?;
                        }
                    } else if vt.len() >= 2
                        && crate::is_singular_or_plural_personal_pronoun_term(t0)
                        && vt[1] == "在"
                        && vr[1] == "zai"
                    {
                        let mut ct = vt.clone();
                        ct[1] = "再".to_owned();
                        try_insert(
                            &ct,
                            &vr,
                            &mut pool_ctx,
                            &mut exact_pool,
                            &mut exact_idx,
                            &mut t9_stage1_hints.priority_neural_terms,
                        )?;
                    }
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

    let (ranked, single_into_multi_pens) = score_t9_pool_with_cache(
        &req,
        main_pool,
        &whole_trusted,
        &combined_ctx,
        &ctx_tokens,
        syllables,
        held_by_dictionary,
        &t9_stage1_hints,
        &mut pool_ctx.weight_cache,
    );

    let overlapping_tail_flags: Vec<bool> = ranked
        .iter()
        .map(|rc| {
            has_attested_overlapping_tail(
                req.lexicon,
                req.hybrid_lm,
                &rc.candidate,
                &mut pool_ctx.weight_cache,
            )
        })
        .collect();
    let stranded_flags: Vec<bool> = ranked
        .iter()
        .enumerate()
        .map(|(i, rc)| {
            !overlapping_tail_flags[i] && ends_stranded_with_lm(&rc.candidate.terms, req.hybrid_lm)
        })
        .collect();
    let has_non_stranded_known = ranked
        .iter()
        .enumerate()
        .any(|(i, rc)| !rc.unknown_chars && !stranded_flags[i]);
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
                    let sa = !ra.is_personal && stranded_flags[a];
                    let sb = !rb.is_personal && stranded_flags[b];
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

    let make_full_row = |rc: &RankedCandidate, is_tail_completion: bool| -> T9RankedCandidate {
        let mut cand = rc.candidate.clone();
        cand.weight = rc.final_score;
        cand.score_kind = CandidateScoreKind::DecoderLogScore;
        T9RankedCandidate {
            candidate: cand,
            consumed_units: req.full_consumed_units,
            is_tail_completion,
        }
    };

    let top = &ranked[top_idx];
    // When #1 is a personal/user term (which may not exist in `system.lexicon` and therefore carry
    // a raw personal base score far above lexicon log-scores), anchor relative score/coverage
    // filtering against the best non-personal baseline candidate so learning a personal phrase
    // never wipes out normal #2..#16 alternatives.
    let anchor_idx = if top.is_personal {
        order
            .iter()
            .copied()
            .find(|&i| !ranked[i].is_personal)
            .unwrap_or(top_idx)
    } else {
        top_idx
    };
    let anchor = &ranked[anchor_idx];
    let anchor_score = anchor.final_score;
    let anchor_syls = anchor
        .candidate
        .pinyin
        .split_ascii_whitespace()
        .count()
        .max(1);
    let anchor_theft = single_into_multi_pens[anchor_idx];
    let lm_w = req.weights.lm_weight.max(0.01);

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

    let stratify_early_prefixes =
        syllables >= 4 && req.has_exact_paths && !main_is_mixed_tail && req.limit >= 8;
    let max_complete_total = if req.prefix_rows.is_empty() {
        req.limit.saturating_sub(max_tail_hints).max(1)
    } else if stratify_early_prefixes {
        // Reserve room for 2 early prefixes + tail hints + trailing prefixes while keeping up to
        // 16 clean full sentences available for the expanded panel and PC rerank pool.
        req.limit
            .saturating_sub(max_tail_hints.saturating_add(4))
            .clamp(8, 16)
            .min(req.limit)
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
    let t9_score_scale = if req.neural.is_some() && !held_by_dictionary {
        crate::neural_score_scale(req.weights.neural_weight)
    } else {
        1.0
    };
    let comp_window = (1.80 * syllables as f32).clamp(8.0, 12.0);
    let competing_whole_window = req
        .weights
        .word_window
        .min(if syllables <= 2 { 6.5 } else { 8.0 });
    let has_clean_non_chimera = ranked
        .iter()
        .any(|rc| !rc.unknown_chars && !rc.chimera_penalized);
    let ends_with_double_single_tail = |terms: &[String]| -> bool {
        terms.len() >= 3
            && terms[terms.len() - 2].chars().count() == 1
            && terms.last().is_some_and(|last| {
                let mut cs = last.chars();
                matches!((cs.next(), cs.next()), (Some(ch), None) if !is_t9_modal_or_struct_tail(ch))
            })
    };
    let dangling_prefix_key = |terms: &[String]| -> Option<String> {
        is_t9_dangling_content_tail(terms).then(|| terms[..terms.len() - 1].concat())
    };
    let anchor_double_single = ends_with_double_single_tail(&anchor.candidate.terms);
    let anchor_dangling =
        !whole_entry(&anchor.candidate) && is_t9_dangling_content_tail(&anchor.candidate.terms);

    let mut exact_full = Vec::<T9RankedCandidate>::with_capacity(max_complete_total);
    let mut seen_terms = HashSet::<String>::new();
    let mut seen_dangling_prefixes = HashSet::<String>::new();
    if seen_terms.insert(top.candidate.term.clone()) {
        exact_full.push(make_full_row(
            top,
            main_is_mixed_tail && is_tail_py(&top.candidate.pinyin),
        ));
    }
    // Always record any emitted dangling prefix (even when `top` itself was exempted as an
    // overlapping tail) so subsequent non-overlapping dangling variants sharing that prefix
    // cannot leak into the candidate window.
    if !whole_entry(&top.candidate)
        && !top.is_personal
        && let Some(dprefix) = dangling_prefix_key(&top.candidate.terms)
    {
        seen_dangling_prefixes.insert(dprefix);
    }
    let mut composed_alts = usize::from(!whole_entry(&top.candidate));

    // Tier 0 (or promoted Tier 1 + Lane C jianpin when no exact Lane-A candidates exist).
    for idx in order {
        if exact_full.len() >= max_complete_total {
            break;
        }
        if idx == top_idx {
            continue;
        }
        let rc = &ranked[idx];
        if rc.unknown_chars && !rc.is_personal {
            continue;
        }
        // Apply `stranded_flags` consistently to ALL candidates (including `CandidateSource::Primary`)
        // when non-stranded known alternatives exist.
        if has_non_stranded_known && !rc.is_personal && stranded_flags[idx] {
            continue;
        }
        let gap = (anchor_score - rc.final_score) / t9_score_scale;
        let is_whole = whole_entry(&rc.candidate);
        if !main_is_mixed_tail && anchor_syls > min_syls && !is_whole && !rc.is_personal {
            let rc_syls = rc.candidate.pinyin.split_ascii_whitespace().count().max(1);
            if rc_syls < anchor_syls && gap + 7.0 * (anchor_syls - rc_syls) as f32 >= 9.0 {
                continue;
            }
        }
        let same_py = rc.candidate.pinyin == anchor.candidate.pinyin;
        if !is_whole && !rc.is_personal && has_clean_non_chimera && rc.chimera_penalized {
            continue;
        }
        // Cap duplicate dangling-tail prefixes to <= 1 (`发端于新/心/信/因/隐`, `暗物质见/较/连/脸`)
        // so one dangling prefix family cannot monopolize the window. Exempt attested
        // overlapping-morpheme compounds (`喜欢|淡妆|容` -> `妆容`, `发|短语|音` -> `语音`)
        // from rejection while still recording their emitted prefix to block later non-overlapping
        // dangling variants (`计划|有` emitted -> blocks `计划|由`).
        let is_overlapping_tail = overlapping_tail_flags[idx];
        let raw_dprefix = if !is_whole && !rc.is_personal {
            dangling_prefix_key(&rc.candidate.terms)
        } else {
            None
        };
        let dprefix = if is_overlapping_tail {
            None
        } else {
            raw_dprefix.clone()
        };
        if let Some(ref dp) = dprefix
            && seen_dangling_prefixes.contains(dp)
        {
            continue;
        }
        // Structure-aware fragmentation filter (syllables >= 3):
        // - NO same-reading exemption (`喜欢|神|色调` 4/5 behind `喜欢|深色调` 5/5 is now subject
        //   to coverage & theft gating).
        // - Full-coverage shield (`covered_syllables >= syllables`) protects ALL full-coverage
        //   same-reading and competing-reading phrases (`习惯深色调` 5/5, `可我没连上` 5/5,
        //   `按需直连` 4/4, `打断语音` 4/4).
        // - Local dangling-tail continuation check protects locally fluent tails (`喜欢淡妆容`:
        //   `淡妆 -> 容`) while filtering locally broken dangling content tails (`普及大`, `暗物质较`).
        // - Double-detached interior single-char content tokens (`喜欢|身|热点` 4/5) are filtered
        //   ONLY behind a clean full-coverage anchor (`anchor.covered_syllables >= syllables`),
        //   never penalizing or deleting genuine `2+1+2` inputs lacking a full-coverage rival.
        let is_clean_leading_function_phrase = rc.covered_syllables + 1 == syllables
            && rc.candidate.terms.len() >= 2
            && rc.candidate.terms[0].chars().count() == 1
            && rc.candidate.terms[0]
                .chars()
                .next()
                .is_some_and(is_interior_function_char)
            && rc.candidate.terms[1..].iter().all(|t| t.chars().count() >= 2);
        if !is_whole
            && !rc.is_personal
            && syllables >= 3
            && rc.covered_syllables < syllables
            && !(is_clean_leading_function_phrase && single_into_multi_pens[idx] == 0.0)
        {
            let rc_theft = single_into_multi_pens[idx];
            let eff_char_drop =
                (anchor.char_lp - anchor_theft / lm_w) - (rc.char_lp - rc_theft / lm_w);
            let double_single_noise = syllables >= 4
                && rc.covered_syllables < anchor.covered_syllables
                && !anchor_double_single
                && ends_with_double_single_tail(&rc.candidate.terms)
                && gap >= 1.5;
            let dangling_noise = if let Some(ref dp) = dprefix {
                let last_term = rc.candidate.terms.last().map(String::as_str).unwrap_or("");
                let (local_tail_lp, _) = req.hybrid_lm.char_continuation_score(dp, last_term);
                if local_tail_lp >= -5.5 {
                    false
                } else {
                    (local_tail_lp < -6.8 && gap >= 1.5)
                        || (eff_char_drop >= 2.0 && gap >= 1.8)
                }
            } else {
                false
            };
            let lower_cov_noise = if same_py {
                rc.covered_syllables < anchor.covered_syllables
                    && (!anchor_dangling || dprefix.is_some())
                    && ((rc_theft > 0.0 && gap >= 1.5) || (eff_char_drop >= 1.5 && gap >= 1.8))
            } else {
                let comp_drop_thresh = if is_overlapping_tail && rc_theft == 0.0 {
                    3.4
                } else {
                    2.0
                };
                rc.covered_syllables < anchor.covered_syllables
                    && (!anchor_dangling || dprefix.is_some())
                    && gap >= 1.5
                    && (eff_char_drop >= comp_drop_thresh
                        || (anchor.covered_syllables >= syllables
                            && eff_char_drop >= 1.0
                            && !is_overlapping_tail
                            && has_double_detached_interior_single_char(
                                req.hybrid_lm,
                                &rc.candidate,
                            )))
            };
            let severe_drop_thresh = if is_overlapping_tail && rc_theft == 0.0 {
                4.2
            } else {
                3.2
            };
            let severe_frag_noise = (!anchor_dangling || dprefix.is_some())
                && eff_char_drop >= severe_drop_thresh
                && gap >= 3.0;
            if double_single_noise || dangling_noise || lower_cov_noise || severe_frag_noise {
                continue;
            }
        }
        // For 2-syllable inputs headed by a Trusted whole word (e.g. `新年`), suppress weak
        // competing-reading uncovered 1+1 splits (`中|按`, `中|暗`).
        if syllables == 2
            && !is_whole
            && !rc.is_personal
            && !same_py
            && whole_entry(&anchor.candidate)
            && rc.covered_syllables == 0
            && gap >= 2.5
        {
            continue;
        }
        if is_whole {
            let win = if same_py {
                req.weights.word_window
            } else {
                competing_whole_window
            };
            if !rc.is_personal && gap > win {
                continue;
            }
        } else if composed_alts >= req.weights.max_composed_alternatives.max(10)
            || (!rc.is_personal && gap > comp_window)
        {
            continue;
        }
        if seen_terms.insert(rc.candidate.term.clone()) {
            if let Some(dp) = raw_dprefix {
                seen_dangling_prefixes.insert(dp);
            }
            exact_full.push(make_full_row(
                rc,
                main_is_mixed_tail && is_tail_py(&rc.candidate.pinyin),
            ));
            if !is_whole {
                composed_alts += 1;
            }
        }
    }

    // Build stratified first-screen output:
    // For >=4-syllable exact T9 inputs, keep the top 3~4 clean full sentences at #1..#3/#4,
    // surface up to 2 high-frequency trusted multi-char prefixes at #4/#5 (strictly honoring
    // `path_raw_ends` consumption bijection), and retain remaining valid full sentences in #6..#16
    // for the expanded panel and PC rerank pool.
    let mut out = Vec::<T9RankedCandidate>::with_capacity(req.limit);
    let mut early_prefixes = Vec::<T9RankedCandidate>::new();
    if stratify_early_prefixes && !exact_full.is_empty() {
        let mut early_seen = HashSet::<String>::new();
        // 1) High-frequency top-aligned prefix (`weight >= 20_000.0`, e.g. `喜欢`, `按需`) comes
        //    first when present; lower-weight top-aligned prefixes (`一贯`, `发端`) do not jump
        //    ahead of dominant high-frequency competing prefixes (`喜欢`, `习惯`, `大幅`).
        for (cand, consumed) in req.prefix_rows {
            if !early_prefixes.is_empty() {
                break;
            }
            if *consumed > 0
                && *consumed < req.full_consumed_units
                && cand.term.chars().count() >= 2
                && cand.source_role.is_trusted()
                && cand.weight >= 20_000.0
                && top.candidate.term.starts_with(&cand.term)
                && !seen_terms.contains(&cand.term)
                && early_seen.insert(cand.term.clone())
            {
                early_prefixes.push(T9RankedCandidate {
                    candidate: cand.clone(),
                    consumed_units: *consumed,
                    is_tail_completion: false,
                });
            }
        }
        // 2) Fill up to 2 total high-frequency trusted multi-char prefixes (`weight >= 20_000.0`,
        //    sorted by descending lexicon weight in `prefix_rows`: e.g. `喜欢`, `习惯`, `按需`, `博物`).
        for (cand, consumed) in req.prefix_rows {
            if early_prefixes.len() >= 2 {
                break;
            }
            if *consumed > 0
                && *consumed < req.full_consumed_units
                && cand.term.chars().count() >= 2
                && cand.source_role.is_trusted()
                && cand.weight >= 20_000.0
                && !seen_terms.contains(&cand.term)
                && early_seen.insert(cand.term.clone())
            {
                early_prefixes.push(T9RankedCandidate {
                    candidate: cand.clone(),
                    consumed_units: *consumed,
                    is_tail_completion: false,
                });
            }
        }
        // 3) If fewer than 2 high-frequency prefixes exist, fall back to a top-aligned prefix
        //    along `path_raw_ends[&top.candidate.pinyin]` (strict consumption bijection).
        if early_prefixes.len() < 2
            && let Some(raw_ends) = req.path_raw_ends.get(&top.candidate.pinyin)
        {
            let top_syls: Vec<&str> = top.candidate.pinyin.split_ascii_whitespace().collect();
            if raw_ends.len() == top_syls.len() && top_syls.len() >= 3 {
                let max_k = (top_syls.len() - 1).min(4);
                'aligned_lookup: for k in (2..=max_k).rev() {
                    let consumed = if k <= req.locked_syllable_count {
                        k
                    } else {
                        req.locked_syllable_count + raw_ends[k - 1]
                    };
                    if consumed == 0 || consumed >= req.full_consumed_units {
                        continue;
                    }
                    let key = top_syls[..k].join(" ");
                    if let Ok(entries) = req.lexicon.query_dictionary_key(&key, 6) {
                        for cand in entries {
                            if cand.term.chars().count() == k
                                && cand.source_role.is_trusted()
                                && cand.weight >= 1_500.0
                                && top.candidate.term.starts_with(&cand.term)
                                && !seen_terms.contains(&cand.term)
                                && early_seen.insert(cand.term.clone())
                            {
                                early_prefixes.push(T9RankedCandidate {
                                    candidate: cand,
                                    consumed_units: consumed,
                                    is_tail_completion: false,
                                });
                                break 'aligned_lookup;
                            }
                        }
                    }
                }
            }
        }
        for pref in &early_prefixes {
            seen_terms.insert(pref.candidate.term.clone());
        }
    }

    if !early_prefixes.is_empty() {
        let head_exact = if early_prefixes.len() >= 2 { 3 } else { 4 };
        let split_at = head_exact.min(exact_full.len());
        let tail_exact = exact_full.split_off(split_at);
        out.extend(exact_full);
        out.extend(early_prefixes);
        out.extend(tail_exact);
    } else {
        out.extend(exact_full);
    }
    out.truncate(req.limit);

    // Tier 1: quality-gated trailing TailCompletion hints (strictly after Tier 0, capped at 2-3 rows).
    if max_tail_hints > 0 && out.len() < req.limit {
        let hint_refs: Vec<&Candidate> = hint_tail_pool.iter().map(|(c, _, _, _)| c).collect();
        let hint_trusted = collect_whole_trusted(req.lexicon, &hint_refs);
        let (hint_ranked, _) = score_t9_pool_with_cache(
            &req,
            hint_tail_pool,
            &hint_trusted,
            &combined_ctx,
            &ctx_tokens,
            syllables,
            false,
            &Stage1Hints::default(),
            &mut pool_ctx.weight_cache,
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
            let rc = &hint_ranked[idx];
            if !rc.is_personal {
                let overlapping_tail = has_attested_overlapping_tail(
                    req.lexicon,
                    req.hybrid_lm,
                    &rc.candidate,
                    &mut pool_ctx.weight_cache,
                );
                if rc.unknown_chars
                    || (ends_stranded_with_lm(&rc.candidate.terms, req.hybrid_lm)
                        && !overlapping_tail)
                    || rc.chimera_penalized
                {
                    continue;
                }
                let rc_syls = rc.candidate.pinyin.split_ascii_whitespace().count().max(1);
                let tail_gap = anchor_score - rc.final_score;
                let full_cov = whole_entry(&rc.candidate) || rc.covered_syllables >= rc_syls;
                if full_cov {
                    let max_gap = if rc_syls >= 4 { 6.5 } else { 8.5 };
                    if tail_gap > max_gap {
                        continue;
                    }
                } else if rc.covered_syllables == 0
                    || (is_t9_dangling_content_tail(&rc.candidate.terms) && !overlapping_tail)
                    || ends_with_double_single_tail(&rc.candidate.terms)
                    || tail_gap > 4.5
                {
                    continue;
                }
            }
            if out.len() < req.limit && seen_terms.insert(rc.candidate.term.clone()) {
                out.push(make_full_row(rc, true));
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
            path_raw_ends: &t9.path_raw_ends,
            locked_syllable_count: 0,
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
            path_raw_ends: &t9.path_raw_ends,
            locked_syllable_count: 0,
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
            path_raw_ends: &t9.path_raw_ends,
            locked_syllable_count: 0,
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
            path_raw_ends: &t9.path_raw_ends,
            locked_syllable_count: 0,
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
            path_raw_ends: &t9.path_raw_ends,
            locked_syllable_count: 0,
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
            path_raw_ends: &t9.path_raw_ends,
            locked_syllable_count: 0,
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
            path_raw_ends: &t9_tail.path_raw_ends,
            locked_syllable_count: 0,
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
            path_raw_ends: &t9.path_raw_ends,
            locked_syllable_count: 0,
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
            path_raw_ends: &t9.path_raw_ends,
            locked_syllable_count: 0,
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
            path_raw_ends: &BTreeMap::new(),
            locked_syllable_count: 0,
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
            path_raw_ends: &BTreeMap::new(),
            locked_syllable_count: 0,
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

    #[test]
    fn t9_batch2_same_reading_theft_double_single_dangling_cap_stratification_and_tier1_gate() {
        let entries = vec![
            SourceEntry { term: "喜欢".into(), pinyin: "xi huan".into(), weight: 500_000.0 },
            SourceEntry { term: "习惯".into(), pinyin: "xi guan".into(), weight: 480_000.0 },
            SourceEntry { term: "深色调".into(), pinyin: "shen se diao".into(), weight: 50_000.0 },
            SourceEntry { term: "色调".into(), pinyin: "se diao".into(), weight: 120_000.0 },
            SourceEntry { term: "神色".into(), pinyin: "shen se".into(), weight: 30_000.0 },
            SourceEntry { term: "神".into(), pinyin: "shen".into(), weight: 400_000.0 },
            SourceEntry { term: "深".into(), pinyin: "shen".into(), weight: 900_000.0 },
            SourceEntry { term: "色".into(), pinyin: "se".into(), weight: 500_000.0 },
            SourceEntry { term: "点".into(), pinyin: "dian".into(), weight: 600_000.0 },
            SourceEntry { term: "电".into(), pinyin: "dian".into(), weight: 550_000.0 },
            SourceEntry { term: "地".into(), pinyin: "di".into(), weight: 500_000.0 },
            SourceEntry { term: "从".into(), pinyin: "cong".into(), weight: 500_000.0 },
            SourceEntry { term: "发端于".into(), pinyin: "fa duan yu".into(), weight: 12_000.0 },
            SourceEntry { term: "新".into(), pinyin: "xin".into(), weight: 500_000.0 },
            SourceEntry { term: "心".into(), pinyin: "xin".into(), weight: 450_000.0 },
            SourceEntry { term: "打断".into(), pinyin: "da duan".into(), weight: 70_000.0 },
            SourceEntry { term: "语音".into(), pinyin: "yu yin".into(), weight: 60_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("喜欢".into(), 0.05, 0.5),
                ("习惯".into(), 0.04, 0.5),
                ("深色调".into(), 0.02, 0.5),
                ("色调".into(), 0.03, 0.5),
                ("神".into(), 0.02, 0.5),
                ("打断".into(), 0.03, 0.5),
                ("语音".into(), 0.03, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('喜', 0.04, 0.5),
                ('欢', 0.04, 0.5),
                ('习', 0.03, 0.5),
                ('惯', 0.03, 0.5),
                ('深', 0.03, 0.5),
                ('神', 0.02, 0.5),
                ('色', 0.02, 0.5),
                ('调', 0.02, 0.5),
                ('点', 0.03, 0.5),
                ('地', 0.03, 0.5),
                ('从', 0.03, 0.5),
            ],
            // char ids: 2=喜, 3=欢, 4=习, 5=惯, 6=深, 7=神, 8=色, 9=调, 10=点, 11=地, 12=从
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 3, 0.80, 0.2), // 喜欢
                (4, 5, 0.80, 0.2), // 习惯
                (3, 6, 0.25, 0.3), // 欢->深
                (5, 6, 0.20, 0.3), // 惯->深
                (6, 8, 0.50, 0.2), // 深->色
                (7, 8, 0.85, 0.2), // 神->色 (spurious bigram theft from 神色!)
                (8, 9, 0.70, 0.2), // 色->调
            ],
            char_trigrams: vec![(6, 8, 9, 0.65)],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let personal = HashSet::new();

        let mk = |id: u64, term: &str, py: &str, terms: &[&str], tpy: &[&str], cov: usize| {
            let total = py.split_ascii_whitespace().count();
            Candidate {
                stable_id: id,
                term: term.into(),
                pinyin: py.into(),
                weight: 18.0,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: ime_lexicon::LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: cov,
                    total_syllables: total,
                },
                terms: terms.iter().map(|s| (*s).into()).collect(),
                term_pinyin: tpy.iter().map(|s| (*s).into()).collect(),
            }
        };

        let c_good = mk(1, "喜欢深色调", "xi huan shen se diao", &["喜欢", "深色调"], &["xi huan", "shen se diao"], 5);
        let c_theft = mk(2, "喜欢神色调", "xi huan shen se diao", &["喜欢", "神", "色调"], &["xi huan", "shen", "se diao"], 4);
        let c_double = mk(3, "喜欢深色点", "xi huan shen se dian", &["喜欢", "深", "色", "点"], &["xi huan", "shen", "se", "dian"], 2);
        let c_full_alt = mk(4, "习惯深色调", "xi guan shen se diao", &["习惯", "深色调"], &["xi guan", "shen se diao"], 5);
        let c_bad_tail = mk(5, "喜欢神色地从", "xi huan shen se di cong", &["喜欢", "神", "色", "地", "从"], &["xi huan", "shen", "se", "di", "cong"], 2);
        let pref_xh = Candidate {
            stable_id: 10,
            term: "喜欢".into(),
            pinyin: "xi huan".into(),
            weight: 500_000.0,
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: ime_lexicon::LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage { covered_syllables: 2, total_syllables: 2 },
            terms: vec!["喜欢".into()],
            term_pinyin: vec!["xi huan".into()],
        };
        let pref_xg = Candidate {
            stable_id: 11,
            term: "习惯".into(),
            pinyin: "xi guan".into(),
            weight: 480_000.0,
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: ime_lexicon::LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage { covered_syllables: 2, total_syllables: 2 },
            terms: vec!["习惯".into()],
            term_pinyin: vec!["xi guan".into()],
        };

        let base = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 16,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![
                c_good.clone(),
                c_theft.clone(),
                c_double.clone(),
                c_full_alt.clone(),
                c_bad_tail.clone(),
            ],
        };
        let rows = vec![
            (c_good, 16),
            (c_theft, 16),
            (c_double, 16),
            (c_full_alt, 16),
            (c_bad_tail, 16),
        ];
        let prefixes = vec![(pref_xh, 6), (pref_xg, 6)];
        let penalties = BTreeMap::from([
            ("xi huan shen se diao".into(), 0.0),
            ("xi huan shen se dian".into(), 0.0),
            ("xi guan shen se diao".into(), 0.0),
            ("xi huan shen se di cong".into(), 4.0),
        ]);
        let priors = BTreeMap::from([
            ("xi huan shen se diao".into(), -9.2),
            ("xi huan shen se dian".into(), -8.4),
            ("xi guan shen se diao".into(), -9.04),
            ("xi huan shen se di cong".into(), -11.0),
        ]);
        let is_tail = BTreeMap::from([
            ("xi huan shen se diao".into(), false),
            ("xi huan shen se dian".into(), false),
            ("xi guan shen se diao".into(), false),
            ("xi huan shen se di cong".into(), true),
        ]);
        let raw_ends = BTreeMap::from([
            ("xi huan shen se diao".into(), vec![2, 6, 10, 12, 16]),
            ("xi guan shen se diao".into(), vec![2, 6, 10, 12, 16]),
        ]);

        let out = rank_t9_candidates(T9EngineRequest {
            lexicon: &lex,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal,
            context: "",
            converted_prefix: "",
            baseline: &base,
            recall_candidates: &[],
            baseline_rows: &rows,
            prefix_rows: &prefixes,
            path_penalties: &penalties,
            path_priors: &priors,
            path_is_tail: &is_tail,
            path_raw_ends: &raw_ends,
            locked_syllable_count: 0,
            has_exact_paths: true,
            full_consumed_units: 16,
            limit: 16,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();

        let terms: Vec<&str> = out.iter().map(|r| r.candidate.term.as_str()).collect();
        assert_eq!(terms[0], "喜欢深色调", "out={terms:?}");
        assert!(terms.contains(&"习惯深色调"), "full-coverage alt 习惯深色调 must be protected: {terms:?}");
        assert!(!terms.contains(&"喜欢神色调"), "same-reading lower-coverage bigram-theft fragment must be filtered: {terms:?}");
        assert!(!terms.contains(&"喜欢深色点"), "double-single tail fragment must be filtered: {terms:?}");
        assert!(!terms.contains(&"喜欢神色地从"), "low-quality Tier-1 tail completion must be filtered: {terms:?}");
        // Stratified first-screen prefixes appear right after clean head sentences with exact consumed_units=6.
        let pos_xh = out.iter().position(|r| r.candidate.term == "喜欢" && r.consumed_units == 6);
        assert!(pos_xh.is_some_and(|p| p <= 4), "early prefix 喜欢 must surface on first screen: {out:?}");
    }

    #[test]
    fn t9_tier1_preserves_attested_overlapping_morpheme_tail_and_blocks_unattested_bound_tail() {
        let entries = vec![
            SourceEntry { term: "喜欢".into(), pinyin: "xi huan".into(), weight: 500_000.0 },
            SourceEntry { term: "淡妆".into(), pinyin: "dan zhuang".into(), weight: 400_000.0 },
            SourceEntry { term: "妆容".into(), pinyin: "zhuang rong".into(), weight: 80_000.0 },
            SourceEntry { term: "容".into(), pinyin: "rong".into(), weight: 300_000.0 },
            SourceEntry { term: "暗物质".into(), pinyin: "an wu zhi".into(), weight: 500_000.0 },
            SourceEntry { term: "间".into(), pinyin: "jian".into(), weight: 500_000.0 },
            SourceEntry { term: "深色调".into(), pinyin: "shen se diao".into(), weight: 5_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("喜欢".into(), 0.05, 0.5),
                ("淡妆".into(), 0.03, 0.5),
                ("深色调".into(), 0.03, 0.5),
                ("暗物质".into(), 0.02, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('喜', 0.04, 0.5),
                ('欢', 0.04, 0.5),
                ('淡', 0.03, 0.5),
                ('妆', 0.03, 0.5),
                ('容', 0.02, 0.5),
                ('深', 0.03, 0.5),
                ('色', 0.03, 0.5),
                ('调', 0.02, 0.5),
                ('暗', 0.02, 0.5),
                ('物', 0.02, 0.5),
                ('质', 0.02, 0.5),
                ('间', 0.02, 0.5),
            ],
            // 2=喜, 3=欢, 4=淡, 5=妆, 6=容, 7=深, 8=色, 9=调, 10=暗, 11=物, 12=质, 13=间
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 3, 0.80, 0.2),
                (3, 4, 0.30, 0.3),
                (4, 5, 0.80, 0.2),
                (5, 6, 0.75, 0.2), // 妆->容 fluent local continuation
                (3, 7, 0.30, 0.3),
                (7, 8, 0.70, 0.2),
                (8, 9, 0.70, 0.2),
                (10, 11, 0.75, 0.2),
                (11, 12, 0.75, 0.2),
            ],
            char_trigrams: vec![(4, 5, 6, 0.70)],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let personal = HashSet::new();

        let mk = |id: u64, term: &str, py: &str, terms: &[&str], tpy: &[&str], cov: usize| {
            let total = py.split_ascii_whitespace().count();
            Candidate {
                stable_id: id,
                term: term.into(),
                pinyin: py.into(),
                weight: 18.0,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: ime_lexicon::LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: cov,
                    total_syllables: total,
                },
                terms: terms.iter().map(|s| (*s).into()).collect(),
                term_pinyin: tpy.iter().map(|s| (*s).into()).collect(),
            }
        };

        let c_exact = mk(
            1,
            "喜欢深色调",
            "xi huan shen se diao",
            &["喜欢", "深色调"],
            &["xi huan", "shen se diao"],
            5,
        );
        // Overlapping-morpheme Tier-1 tail completion: `妆容` is attested (`80k >= 1k`) and
        // `淡妆 -> 容` is locally fluent (`>= -5.5`), so Tier-1 must preserve it!
        let c_overlap_tail = mk(
            2,
            "喜欢淡妆容",
            "xi huan dan zhuang rong",
            &["喜欢", "淡妆", "容"],
            &["xi huan", "dan zhuang", "rong"],
            4,
        );
        // Unattested bound Tier-1 tail completion: `质间` is NOT attested -> MUST be rejected!
        let c_bound_tail = mk(
            3,
            "暗物质间",
            "an wu zhi jian",
            &["暗物质", "间"],
            &["an wu zhi", "jian"],
            3,
        );

        let base = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 15,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_exact.clone(), c_overlap_tail.clone(), c_bound_tail.clone()],
        };
        let rows = vec![(c_exact, 15), (c_overlap_tail, 15), (c_bound_tail, 15)];
        let penalties = BTreeMap::from([
            ("xi huan shen se diao".into(), 0.0),
            ("xi huan dan zhuang rong".into(), 1.5),
            ("an wu zhi jian".into(), 1.5),
        ]);
        let priors = BTreeMap::from([
            ("xi huan shen se diao".into(), -8.0),
            ("xi huan dan zhuang rong".into(), -8.0),
            ("an wu zhi jian".into(), -8.0),
        ]);
        let is_tail = BTreeMap::from([
            ("xi huan shen se diao".into(), false),
            ("xi huan dan zhuang rong".into(), true),
            ("an wu zhi jian".into(), true),
        ]);

        let out = rank_t9_candidates(T9EngineRequest {
            lexicon: &lex,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal,
            context: "",
            converted_prefix: "",
            baseline: &base,
            recall_candidates: &[],
            baseline_rows: &rows,
            prefix_rows: &[],
            path_penalties: &penalties,
            path_priors: &priors,
            path_is_tail: &is_tail,
            path_raw_ends: &BTreeMap::new(),
            locked_syllable_count: 0,
            has_exact_paths: true,
            full_consumed_units: 15,
            limit: 12,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();

        assert!(
            out.iter()
                .any(|r| r.candidate.term == "喜欢淡妆容" && r.is_tail_completion),
            "Tier-1 overlapping-morpheme compound 喜欢淡妆容 must survive: {out:?}"
        );
        assert!(
            !out.iter().any(|r| r.candidate.term == "暗物质间"),
            "Tier-1 unattested bound tail 暗物质间 must be rejected: {out:?}"
        );
    }

    #[test]
    fn t9_dangling_anchor_does_not_suppress_clean_non_dangling_phrase_via_severe_frag() {
        let entries = vec![
            SourceEntry { term: "发端于".into(), pinyin: "fa duan yu".into(), weight: 9_500.0 },
            SourceEntry { term: "新".into(), pinyin: "xin".into(), weight: 2_000_000.0 },
            SourceEntry { term: "因".into(), pinyin: "yin".into(), weight: 1_500_000.0 },
            SourceEntry { term: "打断".into(), pinyin: "da duan".into(), weight: 71_380.0 },
            SourceEntry { term: "发".into(), pinyin: "fa".into(), weight: 3_900_000.0 },
            SourceEntry { term: "短".into(), pinyin: "duan".into(), weight: 345_000.0 },
            SourceEntry { term: "断".into(), pinyin: "duan".into(), weight: 759_000.0 },
            SourceEntry { term: "语音".into(), pinyin: "yu yin".into(), weight: 328_000.0 },
            SourceEntry { term: "短语".into(), pinyin: "duan yu".into(), weight: 63_050.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        // Anchor `发端于|新` is dangling (`anchor_dangling = true`) with very high char LM, while
        // `发|短|语音` is a clean non-dangling competing-reading phrase whose eff_char_drop vs the
        // dangling anchor exceeds 3.2. `severe_frag_noise` must NOT let a dangling anchor suppress
        // a clean non-dangling phrase (while duplicate dangling `发端于|因` stays capped <= 1).
        let lm_bytes = encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("打断".into(), 0.03, 0.5),
                ("语音".into(), 0.03, 0.5),
                ("发".into(), 0.04, 0.5),
                ("短".into(), 0.02, 0.5),
                ("新".into(), 0.04, 0.5),
                ("因".into(), 0.03, 0.5),
            ],
            // 2=发, 3=端, 4=于, 5=新, 6=因, 7=打, 8=断, 9=短, 10=语, 11=音
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('发', 0.05, 0.35),
                ('端', 0.05, 0.35),
                ('于', 0.05, 0.35),
                ('新', 0.05, 0.35),
                ('因', 0.05, 0.35),
                ('打', 0.05, 0.35),
                ('断', 0.05, 0.35),
                ('短', 0.05, 0.35),
                ('语', 0.05, 0.35),
                ('音', 0.05, 0.35),
            ],
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![
                (1, 2, 0.40, 0.2),   // BOS -> 发
                (2, 3, 0.80, 0.2),   // 发 -> 端
                (3, 4, 0.80, 0.2),   // 端 -> 于
                (4, 5, 0.60, 0.2),   // 于 -> 新 (high dangling anchor)
                (4, 6, 0.40, 0.2),   // 于 -> 因 (duplicate dangling)
                (1, 7, 0.30, 0.2),   // BOS -> 打
                (7, 8, 0.60, 0.2),   // 打 -> 断
                (2, 9, 0.08, 0.3),   // 发 -> 短
                (9, 10, 0.25, 0.3),  // 短 -> 语
                (10, 11, 0.70, 0.2), // 语 -> 音
            ],
            char_trigrams: vec![(2, 3, 4, 0.80), (3, 4, 5, 0.70)],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let personal = HashSet::new();
        let mk = |id: u64, term: &str, py: &str, terms: &[&str], tpy: &[&str], cov: usize| Candidate {
            stable_id: id,
            term: term.into(),
            pinyin: py.into(),
            weight: 14.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: ime_lexicon::LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: cov,
                total_syllables: 4,
            },
            terms: terms.iter().map(|s| (*s).into()).collect(),
            term_pinyin: tpy.iter().map(|s| (*s).into()).collect(),
        };
        let c_dng1 = mk(1, "发端于新", "fa duan yu xin", &["发端于", "新"], &["fa duan yu", "xin"], 3);
        let c_dng2 = mk(2, "发端于因", "fa duan yu yin", &["发端于", "因"], &["fa duan yu", "yin"], 3);
        let c_ddyy = mk(3, "打断语音", "da duan yu yin", &["打断", "语音"], &["da duan", "yu yin"], 4);
        let c_fdyy = mk(4, "发短语音", "fa duan yu yin", &["发", "短", "语音"], &["fa", "duan", "yu yin"], 2);
        let base = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 11,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_dng1.clone(), c_dng2.clone(), c_ddyy.clone(), c_fdyy.clone()],
        };
        let rows = vec![(c_dng1, 11), (c_dng2, 11), (c_ddyy, 11), (c_fdyy, 11)];
        let penalties = BTreeMap::from([
            ("fa duan yu xin".into(), 0.0),
            ("fa duan yu yin".into(), 0.0),
            ("da duan yu yin".into(), 0.0),
        ]);
        let priors = BTreeMap::from([
            ("fa duan yu xin".into(), -6.24),
            ("fa duan yu yin".into(), -6.32),
            ("da duan yu yin".into(), -6.24),
        ]);
        let is_tail = BTreeMap::from([
            ("fa duan yu xin".into(), false),
            ("fa duan yu yin".into(), false),
            ("da duan yu yin".into(), false),
        ]);
        let out = rank_t9_candidates(T9EngineRequest {
            lexicon: &lex,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal,
            context: "",
            converted_prefix: "",
            baseline: &base,
            recall_candidates: &[],
            baseline_rows: &rows,
            prefix_rows: &[],
            path_penalties: &penalties,
            path_priors: &priors,
            path_is_tail: &is_tail,
            path_raw_ends: &BTreeMap::new(),
            locked_syllable_count: 0,
            has_exact_paths: true,
            full_consumed_units: 11,
            limit: 16,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();
        let terms: Vec<&str> = out.iter().map(|r| r.candidate.term.as_str()).collect();
        assert!(terms.contains(&"打断语音"), "打断语音 missing: {terms:?}");
        assert!(terms.contains(&"发短语音"), "clean non-dangling 发短语音 must survive dangling anchor: {terms:?}");
        assert!(
            terms.iter().filter(|t| t.starts_with("发端于")).count() <= 1,
            "duplicate dangling 发端于* must stay capped <= 1: {terms:?}"
        );
    }

    #[test]
    fn t9_coalesces_fragmented_lexicon_words_and_penalizes_double_detached_interior_single_char() {
        let entries = vec![
            SourceEntry { term: "喜欢".into(), pinyin: "xi huan".into(), weight: 500_000.0 },
            SourceEntry { term: "习惯".into(), pinyin: "xi guan".into(), weight: 500_000.0 },
            SourceEntry { term: "深色调".into(), pinyin: "shen se diao".into(), weight: 8_500.0 },
            SourceEntry { term: "色调".into(), pinyin: "se diao".into(), weight: 125_000.0 },
            SourceEntry { term: "热点".into(), pinyin: "re dian".into(), weight: 380_000.0 },
            SourceEntry { term: "妆容".into(), pinyin: "zhuang rong".into(), weight: 80_000.0 },
            SourceEntry { term: "深".into(), pinyin: "shen".into(), weight: 5_400_000.0 },
            SourceEntry { term: "身".into(), pinyin: "shen".into(), weight: 580_000.0 },
            SourceEntry { term: "淡".into(), pinyin: "dan".into(), weight: 500_000.0 },
            SourceEntry { term: "到".into(), pinyin: "dao".into(), weight: 5_000_000.0 },
            SourceEntry { term: "热".into(), pinyin: "re".into(), weight: 500_000.0 },
            SourceEntry { term: "点".into(), pinyin: "dian".into(), weight: 500_000.0 },
            SourceEntry { term: "色".into(), pinyin: "se".into(), weight: 500_000.0 },
            SourceEntry { term: "调".into(), pinyin: "diao".into(), weight: 500_000.0 },
            // Zombie low-weight 3-char word: must NOT be coalesced from `1+2`.
            SourceEntry { term: "身热点".into(), pinyin: "shen re dian".into(), weight: 100.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        // Realistic low char unigrams (`~3e-4`, `ln ~ -8.1`) so unattested interior bridges
        // drop below `-7.5` while attested char/word bigrams stay fluent (`>= -5.0`).
        let lm_bytes = encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("喜欢".into(), 0.005, 0.5),
                ("习惯".into(), 0.002, 0.5),
                ("深色调".into(), 0.0005, 0.5),
                ("热点".into(), 0.003, 0.5),
                ("身".into(), 0.001, 0.5),
                ("淡".into(), 0.0008, 0.5),
                ("到".into(), 0.005, 0.5),
                ("妆容".into(), 0.001, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('喜', 0.0007, 0.8),
                ('欢', 0.0007, 0.8),
                ('习', 0.0002, 0.8),
                ('惯', 0.0002, 0.8),
                ('深', 0.0003, 0.8),
                ('色', 0.0003, 0.8),
                ('调', 0.0003, 0.8),
                ('身', 0.00025, 0.8),
                ('热', 0.00025, 0.8),
                ('点', 0.0005, 0.8),
                ('淡', 0.00025, 0.8),
                ('妆', 0.00025, 0.8),
                ('容', 0.00025, 0.8),
                ('到', 0.0005, 0.8),
            ],
            // word ids: 2=喜欢, 3=习惯, 4=深色调, 5=热点, 6=身, 7=淡, 8=到, 9=妆容
            word_bigrams: vec![
                (2, 6, 0.0003, 0.8),  // 喜欢 -> 身 negative PMI
                (6, 5, 0.0001, 0.8),  // 身 -> 热点 strongly negative PMI
                (7, 9, 0.15, 0.2),    // 淡 -> 妆容 strong positive attachment!
            ],
            word_trigrams: vec![],
            // char ids: 2=喜,3=欢,4=习,5=惯,6=深,7=色,8=调,9=身,10=热,11=点,12=淡,13=妆,14=容,15=到
            char_bigrams: vec![
                (2, 3, 0.85, 0.2), // 喜欢
                (4, 5, 0.60, 0.2), // 习惯
                (3, 6, 0.001, 0.8), // 欢->深
                (6, 7, 0.04, 0.2), // 深->色
                (7, 8, 0.02, 0.2), // 色->调
                (10, 11, 0.12, 0.2), // 热->点 (high internal bigram giving 喜欢身热点 high char_lp!)
                (12, 13, 0.08, 0.2), // 淡->妆 (right-attached genuine 2+1+2!)
                (13, 14, 0.10, 0.2), // 妆->容
            ],
            char_trigrams: vec![(6, 7, 8, 0.15), (12, 13, 14, 0.15)],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let personal = HashSet::new();
        let mk = |id: u64, term: &str, py: &str, terms: &[&str], tpy: &[&str], cov: usize| Candidate {
            stable_id: id,
            term: term.into(),
            pinyin: py.into(),
            weight: 18.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: ime_lexicon::LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: cov,
                total_syllables: 5,
            },
            terms: terms.iter().map(|s| (*s).into()).collect(),
            term_pinyin: tpy.iter().map(|s| (*s).into()).collect(),
        };

        // Pass `喜欢深色调` and `习惯深色调` in FRAGMENTED `2+1+2` form (`cov=4/5`) alongside
        // double-detached chimera `喜欢|身|热点` (`cov=4/5`):
        // - Adjacent-term coalescing must upgrade both `*深色调` to `["喜欢/习惯", "深色调"]` (`5/5`)
        //   without merging zombie `身热点 (w=100)`.
        // - Double-detached `喜欢|身|热点` must lose to full-coverage `习惯深色调` and be filtered.
        let c_xh_frag = mk(1, "喜欢深色调", "xi huan shen se diao", &["喜欢", "深", "色调"], &["xi huan", "shen", "se diao"], 4);
        let c_xg_frag = mk(2, "习惯深色调", "xi guan shen se diao", &["习惯", "深", "色调"], &["xi guan", "shen", "se diao"], 4);
        let c_chimera = mk(3, "喜欢身热点", "xi huan shen re dian", &["喜欢", "身", "热点"], &["xi huan", "shen", "re dian"], 4);
        let base = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 16,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_xh_frag.clone(), c_xg_frag.clone(), c_chimera.clone()],
        };
        let rows = vec![(c_xh_frag, 16), (c_xg_frag, 16), (c_chimera, 16)];
        let penalties = BTreeMap::from([
            ("xi huan shen se diao".into(), 0.0),
            ("xi guan shen se diao".into(), 0.0),
            ("xi huan shen re dian".into(), 0.0),
        ]);
        let priors = BTreeMap::from([
            ("xi huan shen se diao".into(), -9.20),
            ("xi guan shen se diao".into(), -9.04),
            ("xi huan shen re dian".into(), -8.48),
        ]);
        let is_tail = BTreeMap::from([
            ("xi huan shen se diao".into(), false),
            ("xi guan shen se diao".into(), false),
            ("xi huan shen re dian".into(), false),
        ]);
        let out = rank_t9_candidates(T9EngineRequest {
            lexicon: &lex,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal,
            context: "",
            converted_prefix: "",
            baseline: &base,
            recall_candidates: &[],
            baseline_rows: &rows,
            prefix_rows: &[],
            path_penalties: &penalties,
            path_priors: &priors,
            path_is_tail: &is_tail,
            path_raw_ends: &BTreeMap::new(),
            locked_syllable_count: 0,
            has_exact_paths: true,
            full_consumed_units: 16,
            limit: 16,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();

        assert_eq!(out[0].candidate.term, "喜欢深色调");
        assert_eq!(out[0].candidate.terms, vec!["喜欢", "深色调"]);
        assert_eq!(out[0].candidate.lexical_coverage.covered_syllables, 5);
        assert_eq!(out[1].candidate.term, "习惯深色调");
        assert_eq!(out[1].candidate.terms, vec!["习惯", "深色调"]);
        assert_eq!(out[1].candidate.lexical_coverage.covered_syllables, 5);
        assert!(
            !out.iter().any(|r| r.candidate.term == "喜欢身热点"),
            "double-detached 2+1+2 chimera must not survive ahead of/beside full-cov 2+3: {out:?}"
        );

        // Positive control: right-attached genuine `2+1+2` (`喜欢|淡|妆容`) AND function-char
        // `2+1+2` (`喜欢|到|妆容`) must NOT trigger double-detached interior hygiene and must get
        // zero `score_t9_pool` penalty!
        let c_dzr = mk(4, "喜欢淡妆容", "xi huan dan zhuang rong", &["喜欢", "淡", "妆容"], &["xi huan", "dan", "zhuang rong"], 4);
        let c_func = mk(5, "喜欢到妆容", "xi huan dao zhuang rong", &["喜欢", "到", "妆容"], &["xi huan", "dao", "zhuang rong"], 4);
        assert!(
            !has_double_detached_interior_single_char(&lm, &c_dzr),
            "right-attached 喜欢淡妆容 must not trigger double-detached"
        );
        assert!(
            !has_double_detached_interior_single_char(&lm, &c_func),
            "function-char 喜欢到妆容 must not trigger double-detached"
        );
        let c_det = mk(6, "喜欢身热点", "xi huan shen re dian", &["喜欢", "身", "热点"], &["xi huan", "shen", "re dian"], 4);
        assert!(
            has_double_detached_interior_single_char(&lm, &c_det),
            "double-detached 喜欢身热点 must trigger double-detached helper"
        );
        let pool_pos = vec![
            (c_dzr.clone(), CandidateSource::Primary, Some(0), 16.7),
            (c_func.clone(), CandidateSource::Primary, Some(1), 19.0),
        ];
        let base_pos = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 19,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_dzr.clone(), c_func.clone()],
        };
        let rows_pos = vec![(c_dzr, 19), (c_func, 19)];
        let pen_pos = BTreeMap::from([
            ("xi huan dan zhuang rong".into(), 0.0),
            ("xi huan dao zhuang rong".into(), 0.0),
        ]);
        let pri_pos = BTreeMap::from([
            ("xi huan dan zhuang rong".into(), -9.04),
            ("xi huan dao zhuang rong".into(), -8.56),
        ]);
        let tail_pos = BTreeMap::from([
            ("xi huan dan zhuang rong".into(), false),
            ("xi huan dao zhuang rong".into(), false),
        ]);
        let req_pos = T9EngineRequest {
            lexicon: &lex,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal,
            context: "",
            converted_prefix: "",
            baseline: &base_pos,
            recall_candidates: &[],
            baseline_rows: &rows_pos,
            prefix_rows: &[],
            path_penalties: &pen_pos,
            path_priors: &pri_pos,
            path_is_tail: &tail_pos,
            path_raw_ends: &BTreeMap::new(),
            locked_syllable_count: 0,
            has_exact_paths: true,
            full_consumed_units: 19,
            limit: 16,
            weights: EngineWeights::default(),
            locks_first: false,
        };
        let (_, pens_pos) = score_t9_pool(&req_pos, pool_pos, &HashMap::new(), "", &[], 5, false);
        assert_eq!(pens_pos[0], 0.0, "right-attached 喜欢淡妆容 must get 0 detached penalty");
        assert_eq!(pens_pos[1], 0.0, "function-char 喜欢到妆容 must get 0 detached penalty");
    }

    #[test]
    fn t9_double_detached_spares_genuine_212_without_full_cov_anchor_and_ignores_bos_backoff() {
        // 1) Without a full-coverage (`5/5`) anchor, a genuine `2+1+2` phrase (`明天|领|快递`)
        //    whose interior verb has weak LM statistics on both sides MUST NOT be penalized in
        //    `score_t9_pool` or deleted by `severe_frag_noise` behind a `4/5` anchor (`明天|经|快递`).
        let entries = vec![
            SourceEntry { term: "明天".into(), pinyin: "ming tian".into(), weight: 500_000.0 },
            SourceEntry { term: "快递".into(), pinyin: "kuai di".into(), weight: 300_000.0 },
            SourceEntry { term: "经".into(), pinyin: "jing".into(), weight: 2_000_000.0 },
            SourceEntry { term: "领".into(), pinyin: "ling".into(), weight: 600_000.0 },
            SourceEntry { term: "能".into(), pinyin: "neng".into(), weight: 2_000_000.0 },
            SourceEntry { term: "要".into(), pinyin: "yao".into(), weight: 2_000_000.0 },
            SourceEntry { term: "里".into(), pinyin: "li".into(), weight: 2_000_000.0 },
            SourceEntry { term: "啥".into(), pinyin: "sha".into(), weight: 500_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        // Give `(<BOS>, 领)` a steep negative backoff (`0.05`, `ln ~ -3.0`) while keeping true
        // bigram `P(快 | 领) = 0.002` (`ln ~ -6.21 >= -7.5`), verifying `char_bigram_log_prob`
        // ignores `<BOS>` backoff contamination!
        // chars: 0=<unk>, 1=<s>, 2=明, 3=天, 4=经, 5=领, 6=快, 7=递, 8=能, 9=要, 10=里, 11=啥
        let lm_bytes = encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("明天".into(), 0.003, 0.5),
                ("快递".into(), 0.002, 0.5),
                ("经".into(), 0.002, 0.5),
                ("领".into(), 0.001, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('明', 0.0005, 0.8),
                ('天', 0.0005, 0.8),
                ('经', 0.0004, 0.8),
                ('领', 0.00025, 0.8),
                ('快', 0.0004, 0.8),
                ('递', 0.0003, 0.8),
                ('能', 0.0005, 0.8),
                ('要', 0.0005, 0.8),
                ('里', 0.0005, 0.8),
                ('啥', 0.0003, 0.8),
            ],
            word_bigrams: vec![
                (2, 5, 0.0001, 0.8), // 明天 -> 领 negative PMI
                (5, 3, 0.0001, 0.8), // 领 -> 快递 negative PMI
            ],
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 3, 0.60, 0.2),   // 明->天
                (3, 4, 0.003, 0.8),  // 天->经
                (6, 7, 0.50, 0.2),   // 快->递
                (1, 5, 0.001, 0.05), // <s>->领 with steep backoff bo=-3.0!
                (5, 6, 0.002, 0.5),  // true bigram 领->快 = ln(0.002) = -6.21 (>= -7.5!)
            ],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let bos_contaminated = lm.char_continuation_score("领", "快").0;
        let pure_bigram = lm.char_bigram_log_prob('领', '快').expect("pure bigram");
        assert!(
            bos_contaminated < -7.5 && pure_bigram > -6.5,
            "char_bigram_log_prob ({pure_bigram:.2}) must ignore <BOS> backoff ({bos_contaminated:.2})"
        );

        let mk = |id: u64, term: &str, py: &str, terms: &[&str], tpy: &[&str], cov: usize| Candidate {
            stable_id: id,
            term: term.into(),
            pinyin: py.into(),
            weight: 16.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: ime_lexicon::LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: cov,
                total_syllables: 5,
            },
            terms: terms.iter().map(|s| (*s).into()).collect(),
            term_pinyin: tpy.iter().map(|s| (*s).into()).collect(),
        };

        // Expanded closed-class interior function chars (`能`, `要`, `里`, `啥`) never trigger.
        for (ch, py) in [("能", "neng"), ("要", "yao"), ("里", "li"), ("啥", "sha")] {
            let c = mk(
                99,
                &format!("明天{ch}快递"),
                &format!("ming tian {py} kuai di"),
                &["明天", ch, "快递"],
                &["ming tian", py, "kuai di"],
                4,
            );
            assert!(
                !has_double_detached_interior_single_char(&lm, &c),
                "closed-class interior char '{ch}' must never trigger double-detached"
            );
        }

        // Now build a second LM where `领` IS genuinely double-detached on both sides (`< -7.5`),
        // yet NO full-coverage (`5/5`) anchor exists: `明天|领|快递` (`4/5`) MUST survive `rank_t9_candidates`
        // behind `明天|经|快递` (`4/5`) with zero score distortion!
        let lm_strict_bytes = encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("明天".into(), 0.003, 0.5),
                ("快递".into(), 0.002, 0.5),
                ("经".into(), 0.002, 0.5),
                ("领".into(), 0.001, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('明', 0.0005, 0.8),
                ('天', 0.0005, 0.8),
                ('经', 0.0004, 0.8),
                ('领', 0.00025, 0.8),
                ('快', 0.0004, 0.8),
                ('递', 0.0003, 0.8),
            ],
            word_bigrams: vec![(2, 5, 0.0001, 0.8), (5, 3, 0.0001, 0.8)],
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 3, 0.60, 0.2),
                (3, 4, 0.0015, 0.8),
                (6, 7, 0.50, 0.2),
            ],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm_strict = HybridLanguageModel::from_bytes(lm_strict_bytes).unwrap();
        let c_jing = mk(1, "明天经快递", "ming tian jing kuai di", &["明天", "经", "快递"], &["ming tian", "jing", "kuai di"], 4);
        let c_ling = mk(2, "明天领快递", "ming tian ling kuai di", &["明天", "领", "快递"], &["ming tian", "ling", "kuai di"], 4);
        assert!(has_double_detached_interior_single_char(&lm_strict, &c_ling));
        let base = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 18,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_jing.clone(), c_ling.clone()],
        };
        let rows = vec![(c_jing, 18), (c_ling, 18)];
        let penalties = BTreeMap::from([
            ("ming tian jing kuai di".into(), 0.0),
            ("ming tian ling kuai di".into(), 0.0),
        ]);
        let priors = BTreeMap::from([
            ("ming tian jing kuai di".into(), -7.84),
            ("ming tian ling kuai di".into(), -8.32),
        ]);
        let is_tail = BTreeMap::from([
            ("ming tian jing kuai di".into(), false),
            ("ming tian ling kuai di".into(), false),
        ]);
        let out = rank_t9_candidates(T9EngineRequest {
            lexicon: &lex,
            hybrid_lm: &lm_strict,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &HashSet::new(),
            context: "",
            converted_prefix: "",
            baseline: &base,
            recall_candidates: &[],
            baseline_rows: &rows,
            prefix_rows: &[],
            path_penalties: &penalties,
            path_priors: &priors,
            path_is_tail: &is_tail,
            path_raw_ends: &BTreeMap::new(),
            locked_syllable_count: 0,
            has_exact_paths: true,
            full_consumed_units: 18,
            limit: 16,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();
        assert!(
            out.iter().any(|r| r.candidate.term == "明天领快递"),
            "genuine 2+1+2 without a full-coverage anchor must NEVER be deleted: {out:?}"
        );
    }

    #[test]
    fn t9_coalescing_hygiene_blocks_recall_only_whole_dangling_creation_and_overlapping_dup_leak() {
        use ime_lexicon::{LayeredSourceEntry, LexiconLayerRole, encode_layered_v5};

        let layered = vec![
            // Case 1: `RecallOnly` 2-char word `中按` (w=400) must NOT coalesce `["中", "按"]` into a
            // whole entry (`terms.len() == 1`).
            LayeredSourceEntry { entry: SourceEntry { term: "中".into(), pinyin: "zhong".into(), weight: 50_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "按".into(), pinyin: "an".into(), weight: 50_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "中按".into(), pinyin: "zhong an".into(), weight: 400.0 }, role: LexiconLayerRole::RecallOnly },
            // Case 2: Unrelated `RecallOnly` multi-char edge (`w=150`) must NOT block coalescing
            // `["深", "色调"]` -> `"深色调"` (`Trusted w=8500`).
            LayeredSourceEntry { entry: SourceEntry { term: "奇词".into(), pinyin: "qi ci".into(), weight: 150.0 }, role: LexiconLayerRole::RecallOnly },
            LayeredSourceEntry { entry: SourceEntry { term: "深".into(), pinyin: "shen".into(), weight: 500_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "色".into(), pinyin: "se".into(), weight: 500_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "调".into(), pinyin: "diao".into(), weight: 500_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "色调".into(), pinyin: "se diao".into(), weight: 120_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "深色".into(), pinyin: "shen se".into(), weight: 800_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "深色调".into(), pinyin: "shen se diao".into(), weight: 8_500.0 }, role: LexiconLayerRole::Trusted },
            // Case 3: `1+1+1` (`舵|手|里`) must NOT coalesce into dangling `["舵手", "里"]`.
            LayeredSourceEntry { entry: SourceEntry { term: "舵".into(), pinyin: "duo".into(), weight: 50_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "手".into(), pinyin: "shou".into(), weight: 500_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "里".into(), pinyin: "li".into(), weight: 500_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "舵手".into(), pinyin: "duo shou".into(), weight: 80_000.0 }, role: LexiconLayerRole::Trusted },
            // Case 4: `同人|创作者` (5/5 non-dangling) must NOT be downgraded to `同人创作|者` (4/5 dangling).
            LayeredSourceEntry { entry: SourceEntry { term: "同人".into(), pinyin: "tong ren".into(), weight: 60_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "创作者".into(), pinyin: "chuang zuo zhe".into(), weight: 30_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "同人创作".into(), pinyin: "tong ren chuang zuo".into(), weight: 90_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "者".into(), pinyin: "zhe".into(), weight: 5_000_000.0 }, role: LexiconLayerRole::Trusted },
            // Case 5: Emitting overlapping tail `计划|有` (`划有` attested) must still record `"计划"`
            // in `seen_dangling_prefixes` so non-overlapping `计划|由` is capped!
            LayeredSourceEntry { entry: SourceEntry { term: "计划".into(), pinyin: "ji hua".into(), weight: 500_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "有".into(), pinyin: "you".into(), weight: 800_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "由".into(), pinyin: "you".into(), weight: 600_000.0 }, role: LexiconLayerRole::Trusted },
            LayeredSourceEntry { entry: SourceEntry { term: "划有".into(), pinyin: "hua you".into(), weight: 5_000.0 }, role: LexiconLayerRole::Trusted },
        ];
        let lex = Lexicon::from_bytes(encode_layered_v5(&layered).unwrap()).unwrap();
        let penalties = BTreeMap::new();

        let mk = |id: u64, term: &str, py: &str, terms: &[&str], tpy: &[&str], cov: usize| Candidate {
            stable_id: id,
            term: term.into(),
            pinyin: py.into(),
            weight: 10.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: cov,
                total_syllables: py.split_ascii_whitespace().count(),
            },
            terms: terms.iter().map(|s| (*s).into()).collect(),
            term_pinyin: tpy.iter().map(|s| (*s).into()).collect(),
        };

        // Cases 1..4 via `insert_t9_pool_cand`:
        let mut ctx = T9PoolContext {
            lexicon: &lex,
            path_penalties: &penalties,
            min_syls: 2,
            weight_cache: HashMap::new(),
            trusted_weight_cache: HashMap::new(),
            processed_raw: HashSet::new(),
        };
        let mut pool = Vec::new();
        let mut idx_map = HashMap::new();

        // 1) RecallOnly whole-entry escalation blocked:
        let c_ro = mk(1, "中按", "zhong an", &["中", "按"], &["zhong", "an"], 0);
        insert_t9_pool_cand(&mut ctx, &mut pool, &mut idx_map, c_ro, CandidateSource::Primary, Some(0)).unwrap();
        assert_eq!(pool[0].0.terms, vec!["中", "按"], "RecallOnly word must not coalesce into whole entry");

        // 2) Unrelated RecallOnly edge (`奇词`, w=150) does NOT block coalescing `["深", "色", "调"]` -> `"深色调"`
        //    AND prefers non-dangling `"深色调"` over dangling `["深色", "调"]`:
        ctx.min_syls = 5;
        let c_unrel = mk(2, "奇词深色调", "qi ci shen se diao", &["奇词", "深", "色", "调"], &["qi ci", "shen", "se", "diao"], 2);
        insert_t9_pool_cand(&mut ctx, &mut pool, &mut idx_map, c_unrel, CandidateSource::Primary, Some(1)).unwrap();
        assert_eq!(pool[1].0.terms, vec!["奇词", "深色调"]);
        assert_eq!(pool[1].0.lexical_coverage.covered_syllables, 5);

        // 3) `1+1+1` (`舵|手|里`) does NOT coalesce into newly dangling `["舵手", "里"]`:
        ctx.min_syls = 3;
        let c_111 = mk(3, "舵手里", "duo shou li", &["舵", "手", "里"], &["duo", "shou", "li"], 0);
        insert_t9_pool_cand(&mut ctx, &mut pool, &mut idx_map, c_111, CandidateSource::Primary, Some(2)).unwrap();
        assert_eq!(pool[2].0.terms, vec!["舵", "手", "里"]);

        // 4) Pool dedup never downgrades `["同人", "创作者"]` (5/5 non-dangling) to `["同人创作", "者"]` (4/5 dangling):
        ctx.min_syls = 5;
        let c_tr_clean = mk(4, "同人创作者", "tong ren chuang zuo zhe", &["同人", "创作者"], &["tong ren", "chuang zuo zhe"], 5);
        let c_tr_dang = mk(4, "同人创作者", "tong ren chuang zuo zhe", &["同人创作", "者"], &["tong ren chuang zuo", "zhe"], 4);
        insert_t9_pool_cand(&mut ctx, &mut pool, &mut idx_map, c_tr_clean, CandidateSource::Primary, Some(3)).unwrap();
        insert_t9_pool_cand(&mut ctx, &mut pool, &mut idx_map, c_tr_dang, CandidateSource::Guided, None).unwrap();
        assert_eq!(pool[3].0.terms, vec!["同人", "创作者"]);
        assert_eq!(pool[3].0.lexical_coverage.covered_syllables, 5);

        // 5) Emitted overlapping tail `计划|有` records `"计划"` in `seen_dangling_prefixes` and caps `计划|由`:
        let lm_bytes = encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("计划".into(), 0.05, 0.5),
                ("有".into(), 0.05, 0.5),
                ("由".into(), 0.04, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('计', 0.04, 0.5),
                ('划', 0.04, 0.5),
                ('有', 0.05, 0.5),
                ('由', 0.04, 0.5),
            ],
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![(2, 3, 0.80, 0.2), (3, 4, 0.40, 0.2), (3, 5, 0.30, 0.2)],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let c_jhy = mk(10, "计划有", "ji hua you", &["计划", "有"], &["ji hua", "you"], 2);
        let c_jhy2 = mk(11, "计划由", "ji hua you", &["计划", "由"], &["ji hua", "you"], 2);
        let base = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 8,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_jhy.clone(), c_jhy2.clone()],
        };
        let rows = vec![(c_jhy, 8), (c_jhy2, 8)];
        let pen = BTreeMap::from([("ji hua you".into(), 0.0)]);
        let pri = BTreeMap::from([("ji hua you".into(), -5.0)]);
        let tail = BTreeMap::from([("ji hua you".into(), false)]);
        let out = rank_t9_candidates(T9EngineRequest {
            lexicon: &lex,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &HashSet::new(),
            context: "",
            converted_prefix: "",
            baseline: &base,
            recall_candidates: &[],
            baseline_rows: &rows,
            prefix_rows: &[],
            path_penalties: &pen,
            path_priors: &pri,
            path_is_tail: &tail,
            path_raw_ends: &BTreeMap::new(),
            locked_syllable_count: 0,
            has_exact_paths: true,
            full_consumed_units: 8,
            limit: 12,
            weights: EngineWeights::default(),
            locks_first: false,
        })
        .unwrap();
        assert_eq!(out[0].candidate.term, "计划有");
        assert!(
            !out.iter().any(|r| r.candidate.term == "计划由"),
            "non-overlapping dangling sibling `计划由` must be capped after `计划有`: {out:?}"
        );
    }

    #[test]
    fn t9_shared_zai_aspect_and_cataphoric_yixia_calibration_and_guards() {
        use ime_lexicon::LexiconLayerRole;
        use ime_lexicon::hybrid_lm::HybridLmBuildInput;
        let entries = vec![
            SourceEntry { term: "你在".into(), pinyin: "ni zai".into(), weight: 488_000.0 },
            SourceEntry { term: "你再".into(), pinyin: "ni zai".into(), weight: 91_000.0 },
            SourceEntry { term: "比较".into(), pinyin: "bi jiao".into(), weight: 300_000.0 },
            SourceEntry { term: "比较一下".into(), pinyin: "bi jiao yi xia".into(), weight: 2_500.0 },
            SourceEntry { term: "确认".into(), pinyin: "que ren".into(), weight: 200_000.0 },
            SourceEntry { term: "确认以下".into(), pinyin: "que ren yi xia".into(), weight: 42_600.0 },
            SourceEntry { term: "确认一下".into(), pinyin: "que ren yi xia".into(), weight: 1_238.8 },
            SourceEntry { term: "楼".into(), pinyin: "lou".into(), weight: 200_000.0 },
            SourceEntry { term: "在楼下".into(), pinyin: "zai lou xia".into(), weight: 11_805.0 },
            SourceEntry { term: "楼下".into(), pinyin: "lou xia".into(), weight: 100_000.0 },
            SourceEntry { term: "下".into(), pinyin: "xia".into(), weight: 600_000.0 },
            SourceEntry { term: "一下".into(), pinyin: "yi xia".into(), weight: 600_000.0 },
            SourceEntry { term: "以下".into(), pinyin: "yi xia".into(), weight: 500_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(HybridLmBuildInput {
                words: vec![("<unk>".into(), 1e-6, 0.9), ("<s>".into(), 1e-4, 0.9)],
                chars: vec![
                    ('\0', 1e-6, 0.9),
                    ('\x01', 1e-4, 0.9),
                    ('你', 0.05, 0.5),
                    ('在', 0.08, 0.5),
                    ('再', 0.02, 0.5),
                    ('比', 0.03, 0.5),
                    ('较', 0.03, 0.5),
                    ('确', 0.03, 0.5),
                    ('认', 0.03, 0.5),
                    ('一', 0.05, 0.5),
                    ('以', 0.05, 0.5),
                    ('下', 0.05, 0.5),
                    ('楼', 0.03, 0.5),
                ],
                word_bigrams: vec![],
                word_trigrams: vec![],
                char_bigrams: vec![(2, 3, 0.50, 0.2), (2, 4, 0.10, 0.2)],
                char_trigrams: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        let mk = |id: u64, term: &str, py: &str, terms: &[&str], tpy: &[&str], cov: usize, w: f32| {
            Candidate {
                stable_id: id,
                term: term.into(),
                pinyin: py.into(),
                weight: w,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: cov,
                    total_syllables: py.split_ascii_whitespace().count(),
                },
                terms: terms.iter().map(|s| (*s).into()).collect(),
                term_pinyin: tpy.iter().map(|s| (*s).into()).collect(),
            }
        };
        let personal = HashSet::new();

        // 1. T9 M2-C1 soft calibration promotes `你再比较下` over `你在比较下` without marking chimera.
        let c1 = mk(1, "你在比较下", "ni zai bi jiao xia", &["你在", "比较", "下"], &["ni zai", "bi jiao", "xia"], 4, 22.2);
        let c2 = mk(2, "你再比较下", "ni zai bi jiao xia", &["你再", "比较", "下"], &["ni zai", "bi jiao", "xia"], 4, 20.5);
        let base = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 14,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c1.clone(), c2.clone()],
        };
        let rows = vec![(c1.clone(), 14), (c2.clone(), 14)];
        let req = T9EngineRequest {
            lexicon: &lex,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal,
            context: "",
            converted_prefix: "",
            baseline: &base,
            recall_candidates: &[],
            baseline_rows: &rows,
            prefix_rows: &[],
            path_penalties: &BTreeMap::from([("ni zai bi jiao xia".into(), 0.0)]),
            path_priors: &BTreeMap::from([("ni zai bi jiao xia".into(), -7.0)]),
            path_is_tail: &BTreeMap::from([("ni zai bi jiao xia".into(), false)]),
            path_raw_ends: &BTreeMap::new(),
            locked_syllable_count: 0,
            has_exact_paths: true,
            full_consumed_units: 14,
            limit: 12,
            weights: EngineWeights::default(),
            locks_first: false,
        };
        let (scored, _) = score_t9_pool(
            &req,
            vec![
                (c1, CandidateSource::Primary, Some(0), 22.2),
                (c2, CandidateSource::Primary, Some(1), 20.5),
            ],
            &HashMap::new(),
            "",
            &[],
            5,
            false,
        );
        assert!(scored[1].final_score > scored[0].final_score);
        assert!(!scored[0].chimera_penalized, "M2-C1 must remain a soft penalty");

        // 2. T9 M2-A marks dangling `你在确认以下` as chimera while promoting `你再确认一下`.
        let q1 = mk(3, "你在确认以下", "ni zai que ren yi xia", &["你在", "确认以下"], &["ni zai", "que ren yi xia"], 6, 25.0);
        let q2 = mk(4, "你再确认一下", "ni zai que ren yi xia", &["你再", "确认一下"], &["ni zai", "que ren yi xia"], 6, 21.0);
        let (scored_q, _) = score_t9_pool(
            &req,
            vec![
                (q1, CandidateSource::Primary, Some(0), 25.0),
                (q2, CandidateSource::Primary, Some(1), 21.0),
            ],
            &HashMap::new(),
            "",
            &[],
            6,
            false,
        );
        assert!(scored_q[0].chimera_penalized, "M2-A dangling 确认以下 must set chimera_penalized");
        assert!(scored_q[1].final_score > scored_q[0].final_score);

        // 3. Guard `你在楼下` stays untouched and beats `你再楼下`.
        let g1 = mk(5, "你在楼下", "ni zai lou xia", &["你在", "楼下"], &["ni zai", "lou xia"], 4, 22.0);
        let g2 = mk(6, "你再楼下", "ni zai lou xia", &["你再", "楼下"], &["ni zai", "lou xia"], 4, 20.0);
        let (scored_g, _) = score_t9_pool(
            &req,
            vec![
                (g1, CandidateSource::Primary, Some(0), 22.0),
                (g2, CandidateSource::Primary, Some(1), 20.0),
            ],
            &HashMap::new(),
            "",
            &[],
            4,
            false,
        );
        assert!(!scored_g[0].chimera_penalized);
        assert!(scored_g[0].final_score > scored_g[1].final_score);
    }

    #[cfg(feature = "ort")]
    #[test]
    fn real_assets_t9_zai_probes_14() {
        let mut asset_dir: Option<std::path::PathBuf> = std::env::var_os("CNIME_TEST_ASSETS_DIR")
            .map(std::path::PathBuf::from)
            .filter(|p| {
                p.join("system.lexicon").is_file()
                    && p.join("model-runtime/lattice-lm.bin").is_file()
                    && p.join("model-runtime/onnxruntime.dll").is_file()
                    && p.join("model-runtime/primary-neural.onnx").is_file()
                    && p.join("model-runtime/primary-neural-vocab.json").is_file()
            });
        if asset_dir.is_none() {
            let install_root = std::path::Path::new(r"C:\Program Files\MaNongIme");
            if let Ok(raw) = std::fs::read_to_string(install_root.join("engine-current.json"))
                && let Some(after_key) = raw.split("\"version_directory\"").nth(1)
                && let Some(after_colon) = after_key.split(':').nth(1)
                && let Some(ver_rel) = after_colon.split('"').nth(1)
                && !ver_rel.is_empty()
                && !ver_rel.contains("..")
            {
                let active = install_root.join(ver_rel);
                if active.join("system.lexicon").is_file()
                    && active.join("model-runtime/lattice-lm.bin").is_file()
                    && active.join("model-runtime/onnxruntime.dll").is_file()
                    && active.join("model-runtime/primary-neural.onnx").is_file()
                    && active.join("model-runtime/primary-neural-vocab.json").is_file()
                {
                    asset_dir = Some(active);
                }
            }
        }
        let Some(files) = asset_dir else {
            return;
        };
        let mut lexicon =
            Lexicon::open(&files.join("system.lexicon")).expect("open system.lexicon");
        let lm = std::sync::Arc::new(
            HybridLanguageModel::open(&files.join("model-runtime/lattice-lm.bin"))
                .expect("open lattice-lm.bin"),
        );
        let rule = ime_lexicon::standalone_table::DEFAULT_STANDALONE_TERMS;
        lexicon.set_standalone_extension(Some(ime_lexicon::StandaloneExtension {
            characters: ime_lexicon::standalone_table::characters(&rule),
            reach: ime_lexicon::standalone_table::STANDALONE_REACH,
            edges: rule.edges,
            results: rule.results,
        }));
        lexicon.set_word_transition_model(
            std::sync::Arc::clone(&lm) as std::sync::Arc<dyn ime_lexicon::WordTransitionModel>
        );
        let Ok(model) = crate::NeuralLanguageModel::load(
            &files.join("model-runtime/onnxruntime.dll"),
            &files.join("model-runtime/primary-neural.onnx"),
            &files.join("model-runtime/primary-neural-vocab.json"),
            1,
        ) else {
            return;
        };
        let neural_mtx = Mutex::new(model);
        let personal = HashSet::new();

        // All 14 probes from `cnime-research/benchmarks/zai-disambiguation-v1/t9-zai-probes.jsonl`.
        // Note on `t9-zai-07` (`92424542694942`): unpinned digits collide with higher-prior reading
        // `zai ci jian yi xia` (`在此建议下`), so unpinned surfaces `再比较一下` at #2 (zero `forbidden`
        // `在比较一下`), while locking `zai` + `bi` resolves `再比较一下` at #1.
        type T9ZaiProbe<'a> = (&'a str, &'a str, &'a str, &'a str, usize, &'a [&'a str], bool);
        let probes: [T9ZaiProbe<'_>; 20] = [
            ("t9-zai-01", "64924245426942", "1和2你再比较下？ 1和2", "你再比较下", 1, &["你在比较下"], false),
            ("t9-zai-02", "64924245426942", "", "你再比较下", 1, &["你在比较下"], false),
            ("t9-zai-03", "6492424542694942", "", "你再比较一下", 1, &["你在比较一下"], false),
            ("t9-zai-04", "64924526942", "", "你再看下", 1, &["你在看下"], true),
            ("t9-zai-05", "6492478373694942", "", "你再确认一下", 1, &["你在确认一下", "你在确认以下", "你再确认以下"], true),
            ("t9-zai-06", "96924245426942", "", "我再比较下", 1, &["我在比较下"], false),
            ("t9-zai-07", "92424542694942", "", "再比较一下", 2, &["在比较一下"], false),
            ("t9-zai-08", "92478373694942", "", "再确认一下", 1, &["在确认以下", "在确认一下"], true),
            ("t9-zai-09", "64924568942", "", "你在楼下", 1, &["你再楼下"], true),
            ("t9-zai-10", "9242264948942", "", "在帮助下", 1, &["再帮助下"], true),
            ("t9-zai-11", "924944326942", "", "在指导下", 1, &["再指导下"], true),
            ("t9-zai-12", "92454252694942", "", "在家看一下", 1, &["再家看一下"], true),
            ("t9-zai-13", "64924426743663", "", "你在干什么", 1, &[], true),
            ("t9-zai-14", "726642694942", "", "三年以下", 1, &["三年一下"], true),
            // Round 1 P0/P1 sync regression guards on T9:
            ("t9-zai-r1-xianzai", "942692442494942", "", "现在改一下", 1, &["先再改一下"], false),
            ("t9-zai-r1-yanjiusheng", "9265487436494942", "", "研究生以下", 1, &["研究生一下"], true),
            ("t9-zai-r1-tazaizuoxia", "82924986942", "", "他在坐下", 1, &["他再坐下", "他在座下"], false),
            // Carbon Phase 5 P0-1 locative/temporal guards on T9:
            ("t9-zai-c5-qianmianxia", "9692474266426942", "", "我在前面下", 1, &["我再前面下"], false),
            ("t9-zai-c5-houmianxia", "969244686426942", "", "我在后面下", 1, &["我再后面下"], false),
            ("t9-zai-c5-xiawuxia", "9692494298942", "", "我在下午下", 1, &["我再下午下"], false),
        ];
        for (id, digits, ctx, target, max_rank, forbidden, require_no_neural_top1) in probes {
            let mut dec = ime_lexicon::IncrementalDecoder::default();
            let t9 = dec
                .resolve_t9(&lexicon, &[], digits, 16, 16, ime_lexicon::T9Weights::default())
                .expect("resolve_t9");
            let res = t9.resolution.expect("t9 resolution");
            let full_units = t9.consumed_digits_bytes;
            let baseline_rows: Vec<(Candidate, usize)> = res
                .candidates
                .iter()
                .map(|c| (c.clone(), full_units))
                .collect();
            let out_n = rank_t9_candidates(T9EngineRequest {
                lexicon: &lexicon,
                hybrid_lm: &lm,
                neural: Some(&neural_mtx),
                user_data: None,
                time_bucket: 0,
                personal_term_ids: &personal,
                context: ctx,
                converted_prefix: "",
                baseline: &res,
                recall_candidates: &t9.recall_candidates,
                baseline_rows: &baseline_rows,
                prefix_rows: &t9.prefix_candidates,
                path_penalties: &t9.path_penalties,
                path_priors: &t9.path_priors,
                path_is_tail: &t9.path_is_tail,
                path_raw_ends: &t9.path_raw_ends,
                locked_syllable_count: 0,
                has_exact_paths: t9.has_exact_paths,
                full_consumed_units: full_units,
                limit: 12,
                weights: EngineWeights::for_large_neural(),
                locks_first: false,
            })
            .expect("rank_t9_candidates_neural");
            let top5_n: Vec<String> = out_n.iter().take(5).map(|r| r.candidate.term.clone()).collect();
            assert!(
                top5_n[..max_rank.min(top5_n.len())].iter().any(|t| t == target),
                "{id} (neural) expected {target} within top-{max_rank}, got {top5_n:?}"
            );
            assert!(
                !forbidden.iter().any(|f| top5_n[..max_rank.min(top5_n.len())].iter().any(|t| t == f)),
                "{id} (neural) hit forbidden {forbidden:?} in top-{max_rank}: {top5_n:?}"
            );

            if require_no_neural_top1 {
                let out_no_n = rank_t9_candidates(T9EngineRequest {
                    lexicon: &lexicon,
                    hybrid_lm: &lm,
                    neural: None,
                    user_data: None,
                    time_bucket: 0,
                    personal_term_ids: &personal,
                    context: ctx,
                    converted_prefix: "",
                    baseline: &res,
                    recall_candidates: &t9.recall_candidates,
                    baseline_rows: &baseline_rows,
                    prefix_rows: &t9.prefix_candidates,
                    path_penalties: &t9.path_penalties,
                    path_priors: &t9.path_priors,
                    path_is_tail: &t9.path_is_tail,
                    path_raw_ends: &t9.path_raw_ends,
                    locked_syllable_count: 0,
                    has_exact_paths: t9.has_exact_paths,
                    full_consumed_units: full_units,
                    limit: 12,
                    weights: EngineWeights::default(),
                    locks_first: false,
                })
                .expect("rank_t9_candidates_no_neural");
                let top5_no_n: Vec<String> = out_no_n.iter().take(5).map(|r| r.candidate.term.clone()).collect();
                assert_eq!(
                    top5_no_n[0], target,
                    "{id} (no-neural) expected #1 {target}, got {top5_no_n:?}"
                );
            }
        }

        // Verify `t9-zai-07` with locked reading prefix `["zai", "bi"]` + remaining `"542694942"` -> #1 `再比较一下`.
        let mut dec = ime_lexicon::IncrementalDecoder::default();
        let locked = vec!["zai".to_owned(), "bi".to_owned()];
        let t9_locked = dec
            .resolve_t9(&lexicon, &locked, "542694942", 16, 16, ime_lexicon::T9Weights::default())
            .expect("resolve_t9_locked");
        let res_l = t9_locked.resolution.expect("locked resolution");
        let full_l = locked.len() + t9_locked.consumed_digits_bytes;
        let rows_l: Vec<(Candidate, usize)> = res_l.candidates.iter().map(|c| (c.clone(), full_l)).collect();
        let out_l = rank_t9_candidates(T9EngineRequest {
            lexicon: &lexicon,
            hybrid_lm: &lm,
            neural: Some(&neural_mtx),
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal,
            context: "",
            converted_prefix: "",
            baseline: &res_l,
            recall_candidates: &t9_locked.recall_candidates,
            baseline_rows: &rows_l,
            prefix_rows: &t9_locked.prefix_candidates,
            path_penalties: &t9_locked.path_penalties,
            path_priors: &t9_locked.path_priors,
            path_is_tail: &t9_locked.path_is_tail,
            path_raw_ends: &t9_locked.path_raw_ends,
            locked_syllable_count: locked.len(),
            has_exact_paths: t9_locked.has_exact_paths,
            full_consumed_units: full_l,
            limit: 12,
            weights: EngineWeights::for_large_neural(),
            locks_first: false,
        })
        .expect("rank_t9_locked");
        assert_eq!(out_l[0].candidate.term, "再比较一下", "locked t9-zai-07 must rank 再比较一下 #1");
    }

    #[test]
    fn t9_post_anchor_short_noise_filter_removes_true_gap_noise_and_protects_invariants() {
        // Synthetic 9-digit input `542482458`: min_syls = 3 (`jia huai ju`), while 4-syllable
        // `ji chu ci ku` (`基础|词库`) wins #1 anchor despite `-7.0` extra_segmentation_cost.
        let entries = vec![
            SourceEntry { term: "基".into(), pinyin: "ji".into(), weight: 500_000.0 },
            SourceEntry { term: "础".into(), pinyin: "chu".into(), weight: 500_000.0 },
            SourceEntry { term: "词".into(), pinyin: "ci".into(), weight: 500_000.0 },
            SourceEntry { term: "库".into(), pinyin: "ku".into(), weight: 500_000.0 },
            SourceEntry { term: "基础".into(), pinyin: "ji chu".into(), weight: 9_000_000.0 },
            SourceEntry { term: "词库".into(), pinyin: "ci ku".into(), weight: 9_000_000.0 },
            // 3-syllable pieces on `jia huai ju`:
            SourceEntry { term: "加".into(), pinyin: "jia".into(), weight: 300_000.0 },
            SourceEntry { term: "坏".into(), pinyin: "huai".into(), weight: 300_000.0 },
            SourceEntry { term: "疽".into(), pinyin: "ju".into(), weight: 50_000.0 },
            SourceEntry { term: "坏疽".into(), pinyin: "huai ju".into(), weight: 20_000.0 },
            // Whole 3-char dictionary entry (must be protected by `!is_whole`):
            SourceEntry { term: "家怀菊".into(), pinyin: "jia huai ju".into(), weight: 400.0 },
            // Strong 3-syllable non-whole competitor (`true_gap < 9.0`, must survive):
            SourceEntry { term: "佳".into(), pinyin: "jia".into(), weight: 4_000_000.0 },
            SourceEntry { term: "怀句".into(), pinyin: "huai ju".into(), weight: 4_000_000.0 },
            // Weak 3-syllable non-whole personal entry (must be protected by `!rc.is_personal`):
            SourceEntry { term: "甲".into(), pinyin: "jia".into(), weight: 50_000.0 },
            SourceEntry { term: "淮居".into(), pinyin: "huai ju".into(), weight: 15_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("基础".into(), 0.25, 0.5),
                ("词库".into(), 0.25, 0.5),
                ("佳".into(), 0.20, 0.5),
                ("怀句".into(), 0.20, 0.5),
                ("加".into(), 0.05, 0.5),
                ("坏疽".into(), 0.01, 0.5),
                ("家怀菊".into(), 0.01, 0.5),
                ("甲".into(), 0.01, 0.5),
                ("淮居".into(), 0.01, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('基', 0.1, 0.5),
                ('础', 0.1, 0.5),
                ('词', 0.1, 0.5),
                ('库', 0.1, 0.5),
                ('佳', 0.1, 0.5),
                ('怀', 0.1, 0.5),
                ('句', 0.1, 0.5),
                ('加', 0.05, 0.5),
                ('坏', 0.05, 0.5),
                ('疽', 0.05, 0.5),
                ('家', 0.05, 0.5),
                ('菊', 0.05, 0.5),
                ('甲', 0.05, 0.5),
                ('淮', 0.05, 0.5),
                ('居', 0.05, 0.5),
            ],
            word_bigrams: vec![(2, 3, 0.9, 0.1), (4, 5, 0.6, 0.2)],
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 3, 0.8, 0.1),
                (3, 4, 0.8, 0.1),
                (4, 5, 0.8, 0.1),
                (6, 7, 0.7, 0.2),
                (7, 8, 0.7, 0.2),
                (9, 10, 0.3, 0.4),
                (10, 11, 0.3, 0.4),
                (12, 7, 0.3, 0.4),
                (7, 13, 0.3, 0.4),
                (14, 15, 0.3, 0.4),
                (15, 16, 0.3, 0.4),
            ],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();

        let mk_cand = |term: &str, pinyin: &str, terms: Vec<&str>, term_py: Vec<&str>, weight: f32| {
            let syls = pinyin.split_ascii_whitespace().count();
            let covered = terms.iter().filter(|t| t.chars().count() >= 2).map(|t| t.chars().count()).sum::<usize>();
            Candidate {
                stable_id: ime_lexicon::stable_candidate_id(term, pinyin),
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: ime_lexicon::LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: covered,
                    total_syllables: syls,
                },
                terms: terms.into_iter().map(str::to_owned).collect(),
                term_pinyin: term_py.into_iter().map(str::to_owned).collect(),
            }
        };

        let anchor_cand = mk_cand("基础词库", "ji chu ci ku", vec!["基础", "词库"], vec!["ji chu", "ci ku"], 14.0);
        let noise_cand = mk_cand("加坏疽", "jia huai ju", vec!["加", "坏疽"], vec!["jia", "huai ju"], 10.5);
        let whole_cand = mk_cand("家怀菊", "jia huai ju", vec!["家怀菊"], vec!["jia huai ju"], 10.5);
        let personal_cand = mk_cand("甲淮居", "jia huai ju", vec!["甲", "淮居"], vec!["jia", "huai ju"], 10.5);
        let close_cand = mk_cand("佳怀句", "jia huai ju", vec!["佳", "怀句"], vec!["jia", "huai ju"], 13.8);

        let baseline = CandidateResolution {
            consumed_input_bytes: 9,
            candidates: vec![
                anchor_cand.clone(),
                close_cand.clone(),
                noise_cand.clone(),
                whole_cand.clone(),
                personal_cand.clone(),
            ],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), 9))
            .collect();
        let path_penalties = BTreeMap::from([
            ("ji chu ci ku".to_owned(), 0.0_f32),
            ("jia huai ju".to_owned(), 0.0_f32),
        ]);
        let path_priors = BTreeMap::from([
            ("ji chu ci ku".to_owned(), -7.0_f32),
            ("jia huai ju".to_owned(), -6.8_f32),
        ]);
        let path_is_tail = BTreeMap::from([
            ("ji chu ci ku".to_owned(), false),
            ("jia huai ju".to_owned(), false),
        ]);
        let path_raw_ends = BTreeMap::from([
            ("ji chu ci ku".to_owned(), vec![2, 5, 7, 9]),
            ("jia huai ju".to_owned(), vec![3, 7, 9]),
        ]);
        // Protect personal_cand via `personal_term_ids`, while locking `anchor_cand` as #1 (not personal)
        // so `anchor_syls = 4 > min_syls = 3` and `personal_cand` is evaluated inside the Tier-0 loop.
        let personal = HashSet::from([personal_cand.stable_id]);
        let out = rank_t9_candidates(T9EngineRequest {
            lexicon: &lexicon,
            hybrid_lm: &lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: &personal,
            context: "",
            converted_prefix: "",
            baseline: &baseline,
            recall_candidates: &baseline.candidates,
            baseline_rows: &baseline_rows,
            prefix_rows: &[],
            path_penalties: &path_penalties,
            path_priors: &path_priors,
            path_is_tail: &path_is_tail,
            path_raw_ends: &path_raw_ends,
            locked_syllable_count: 0,
            has_exact_paths: true,
            full_consumed_units: 9,
            limit: 12,
            weights: EngineWeights::default(),
            locks_first: true,
        })
        .expect("rank_t9_candidates");
        let terms: Vec<&str> = out.iter().map(|r| r.candidate.term.as_str()).collect();
        assert_eq!(terms[0], "基础词库", "#1 anchor must stay top: {terms:?}");
        assert!(
            !terms.contains(&"加坏疽"),
            "3-syl non-whole non-personal short noise with true_gap >= 9.0 must be filtered: {terms:?}"
        );
        assert!(
            terms.contains(&"家怀菊"),
            "whole 3-syl dictionary word must be protected: {terms:?}"
        );
        assert!(
            terms.contains(&"甲淮居"),
            "personal 3-syl candidate must be protected: {terms:?}"
        );
        assert!(
            terms.contains(&"佳怀句"),
            "3-syl candidate with true_gap < 9.0 must survive: {terms:?}"
        );
    }
}
