#![forbid(unsafe_code)]

pub mod t9;
pub mod structured_adjacency;

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::Mutex;

pub use t9::{T9EngineRequest, rank_t9_and_format};

use ime_context::{
    ContextFeaturesV2, StructuredBoundaryExtractor, StructuredContextSlots,
};
use ime_lexicon::hybrid_lm::HybridLanguageModel;
use ime_lexicon::{
    Candidate, CandidateResolution, CandidateResolutionKind, CandidateScoreKind, DecodeResult,
    LanguageGuidedOptions, Lexicon, LexiconLayerRole, stable_candidate_id,
};
#[cfg(feature = "ort")]
use ime_model_ort::{MAX_NEURAL_CANDIDATE_CHARACTERS, MAX_NEURAL_CANDIDATES, NeuralLanguageModel};
use ime_user_data::UserData;

#[cfg(not(feature = "ort"))]
#[derive(Debug)]
pub enum NeuralLanguageModel {}

/// Static fusion weights calibrated for the unified 3-stage IME ranking pipeline.
/// All stages share a monotonic log-probability scale without dynamic gate overrides.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EngineWeights {
    pub lm_weight: f32,
    pub collocation_weight: f32,
    pub association_weight: f32,
    pub right_context_weight: f32,
    pub neural_weight: f32,
    pub user_weight: f32,
    pub guided_language_weight: f32,
    pub neural_top_k: usize,
    pub neural_edge_budget: usize,
    pub promotion_margin: f32,
    pub fragmentation_margin: f32,
    pub fallback_window: f32,
    pub word_window: f32,
    pub max_composed_alternatives: usize,
    pub single_syllable_margin: f32,
    pub held_exact_margin: f32,
    pub exact_yield_margin: f32,
    pub exact_yield_fluency_per_syl: f32,
    pub right_context_margin: f32,
}

impl Default for EngineWeights {
    fn default() -> Self {
        Self {
            lm_weight: 0.70,
            collocation_weight: 0.50,
            association_weight: 1.0,
            right_context_weight: 1.0,
            neural_weight: 1.15,
            user_weight: 2.0,
            guided_language_weight: 0.90,
            neural_top_k: 8,
            neural_edge_budget: 128,
            promotion_margin: 1.6,
            fragmentation_margin: 3.0,
            fallback_window: 6.0,
            word_window: 24.0,
            max_composed_alternatives: 2,
            single_syllable_margin: 5.0,
            held_exact_margin: 8.0,
            exact_yield_margin: 6.0,
            exact_yield_fluency_per_syl: -5.5,
            right_context_margin: 5.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CandidateSource {
    Primary,
    Recall,
    Guided,
    Substitution,
}

#[derive(Clone, Debug)]
pub(crate) struct RankedCandidate {
    pub(crate) candidate: Candidate,
    pub(crate) source: CandidateSource,
    pub(crate) primary_rank: Option<usize>,
    pub(crate) lexical_score: f32,
    pub(crate) char_lp: f32,
    pub(crate) unknown_chars: bool,
    pub(crate) covered_syllables: usize,
    pub(crate) stage1_score: f32,
    pub(crate) struct_bonus: f32,
    pub(crate) neural_score: f32,
    pub(crate) user_score: f32,
    pub(crate) final_score: f32,
    pub(crate) is_personal: bool,
    pub(crate) has_whole_entry: bool,
    pub(crate) chimera_penalized: bool,
}

/// Optional long-range semantic association scoring closure `(context, candidate) -> score`.
pub type AssociationScorer<'a> = &'a dyn Fn(&str, &str) -> f32;

pub struct EngineRequest<'a> {
    pub lexicon: &'a Lexicon,
    pub hybrid_lm: &'a HybridLanguageModel,
    pub neural: Option<&'a Mutex<NeuralLanguageModel>>,
    pub user_data: Option<&'a UserData>,
    pub time_bucket: u32,
    pub personal_term_ids: &'a HashSet<u64>,
    pub raw_pinyin: &'a str,
    pub context: &'a str,
    pub converted_prefix: &'a str,
    pub document_right_context: &'a str,
    pub baseline: &'a CandidateResolution,
    pub recall_candidates: &'a [Candidate],
    pub baseline_rows: &'a [(Candidate, usize)],
    pub limit: usize,
    pub weights: EngineWeights,
    pub locks_first: bool,
    pub locks_homepage: bool,
    pub association_scorer: Option<AssociationScorer<'a>>,
    pub explicit_literal_in_context: bool,
    pub ephemeral_penalties: Option<&'a HashMap<u64, f32>>,
}

/// Executes the unified 3-stage IME decoding and ranking pipeline:
/// 1. Tolerant lattice + pruned Hybrid Word/Char MKN 3-gram scoring (`Unified Exact/Decoded`)
/// 2. Single static-weight contextual neural scorer + `ime-user-data` personalization
/// 3. Deterministic unified-score tiered candidate window formatting
pub fn rank_and_format(req: EngineRequest<'_>) -> io::Result<Vec<(Candidate, usize)>> {
    rank_and_format_with_soft_carry(req, "", 0.0)
}

fn structured_adjacency_disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| {
        std::env::var_os("CNIME_TEST_STRUCTURED_ADJACENCY_OFF")
            .as_deref()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

/// Executes the unified 3-stage IME decoding and ranking pipeline with optional soft dialogue
/// carry-over context used only when the active input field has no immediate left context.
pub fn rank_and_format_with_soft_carry(
    req: EngineRequest<'_>,
    soft_carry_context: &str,
    soft_carry_weight: f32,
) -> io::Result<Vec<(Candidate, usize)>> {
    if req.limit == 0 || req.baseline_rows.is_empty() {
        return Ok(req.baseline_rows.iter().take(req.limit).cloned().collect());
    }
    let full = req.raw_pinyin.len();
    let complete_rows: Vec<(usize, &Candidate)> = req
        .baseline_rows
        .iter()
        .enumerate()
        .filter(|(_, (c, cons))| *cons == full && c.term.chars().all(han))
        .map(|(idx, (c, _))| (idx, c))
        .collect();

    if complete_rows.first().is_none_or(|(idx, _)| *idx != 0) {
        return Ok(req.baseline_rows.iter().take(req.limit).cloned().collect());
    }

    let syllables = complete_rows[0]
        .1
        .pinyin
        .split_ascii_whitespace()
        .count()
        .max(1);
    let combined_ctx = format!("{}{}", req.context, req.converted_prefix);
    let han_ctx = context_has_han_tail(&combined_ctx);
    let mut structured_slots = if !req.locks_first
        && !req.locks_homepage
        && !req.explicit_literal_in_context
        && !structured_adjacency_disabled()
    {
        StructuredBoundaryExtractor::extract(&combined_ctx, req.document_right_context)
    } else {
        StructuredContextSlots::default()
    };

    let soft_clause = if req.context.is_empty()
        && req.converted_prefix.is_empty()
        && !soft_carry_context.is_empty()
        && soft_carry_weight > 0.0
        && !req.locks_first
        && !req.locks_homepage
        && !req.explicit_literal_in_context
    {
        build_soft_carry_clause(soft_carry_context)
    } else {
        String::new()
    };
    let intra_clause_ctx = !han_ctx
        && !req.locks_first
        && !req.locks_homepage
        && !req.explicit_literal_in_context
        && context_has_intra_sentence_han_clause(&combined_ctx);
    let soft_active = !soft_clause.is_empty() || intra_clause_ctx;
    let soft_weight = if !soft_clause.is_empty() {
        soft_carry_weight.clamp(0.0, 1.0)
    } else if intra_clause_ctx {
        1.0
    } else {
        0.0
    };

    if req.context.is_empty()
        && req.converted_prefix.is_empty()
        && req.document_right_context.is_empty()
        && !soft_clause.is_empty()
        && !soft_clause.chars().any(han)
        && structured_slots.active_slots.is_empty()
        && !req.locks_first
        && !req.locks_homepage
        && !req.explicit_literal_in_context
        && !structured_adjacency_disabled()
    {
        let carry_probe = format!("{soft_clause} ");
        structured_slots = StructuredBoundaryExtractor::extract(&carry_probe, "");
        structured_slots.scale_weights(0.6 * soft_weight.clamp(0.35, 1.0));
    }

    if syllables < 2 {
        return rank_single_syllable(
            &req,
            &complete_rows,
            &combined_ctx,
            han_ctx,
            &structured_slots,
        );
    }

    let (mut ranked, whole_trusted) = stage1_collect_and_score(
        &req,
        &complete_rows,
        &combined_ctx,
        han_ctx,
        soft_active,
        syllables,
        &structured_slots,
    )?;
    if ranked.is_empty() {
        return Ok(req.baseline_rows.iter().take(req.limit).cloned().collect());
    }

    stage2_score_contextual(
        &req,
        &mut ranked,
        &combined_ctx,
        &soft_clause,
        soft_weight,
        syllables,
        han_ctx,
        &structured_slots,
    );
    let top_idx = select_top_candidate_with_soft_carry(
        &req,
        &ranked,
        &whole_trusted,
        &combined_ctx,
        han_ctx,
        soft_weight,
        syllables,
        &structured_slots,
    );
    let top_idx = apply_document_right_context(
        &req,
        &ranked,
        &whole_trusted,
        &combined_ctx,
        &soft_clause,
        syllables,
        top_idx,
    );

    stage3_format_window(&req, ranked, &whole_trusted, top_idx, syllables)
}

fn build_soft_carry_clause(soft_carry_context: &str) -> String {
    let chars: Vec<char> = soft_carry_context.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(32)..].iter().collect();
    let mut trimmed = tail.trim_end().to_owned();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.chars().next_back().is_some_and(han) {
        trimmed.push('，');
    }
    trimmed
}

pub(crate) fn han(ch: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&ch) || ('\u{4e00}'..='\u{9fff}').contains(&ch)
}

pub(crate) fn context_has_han_tail(context: &str) -> bool {
    context.chars().next_back().is_some_and(han)
}

/// Returns `true` when the active sentence ends with intra-sentence clause punctuation
/// (`，`, `,`, `、`, `：`, `:`) preceded by at least two Han characters in the same sentence,
/// so comma-separated clauses keep contextual recall and promotion active without disabling
/// short-word dictionary holds across terminal sentence boundaries.
pub(crate) fn context_has_intra_sentence_han_clause(context: &str) -> bool {
    let sentence_tail = context
        .rsplit(['。', '！', '？', '；', '!', '?', ';', '\n', '\r'])
        .next()
        .unwrap_or("");
    let trimmed = sentence_tail.trim_end_matches([' ', '\u{3000}']);
    let Some(last) = trimmed.chars().next_back() else {
        return false;
    };
    if !matches!(last, '，' | ',' | '、' | '：' | ':') {
        return false;
    }
    let prefix = trimmed.trim_end_matches(['，', ',', '、', '：', ':', ' ', '\u{3000}']);
    prefix.chars().filter(|&ch| han(ch)).count() >= 2
}

pub(crate) fn association_clause(context: &str) -> String {
    let clause = context
        .rsplit(['。', '！', '？', '；', '!', '?', ';', '\n', '\r'])
        .next()
        .unwrap_or("");
    let chars: Vec<char> = clause.chars().collect();
    chars[chars.len().saturating_sub(24)..].iter().collect()
}

const BOUND_CHARS: &str = "\
     哈国天子生学发成分家行定们自作现度法方化面电同动机理主合体应部明性经公物间样工实\
     关进什力量然业数种位次民十特结安文重制期系觉知政意通代谢情产直气平海形感员入利果\
     喜乐计场己怎建提程设立常欢接影管教世反门保候品件流身运解些活统质战色口务友几空院\
     试构示级规交目认料记格模界据校研布标导展资准收始油司服节持师术联传具复演温究视题\
     义测府广列备调造技社香士增论效参证确速验权办响显音思注首观议整根存决专容必游眼告\
     置赛素阳续支朋曲积京商湾领材失境命望步采许害息致际限象况降历推纪密言委价例域施育\
     护职精营呵艺划射功终识农击引居客织嘿消析围案优医控移适济吸孩责般粒举附预征创检防\
     争午助协律评简幸括继念衣止承企嘻绝监异录似洲独势婚陆众落述航突稳诉紧印担察毕溶批\
     径皇严遇宣习肯督昨估颗户序典激污险执择慕讨劳审坚销沉警财扩损浓筑束舍策免央频革探\
     遗努闻释予尺厉裂逐羡临益训概弃符申购渐竟虑误阻刻旋否络辑盟股暴拥售植漂乎拟餐迎鲜\
     授判顾疗缩答触描阴违亡阵础默献玻呼融恭惜途综摄凝貌庭挥燃婆衡寸漫塑轨址秘操璃危陷\
     汽恐幕娘促迹循享障罚疑避映竞睛妇徒访殖税讯隙螺刑趣侵腐迫蚀涉措伙媒耗励援械梯忆龄\
     递壤毫眠荐稀扰匀趋姨倾绩肚暂夺驱贡怜册偿殊辐辈厦恢爵刊捕繁鉴肤贸垃疫圾俗圳逝愉炼\
     衍详谋忽糕萄纤灾幻纠彼欺暑患颁腊览誉诞诱旦抑疾碍杭奋绪袖宵遵慰烷苹矩浙悔篮妒啡谐\
     疆跃询娱阅宙履乳嫉滋辩擦矿怖畜棉羞筹乏株荧悉纷厘瞬谅疲胁逻舶燥狱悠揭诊尴厨侦叛陕\
     荡隧寂骤胀厕禽涯践踪缴饺拾淀掘歉萃搅郊寞榴媳泄膨悄擅惑勉歧驳账丈侣溃讼姻噪饲恼蜗\
     橡拘乾咨脾漠憾潇巾焚晰粹蔽惧氛愤俯骄掩唤谊矫谣玫凰斥耦瑰擎膀厢慨惩俘辱募讽蔬孢茫\
     愧汰牲鄙缔蹈耻肪唧贷寓汕厥嘲琐纺阐簧倡馈拯稣奠椭奢姥葩酵酬牺菩浏匆匙溯柠祷馏翌谎\
     摧哺骚睫犀锚弛翡蕉猥啮檬腺沦腓伺恍葫缆顷菠衷嗓蝴妨昧馒柬瑚蠕噩烛莞惚僚";

fn is_bound_han(ch: char) -> bool {
    BOUND_CHARS.contains(ch)
}

pub(crate) fn ends_stranded(terms: &[String]) -> bool {
    terms.len() >= 2
        && terms.last().is_some_and(|last| {
            let mut chars = last.chars();
            matches!((chars.next(), chars.next()), (Some(only), None) if is_bound_han(only))
        })
}

pub(crate) fn whole_entry(candidate: &Candidate) -> bool {
    candidate.terms.len() == 1 && candidate.terms[0] == candidate.term
}

fn is_lone_pronoun(term: &str) -> bool {
    matches!(term, "他" | "她" | "它")
}

fn candidate_matches_raw_pinyin(candidate: &Candidate, raw_pinyin: &str) -> bool {
    ime_lexicon::pinyin_matches_raw_input(&candidate.pinyin, raw_pinyin)
}

pub(crate) fn decode_result_to_candidate(result: DecodeResult, pinyin_joined: String) -> Candidate {
    Candidate {
        stable_id: stable_candidate_id(&result.text, &pinyin_joined),
        term: result.text,
        pinyin: pinyin_joined,
        weight: result.score,
        score_kind: CandidateScoreKind::DecoderLogScore,
        source_role: LexiconLayerRole::Trusted,
        terms: result.terms,
        term_pinyin: result.term_pinyin,
        lexical_coverage: result.lexical_coverage,
    }
}

pub(crate) fn representation_score(
    lexicon: &Lexicon,
    candidate: &Candidate,
    min_syllables: usize,
) -> io::Result<Option<f32>> {
    if candidate.term.is_empty()
        || !candidate.term.chars().all(han)
        || candidate.terms.concat() != candidate.term
        || candidate.terms.is_empty()
        || candidate.terms.len() != candidate.term_pinyin.len()
    {
        return Ok(None);
    }
    lexicon.path_lexical_score(&candidate.terms, &candidate.term_pinyin, min_syllables)
}

#[cfg(feature = "ort")]
pub(crate) fn run_neural_tree(
    neural_opt: Option<&Mutex<NeuralLanguageModel>>,
    context: &str,
    candidates: &mut [RankedCandidate],
    stage1_order: &[usize],
    top_k: usize,
    edge_budget: usize,
    _syllables: usize,
) -> bool {
    if candidates.len() < 2 {
        return false;
    }
    let Some(neural_mutex) = neural_opt else {
        return false;
    };
    let effective_top_k = top_k.min(MAX_NEURAL_CANDIDATES);
    let mut chosen = Vec::with_capacity(effective_top_k + 1);
    if let Some(r0) = candidates.iter().position(|c| c.primary_rank == Some(0)) {
        let n = candidates[r0].candidate.term.chars().count();
        if n > 0 && n <= MAX_NEURAL_CANDIDATE_CHARACTERS {
            chosen.push(r0);
        }
    }
    // Ensure equal-length competing syllable segmentations (e.g. `xian gai` vs `xiang ai`)
    // get both their lexical winner and stage-1 leader scored by the neural LM instead of
    // falling to the batch floor behind a noisy homophone.
    let r0_py = chosen
        .first()
        .map(|&idx| candidates[idx].candidate.pinyin.as_str())
        .unwrap_or("");
    let mut alt_readings = Vec::<&str>::new();
    for &i in stage1_order {
        let py = candidates[i].candidate.pinyin.as_str();
        let cand_syls = py.split_ascii_whitespace().count();
        if py != r0_py && cand_syls <= _syllables && !alt_readings.contains(&py) {
            alt_readings.push(py);
            if alt_readings.len() >= 2 {
                break;
            }
        }
    }
    let effective_top_k = (top_k + alt_readings.len() * 2).min(MAX_NEURAL_CANDIDATES);
    for alt_py in alt_readings {
        if let Some(lex_best) = (0..candidates.len())
            .filter(|&i| {
                let n = candidates[i].candidate.term.chars().count();
                candidates[i].candidate.pinyin == alt_py
                    && n > 0
                    && n <= MAX_NEURAL_CANDIDATE_CHARACTERS
            })
            .max_by(|&a, &b| {
                candidates[a]
                    .lexical_score
                    .total_cmp(&candidates[b].lexical_score)
                    .then_with(|| {
                        candidates[a]
                            .stage1_score
                            .total_cmp(&candidates[b].stage1_score)
                    })
            })
            && chosen.len() < effective_top_k
            && !chosen.contains(&lex_best)
        {
            chosen.push(lex_best);
        }
        if let Some(&s1_best) = stage1_order.iter().find(|&&i| {
            let n = candidates[i].candidate.term.chars().count();
            candidates[i].candidate.pinyin == alt_py
                && n > 0
                && n <= MAX_NEURAL_CANDIDATE_CHARACTERS
        }) && chosen.len() < effective_top_k
            && !chosen.contains(&s1_best)
        {
            chosen.push(s1_best);
        }
    }
    for &i in stage1_order {
        if chosen.len() >= effective_top_k {
            break;
        }
        if !chosen.contains(&i) {
            let n = candidates[i].candidate.term.chars().count();
            if n > 0 && n <= MAX_NEURAL_CANDIDATE_CHARACTERS {
                chosen.push(i);
            }
        }
    }
    let base_chosen_len = chosen.len();
    if !context.is_empty() {
        let with_extra_cap = (effective_top_k + 2).min(MAX_NEURAL_CANDIDATES);
        for &i in stage1_order {
            if chosen.len() >= with_extra_cap {
                break;
            }
            if !chosen.contains(&i)
                && (candidates[i].has_whole_entry || whole_entry(&candidates[i].candidate))
            {
                let n = candidates[i].candidate.term.chars().count();
                if n > 0 && n <= MAX_NEURAL_CANDIDATE_CHARACTERS {
                    chosen.push(i);
                }
            }
        }
    }
    let s1_top = stage1_order
        .first()
        .map_or(0.0, |&idx| candidates[idx].stage1_score);
    let with_diversity_cap = (effective_top_k + 2).min(MAX_NEURAL_CANDIDATES);
    let mut diversity_added = 0_usize;
    for &i in stage1_order {
        if diversity_added >= 2 || chosen.len() >= with_diversity_cap {
            break;
        }
        if chosen.contains(&i) {
            continue;
        }
        let cand = &candidates[i];
        let n = cand.candidate.term.chars().count();
        if n == 0 || n > MAX_NEURAL_CANDIDATE_CHARACTERS || cand.candidate.pinyin != r0_py {
            continue;
        }
        let is_full_word_coverage = cand.covered_syllables == _syllables
            && cand.candidate.terms.len() >= 2
            && (s1_top - cand.stage1_score) <= 4.5;
        let is_na_twin = _syllables >= 3
            && cand.candidate.terms.len() >= 2
            && cand.covered_syllables * 3 >= _syllables * 2
            && cand
                .candidate
                .terms
                .iter()
                .any(|t| t.starts_with('哪') || t.starts_with('那'));
        if is_full_word_coverage || is_na_twin {
            chosen.push(i);
            diversity_added += 1;
        }
    }
    if chosen.len() < 2 {
        return false;
    }
    let base_set: HashSet<usize> = chosen[..base_chosen_len].iter().copied().collect();

    let mut nodes = HashSet::<&str>::new();
    let mut accepted = Vec::<usize>::with_capacity(chosen.len());
    for (pos, &idx) in chosen.iter().enumerate() {
        let text = candidates[idx].candidate.term.as_str();
        let added: Vec<&str> = text
            .char_indices()
            .map(|(at, ch)| &text[..at + ch.len_utf8()])
            .filter(|p| !nodes.contains(p))
            .collect();
        if pos == 0 && nodes.len() + added.len() > edge_budget {
            return false;
        }
        if nodes.len() + added.len() <= edge_budget {
            nodes.extend(added);
            accepted.push(idx);
        }
    }
    if accepted.len() < 2 {
        return false;
    }
    accepted.sort_unstable();
    let strs: Vec<&str> = accepted
        .iter()
        .map(|&i| candidates[i].candidate.term.as_str())
        .collect();
    let Ok(mut guard) = neural_mutex.lock() else {
        return false;
    };
    let Ok(scores) = guard.score(context, &strs, 48) else {
        return false;
    };
    if scores.len() != accepted.len() || scores.iter().any(|s| !s.is_finite()) {
        return false;
    }
    let base_floor = accepted
        .iter()
        .zip(&scores)
        .filter(|&(&idx, _)| base_set.contains(&idx))
        .map(|(_, &s)| s)
        .fold(f32::INFINITY, f32::min);
    let floor = if base_floor.is_finite() {
        base_floor
    } else {
        scores.iter().copied().fold(f32::INFINITY, f32::min)
    };
    if !floor.is_finite() {
        return false;
    }
    for rc in candidates.iter_mut() {
        rc.neural_score = floor;
    }
    for (&idx, val) in accepted.iter().zip(scores) {
        candidates[idx].neural_score = val;
    }
    true
}

#[cfg(not(feature = "ort"))]
pub(crate) fn run_neural_tree(
    _neural_opt: Option<&Mutex<NeuralLanguageModel>>,
    _context: &str,
    _candidates: &mut [RankedCandidate],
    _stage1_order: &[usize],
    _top_k: usize,
    _edge_budget: usize,
    _syllables: usize,
) -> bool {
    false
}

fn rank_single_syllable(
    req: &EngineRequest<'_>,
    complete_rows: &[(usize, &Candidate)],
    combined_ctx: &str,
    han_ctx: bool,
    structured_slots: &StructuredContextSlots,
) -> io::Result<Vec<(Candidate, usize)>> {
    let rank0_penalized = complete_rows
        .first()
        .is_some_and(|(_, c)| ephemeral_penalty(req, c.stable_id) > 0.0);
    let has_structured =
        structured_slots.has_non_han_boundary || !structured_slots.active_slots.is_empty();
    if (!han_ctx && !has_structured && !rank0_penalized)
        || req.locks_first
        || req.locks_homepage
        || req.explicit_literal_in_context
        || complete_rows.len() < 2
    {
        return Ok(req.baseline_rows.iter().take(req.limit).cloned().collect());
    }

    let first_cand = complete_rows[0].1;
    let first_is_personal = req.personal_term_ids.contains(&first_cand.stable_id);
    if is_lone_pronoun(&first_cand.term) && !first_is_personal && !rank0_penalized {
        return Ok(req.baseline_rows.iter().take(req.limit).cloned().collect());
    }

    let clause = association_clause(combined_ctx);
    let (c1, c2) = req.hybrid_lm.char_context_state(combined_ctx);
    let ctx_tokens: Vec<String> = if req.user_data.is_some() {
        ContextFeaturesV2::extract(req.context).units().to_vec()
    } else {
        Vec::new()
    };

    let mut scored = Vec::<RankedCandidate>::with_capacity(complete_rows.len());
    let mut pos_structs = Vec::<f32>::with_capacity(complete_rows.len());
    for (rank, cand) in complete_rows {
        let lex = representation_score(req.lexicon, cand, 1)?.unwrap_or(0.0);
        let (char_lp, unknown) = req.hybrid_lm.score_char_with_state(c1, c2, &cand.term);
        let assoc = req
            .association_scorer
            .map_or(0.0, |scorer| scorer(&cand.term, &clause));
        let struct_bonus =
            structured_adjacency::score_candidate(structured_slots, &cand.term, &cand.terms);
        let pos_struct =
            structured_adjacency::positive_only_score(structured_slots, &cand.term, &cand.terms);
        let user_boost = req.user_data.map_or(0.0, |ud| {
            let g = ud.candidate_boost(cand.stable_id, false);
            let c = ud.contextual_candidate_boost_with_tokens(
                req.time_bucket,
                req.context,
                &ctx_tokens,
                req.raw_pinyin,
                &cand.term,
                false,
            );
            (g + c).clamp(-4.0, 4.0)
        });
        let stage1 = if han_ctx {
            lex + req.weights.lm_weight * char_lp
                + req.weights.association_weight * assoc
                + struct_bonus
        } else {
            lex + struct_bonus
        };
        pos_structs.push(pos_struct);
        scored.push(RankedCandidate {
            candidate: (*cand).clone(),
            source: CandidateSource::Primary,
            primary_rank: Some(*rank),
            lexical_score: lex,
            char_lp,
            unknown_chars: unknown,
            covered_syllables: 0,
            stage1_score: stage1,
            struct_bonus,
            neural_score: 0.0,
            user_score: user_boost,
            final_score: stage1,
            is_personal: req.personal_term_ids.contains(&cand.stable_id),
            has_whole_entry: whole_entry(cand),
            chimera_penalized: false,
        });
    }

    let mut stage1_order: Vec<usize> = (0..scored.len()).collect();
    stage1_order.sort_by(|&a, &b| {
        scored[b]
            .stage1_score
            .total_cmp(&scored[a].stage1_score)
            .then_with(|| a.cmp(&b))
    });
    if han_ctx && req.weights.neural_weight > 0.0 {
        run_neural_tree(
            req.neural,
            combined_ctx,
            &mut scored,
            &stage1_order,
            req.weights.neural_top_k,
            req.weights.neural_edge_budget,
            1,
        );
    }

    for rc in &mut scored {
        let base_final = if han_ctx {
            rc.stage1_score
                + req.weights.neural_weight * rc.neural_score
                + req.weights.user_weight * rc.user_score
        } else {
            rc.stage1_score + req.weights.user_weight * rc.user_score
        };
        rc.final_score = base_final - ephemeral_penalty(req, rc.candidate.stable_id);
    }

    let rank0_unknown = scored[0].unknown_chars;
    let rank0_score = scored[0].final_score;
    let promoted_pos = if !rank0_unknown && (!first_is_personal || rank0_penalized) {
        (1..scored.len())
            .filter(|&i| !scored[i].unknown_chars)
            .max_by(|&a, &b| {
                scored[a]
                    .final_score
                    .total_cmp(&scored[b].final_score)
                    .then_with(|| b.cmp(&a))
            })
            .filter(|&i| {
                if scored[i].is_personal && ephemeral_penalty(req, scored[i].candidate.stable_id) <= 0.0 {
                    return true;
                }
                let lead = scored[i].final_score - rank0_score;
                if rank0_penalized {
                    return lead > 0.0;
                }
                if !han_ctx {
                    pos_structs[i] >= 1.2 && lead >= 1.2
                } else {
                    let req_margin = if pos_structs[i] >= 2.5 {
                        2.2
                    } else {
                        req.weights.single_syllable_margin
                    };
                    lead >= req_margin
                }
            })
    } else {
        None
    };

    let mut out = Vec::with_capacity(req.limit);
    if let Some(pos) = promoted_pos {
        let orig_idx = complete_rows[pos].0;
        out.push(req.baseline_rows[orig_idx].clone());
        for (idx, row) in req.baseline_rows.iter().enumerate() {
            if out.len() >= req.limit {
                break;
            }
            if idx != orig_idx {
                out.push(row.clone());
            }
        }
    } else {
        out.extend(req.baseline_rows.iter().take(req.limit).cloned());
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn is_grammatical_singleton(ch: char) -> bool {
    matches!(
        ch,
        '的' | '了' | '过' | '着' | '吗' | '呢' | '吧' | '啊' | '呀' | '们' | '地' | '得'
    )
}

fn insert_pool_cand(
    lexicon: &Lexicon,
    raw_pinyin: &str,
    min_syls: usize,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32, bool)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    cand: Candidate,
    source: CandidateSource,
    primary_rank: Option<usize>,
) -> io::Result<()> {
    if cand.term.is_empty()
        || !cand.term.chars().all(han)
        || !candidate_matches_raw_pinyin(&cand, raw_pinyin)
    {
        return Ok(());
    }
    let cand_is_whole = whole_entry(&cand);
    let lex_score = match representation_score(lexicon, &cand, min_syls)? {
        Some(score) => score,
        None if source == CandidateSource::Primary && primary_rank.is_some() => {
            (cand.base_log_score() as f32).clamp(-50.0, 50.0)
        }
        None => return Ok(()),
    };
    if let Some(&existing_idx) = best_idx_by_term.get(&cand.term) {
        let keep_rank = pool[existing_idx].2.or(primary_rank);
        let keep_whole = pool[existing_idx].4 || cand_is_whole;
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
            pool[existing_idx] = (merged, keep_source, keep_rank, lex_score, keep_whole);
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
            pool[existing_idx].4 = keep_whole;
        }
    } else {
        let idx = pool.len();
        best_idx_by_term.insert(cand.term.clone(), idx);
        pool.push((cand, source, primary_rank, lex_score, cand_is_whole));
    }
    Ok(())
}

fn query_engages_non_han_struct(
    req: &EngineRequest<'_>,
    complete_rows: &[(usize, &Candidate)],
    dict_entries_for_key: Option<&[Candidate]>,
    syllables: usize,
    structured_slots: &StructuredContextSlots,
) -> bool {
    if !structured_slots.has_non_han_boundary
        || !structured_adjacency::has_any_slot(structured_slots)
    {
        return false;
    }
    let engages = |cand: &Candidate| {
        let s = structured_adjacency::score_candidate(structured_slots, &cand.term, &cand.terms);
        s >= 1.5 || s <= -1.5
    };
    if complete_rows.iter().any(|(_, c)| engages(c))
        || req.recall_candidates.iter().any(engages)
        || dict_entries_for_key.is_some_and(|entries| {
            entries
                .iter()
                .any(|e| candidate_matches_raw_pinyin(e, req.raw_pinyin) && engages(e))
        })
    {
        return true;
    }
    if syllables == 2
        && !req.locks_homepage
        && let Some((_, primary_cand)) = complete_rows.first()
    {
        let syls: Vec<&str> = primary_cand.pinyin.split_ascii_whitespace().collect();
        if syls.len() == 2 {
            let readings = [syls[0].to_owned(), syls[1].to_owned()];
            for term in structured_adjacency::positive_two_char_terms(structured_slots, 2.5) {
                let chars: Vec<char> = term.chars().collect();
                if chars.len() == 2 {
                    let sub_terms = [chars[0].to_string(), chars[1].to_string()];
                    if matches!(
                        req.lexicon.compose_exact_path(&sub_terms, &readings),
                        Ok(Some(_))
                    ) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn stage1_collect_and_score(
    req: &EngineRequest<'_>,
    complete_rows: &[(usize, &Candidate)],
    combined_ctx: &str,
    han_ctx: bool,
    soft_active: bool,
    syllables: usize,
    structured_slots: &StructuredContextSlots,
) -> io::Result<(Vec<RankedCandidate>, HashMap<String, bool>)> {
    let seg_paths = req
        .lexicon
        .segment(req.raw_pinyin, ime_lexicon::MAX_SEGMENTATION_PATHS)
        .ok();
    let min_syls = seg_paths
        .as_ref()
        .and_then(|paths| paths.iter().map(Vec::len).min())
        .unwrap_or(syllables);

    let exact_res = req.baseline.kind == CandidateResolutionKind::Exact;

    let mut dict_entries_for_key: Option<Vec<Candidate>> = None;
    let mut whole_trusted = HashMap::<String, bool>::new();
    if (exact_res || syllables >= 4)
        && !complete_rows.is_empty()
        && let Ok(entries) = req
            .lexicon
            .query_dictionary_key(&complete_rows[0].1.pinyin, 16)
    {
        for entry in &entries {
            if !candidate_matches_raw_pinyin(entry, req.raw_pinyin) {
                continue;
            }
            whole_trusted.entry(entry.term.clone()).or_insert_with(|| {
                entry.source_role.is_trusted() && (entry.weight > 200.0 || syllables >= 4)
            });
        }
        dict_entries_for_key = Some(entries);
    }

    let non_han_struct = query_engages_non_han_struct(
        req,
        complete_rows,
        dict_entries_for_key.as_deref(),
        syllables,
        structured_slots,
    );
    let effective_ctx = han_ctx || non_han_struct;
    let held_by_dictionary = exact_res && !effective_ctx && syllables < 3;
    let use_pools = !held_by_dictionary && !exact_res && !req.locks_homepage;

    let mut pool = Vec::<(Candidate, CandidateSource, Option<usize>, f32, bool)>::new();
    let mut best_idx_by_term = HashMap::<String, usize>::new();

    for &(rank, cand) in complete_rows {
        insert_pool_cand(
            req.lexicon,
            req.raw_pinyin,
            min_syls,
            &mut pool,
            &mut best_idx_by_term,
            cand.clone(),
            CandidateSource::Primary,
            Some(rank),
        )?;
    }

    if use_pools || (exact_res && !held_by_dictionary && !req.locks_homepage) {
        for cand in req.recall_candidates {
            insert_pool_cand(
                req.lexicon,
                req.raw_pinyin,
                min_syls,
                &mut pool,
                &mut best_idx_by_term,
                cand.clone(),
                CandidateSource::Recall,
                None,
            )?;
        }
    }
    if !held_by_dictionary
        && !req.locks_homepage
        && (effective_ctx || soft_active)
        && let Some(entries) = dict_entries_for_key
    {
        let mut inserted_dict = 0_usize;
        for entry in entries {
            if inserted_dict >= 4 {
                break;
            }
            if entry.source_role.is_trusted()
                && entry.weight >= 1_000.0
                && candidate_matches_raw_pinyin(&entry, req.raw_pinyin)
                && !best_idx_by_term.contains_key(&entry.term)
            {
                insert_pool_cand(
                    req.lexicon,
                    req.raw_pinyin,
                    min_syls,
                    &mut pool,
                    &mut best_idx_by_term,
                    entry,
                    CandidateSource::Recall,
                    None,
                )?;
                inserted_dict += 1;
            }
        }
    }

    let run_guided = (use_pools
        || (exact_res
            && !held_by_dictionary
            && !req.locks_homepage
            && (effective_ctx
                || soft_active
                || !whole_trusted.values().any(|&t| t)
                || (syllables == 3 && complete_rows.len() == 1))))
        && (3..=24).contains(&syllables);
    if run_guided {
        let primary_syls: Vec<String> = complete_rows[0]
            .1
            .pinyin
            .split_ascii_whitespace()
            .map(str::to_owned)
            .collect();
        let mut guided_paths = vec![primary_syls];
        if let Some(paths) = seg_paths.as_ref() {
            for path in paths {
                if guided_paths.len() >= 3 {
                    break;
                }
                if path.len() == min_syls
                    && (3..=24).contains(&path.len())
                    && !guided_paths.contains(path)
                {
                    guided_paths.push(path.clone());
                }
            }
        }
        for syl_vec in &guided_paths {
            let path_syls = syl_vec.len();
            if let Ok(guided) = req.lexicon.decode_language_guided(
                syl_vec,
                combined_ctx,
                req.hybrid_lm,
                LanguageGuidedOptions {
                    beam_width: if path_syls >= 10 { 12 } else { 16 },
                    edge_limit: 12,
                    language_weight: req.weights.guided_language_weight,
                    top_k: 8,
                },
            ) {
                for res in guided {
                    let py = res.pinyin.clone();
                    let cand = decode_result_to_candidate(res, py);
                    insert_pool_cand(
                        req.lexicon,
                        req.raw_pinyin,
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

    // Recall 2-char syntactic compositions (e.g. `分之`) when structured boundary slots expect them.
    if syllables == 2
        && non_han_struct
        && !req.locks_homepage
        && let Some((_, primary_cand)) = complete_rows.first()
    {
        let syls: Vec<&str> = primary_cand.pinyin.split_ascii_whitespace().collect();
        if syls.len() == 2 {
            let readings = [syls[0].to_owned(), syls[1].to_owned()];
            for term in structured_adjacency::positive_two_char_terms(structured_slots, 2.5) {
                if best_idx_by_term.contains_key(term) {
                    continue;
                }
                let chars: Vec<char> = term.chars().collect();
                if chars.len() != 2 {
                    continue;
                }
                let sub_terms = [chars[0].to_string(), chars[1].to_string()];
                if let Ok(Some(rebuilt)) = req.lexicon.compose_exact_path(&sub_terms, &readings) {
                    let prev_len = pool.len();
                    insert_pool_cand(
                        req.lexicon,
                        req.raw_pinyin,
                        min_syls,
                        &mut pool,
                        &mut best_idx_by_term,
                        rebuilt,
                        CandidateSource::Recall,
                        None,
                    )?;
                    if pool.len() > prev_len {
                        let idx = pool.len() - 1;
                        pool[idx].4 = true;
                        whole_trusted.insert(term.to_owned(), true);
                    }
                }
            }
        }
    }

    // 1-word homophone substitution recall over top-2 pool candidates plus 1 distinct-segmentation base
    if use_pools && pool.len() < 32 {
        let base_count = pool.len().min(2);
        let mut bases: Vec<Candidate> = pool[..base_count].iter().map(|p| p.0.clone()).collect();
        for (cand, _, _, _, _) in pool.iter().skip(base_count).take(6) {
            if cand.terms.len() >= 2
                && cand.terms.len() == cand.term_pinyin.len()
                && !bases.iter().any(|b| b.term_pinyin == cand.term_pinyin)
            {
                bases.push(cand.clone());
                break;
            }
        }
        for base in &bases {
            if base.terms.len() <= 1 || base.terms.len() != base.term_pinyin.len() {
                continue;
            }
            for (slot, reading) in base.term_pinyin.iter().enumerate() {
                if let Ok(alts) = req.lexicon.query_dictionary_key(reading, 7) {
                    let expected_syls = reading.split_ascii_whitespace().count();
                    for alt in alts {
                        if alt.term == base.terms[slot]
                            || alt.term.chars().count() != expected_syls
                            || !alt.term.chars().all(han)
                        {
                            continue;
                        }
                        let mut new_terms = base.terms.clone();
                        new_terms[slot] = alt.term;
                        if let Ok(Some(rebuilt)) =
                            req.lexicon.compose_exact_path(&new_terms, &base.term_pinyin)
                        {
                            insert_pool_cand(
                                req.lexicon,
                                req.raw_pinyin,
                                min_syls,
                                &mut pool,
                                &mut best_idx_by_term,
                                rebuilt,
                                CandidateSource::Substitution,
                                None,
                            )?;
                        }
                    }
                }
            }
        }
    }

    // Twin recall for `那X` / `哪X` demonstrative-interrogative classifier phrases
    if use_pools {
        let base_count = pool.len().min(24);
        let bases: Vec<Candidate> = pool[..base_count].iter().map(|p| p.0.clone()).collect();
        let mut twin_inserted = 0_usize;
        'twin_outer: for base in &bases {
            if base.terms.len() < 2 || base.terms.len() != base.term_pinyin.len() {
                continue;
            }
            for (slot, reading) in base.term_pinyin.iter().enumerate() {
                if !reading.starts_with("na ") {
                    continue;
                }
                let term = &base.terms[slot];
                let twin_term = if let Some(rest) = term.strip_prefix('那') {
                    format!("哪{rest}")
                } else if let Some(rest) = term.strip_prefix('哪') {
                    format!("那{rest}")
                } else {
                    continue;
                };
                let mut new_terms = base.terms.clone();
                new_terms[slot] = twin_term;
                if let Ok(Some(rebuilt)) =
                    req.lexicon.compose_exact_path(&new_terms, &base.term_pinyin)
                    && !best_idx_by_term.contains_key(&rebuilt.term)
                {
                    insert_pool_cand(
                        req.lexicon,
                        req.raw_pinyin,
                        min_syls,
                        &mut pool,
                        &mut best_idx_by_term,
                        rebuilt,
                        CandidateSource::Substitution,
                        None,
                    )?;
                    twin_inserted += 1;
                    if twin_inserted >= 6 {
                        break 'twin_outer;
                    }
                }
            }
        }
    }

    let mut overlap_pivots = HashSet::<(usize, char)>::new();
    let mut two_syl_word_starts = HashSet::<usize>::new();
    for (cand, _, _, _, _) in &pool {
        if cand.terms.len() != cand.term_pinyin.len() {
            continue;
        }
        let mut offset = 0_usize;
        for (term, reading) in cand.terms.iter().zip(&cand.term_pinyin) {
            let syls = reading.split_ascii_whitespace().count();
            if syls == 2 && term.chars().count() == 2 {
                two_syl_word_starts.insert(offset);
            }
            if syls >= 2
                && let Some(first_ch) = term.chars().next()
            {
                overlap_pivots.insert((offset, first_ch));
                if first_ch == '哪' {
                    overlap_pivots.insert((offset, '那'));
                } else if first_ch == '那' {
                    overlap_pivots.insert((offset, '哪'));
                }
            }
            offset += syls;
        }
    }

    let clause = association_clause(combined_ctx);
    let (c1, c2) = req.hybrid_lm.char_context_state(combined_ctx);
    let (w1, w2) = req.hybrid_lm.word_context_state(combined_ctx);
    let mut ranked = Vec::with_capacity(pool.len());
    for (cand, source, primary_rank, lex_score, has_whole_entry) in pool {
        let (char_lp, unknown_chars) = req
            .hybrid_lm
            .score_char_with_state(c1, c2, &cand.term);
        let word_pmi = req
            .hybrid_lm
            .score_word_pmi_with_state(w1, w2, &cand.terms);
        let assoc = req
            .association_scorer
            .map_or(0.0, |scorer| scorer(&cand.term, &clause));
        let mut chimera_penalty = 0.0_f32;
        if cand.terms.len() >= 2 && cand.terms.len() == cand.term_pinyin.len() {
            let mut syl_offset = 0_usize;
            let mut prev_tail_char = combined_ctx.chars().next_back().filter(|&c| han(c));
            for i in 0..(cand.terms.len() - 1) {
                let u = &cand.terms[i];
                let v = &cand.terms[i + 1];
                let u_syls = cand.term_pinyin[i].split_ascii_whitespace().count();
                let v_syls = cand.term_pinyin[i + 1].split_ascii_whitespace().count();
                if u_syls >= 2
                    && v_syls == 1
                    && let Some(u_last_ch) = u.chars().next_back()
                    && let Some(v_ch) = v.chars().next()
                    && v.chars().count() == 1
                    && !is_grammatical_singleton(v_ch)
                    && overlap_pivots.contains(&(syl_offset + u_syls - 1, u_last_ch))
                    && let Some((intra_lp, bigram_theft)) =
                        req.hybrid_lm
                            .unattested_locked_boundary_stats(prev_tail_char, u, v_ch)
                {
                    let excess = (1.80 * (intra_lp - (-4.2))).clamp(0.0, 8.0)
                        + bigram_theft.clamp(0.0, 3.8);
                    chimera_penalty += excess;
                } else if u_syls == 1
                    && v_syls == 1
                    && two_syl_word_starts.contains(&syl_offset)
                    && let Some(u_ch) = u.chars().next()
                    && u.chars().count() == 1
                    && let Some(v_ch) = v.chars().next()
                    && v.chars().count() == 1
                    && !is_grammatical_singleton(u_ch)
                    && !is_grammatical_singleton(v_ch)
                {
                    chimera_penalty += req.hybrid_lm.repelling_singleton_pair_deficit(u_ch, v_ch);
                }
                prev_tail_char = u.chars().next_back().filter(|&c| han(c));
                syl_offset += u_syls;
            }
        }
        let struct_bonus = structured_adjacency::score_candidate(
            structured_slots,
            &cand.term,
            &cand.terms,
        );
        let stage1 = lex_score
            + req.weights.lm_weight * char_lp
            + req.weights.collocation_weight * word_pmi
            + req.weights.association_weight * assoc
            + struct_bonus
            - chimera_penalty;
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
            struct_bonus,
            neural_score: 0.0,
            user_score: 0.0,
            final_score: stage1,
            is_personal,
            has_whole_entry,
            chimera_penalized: chimera_penalty > 0.0,
        });
    }

    Ok((ranked, whole_trusted))
}

fn ephemeral_penalty(req: &EngineRequest<'_>, stable_id: u64) -> f32 {
    req.ephemeral_penalties
        .and_then(|map| map.get(&stable_id).copied())
        .filter(|penalty| penalty.is_finite() && *penalty > 0.0)
        .unwrap_or(0.0)
}

fn has_engaged_non_han_struct(
    structured_slots: &StructuredContextSlots,
    candidates: &[RankedCandidate],
) -> bool {
    structured_slots.has_non_han_boundary
        && candidates
            .iter()
            .any(|c| c.struct_bonus >= 1.5 || c.struct_bonus <= -1.5)
}

fn stage2_score_contextual(
    req: &EngineRequest<'_>,
    candidates: &mut [RankedCandidate],
    combined_ctx: &str,
    soft_clause: &str,
    soft_weight: f32,
    syllables: usize,
    han_ctx: bool,
    structured_slots: &StructuredContextSlots,
) {
    let mut stage1_order: Vec<usize> = (0..candidates.len()).collect();
    stage1_order.sort_by(|&a, &b| {
        candidates[b]
            .stage1_score
            .total_cmp(&candidates[a].stage1_score)
            .then_with(|| a.cmp(&b))
    });

    let soft_active = soft_weight > 0.0 && !soft_clause.is_empty();
    let neural_ctx = if soft_active { soft_clause } else { combined_ctx };
    let effective_neural_weight = if soft_active {
        req.weights.neural_weight * (0.45 + 0.55 * soft_weight.clamp(0.0, 1.0))
    } else {
        req.weights.neural_weight
    };

    let non_han_struct = has_engaged_non_han_struct(structured_slots, candidates);
    let skip_unk_boundary_neural =
        !han_ctx && !soft_active && non_han_struct && syllables <= 2;
    if effective_neural_weight > 0.0 && !skip_unk_boundary_neural {
        run_neural_tree(
            req.neural,
            neural_ctx,
            candidates,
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

    let effective_ctx = han_ctx || non_han_struct;
    let held_by_dictionary =
        req.baseline.kind == CandidateResolutionKind::Exact && !effective_ctx && syllables < 3;

    for rc in candidates.iter_mut() {
        let user_boost = if let Some(ud) = req.user_data {
            let g = ud.candidate_boost(rc.candidate.stable_id, false);
            let c = ud.contextual_candidate_boost_with_tokens(
                req.time_bucket,
                req.context,
                &ctx_tokens,
                req.raw_pinyin,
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
            rc.stage1_score + effective_neural_weight * rc.neural_score
        };
        rc.final_score =
            base_score + req.weights.user_weight * user_boost - ephemeral_penalty(req, rc.candidate.stable_id);
    }
}

fn is_trusted_whole(whole_trusted: &HashMap<String, bool>, term: &str) -> bool {
    whole_trusted.get(term).copied().unwrap_or(false)
}

fn entry_holds(
    han_ctx: bool,
    soft_weight: f32,
    rank0: &RankedCandidate,
    challenger: &RankedCandidate,
    whole_trusted: &HashMap<String, bool>,
    exact_res: bool,
    syllables: usize,
    weights: &EngineWeights,
) -> bool {
    if !(exact_res || syllables >= 4) {
        return false;
    }
    let Some(&rank0_trusted) = whole_trusted.get(&rank0.candidate.term) else {
        return false;
    };
    if is_trusted_whole(whole_trusted, &challenger.candidate.term)
        || challenger.has_whole_entry
        || (challenger.candidate.terms.len() <= 1 && whole_entry(&challenger.candidate))
    {
        return false;
    }
    let lead = challenger.final_score - rank0.final_score;
    let ch_len = challenger.candidate.term.chars().count().max(1) as f32;
    let per_syl_lp = challenger.char_lp / ch_len;
    if !han_ctx {
        if soft_weight > 0.0 {
            let fluent = !rank0_trusted || per_syl_lp >= weights.exact_yield_fluency_per_syl;
            let req_lead = weights.exact_yield_margin / soft_weight.clamp(0.35, 1.0);
            return !(lead >= req_lead && fluent);
        }
        if rank0_trusted {
            return true;
        }
        return !(exact_res && syllables >= 3 && lead >= 8.0 && per_syl_lp >= -6.5);
    }
    let fluent = !rank0_trusted || per_syl_lp >= weights.exact_yield_fluency_per_syl;
    !(lead >= weights.exact_yield_margin && fluent)
}

pub(crate) fn select_top_candidate(
    req: &EngineRequest<'_>,
    candidates: &[RankedCandidate],
    whole_trusted: &HashMap<String, bool>,
    combined_ctx: &str,
    han_ctx: bool,
    syllables: usize,
) -> usize {
    select_top_candidate_with_soft_carry(
        req,
        candidates,
        whole_trusted,
        combined_ctx,
        han_ctx,
        0.0,
        syllables,
        &StructuredContextSlots::default(),
    )
}

pub(crate) fn select_top_candidate_with_soft_carry(
    req: &EngineRequest<'_>,
    candidates: &[RankedCandidate],
    whole_trusted: &HashMap<String, bool>,
    _combined_ctx: &str,
    han_ctx: bool,
    soft_weight: f32,
    syllables: usize,
    structured_slots: &StructuredContextSlots,
) -> usize {
    let rank0_idx = candidates
        .iter()
        .position(|c| c.primary_rank == Some(0))
        .unwrap_or(0);

    let rank0_penalized = ephemeral_penalty(req, candidates[rank0_idx].candidate.stable_id) > 0.0;
    if req.locks_first {
        return rank0_idx;
    }

    if let Some(personal_idx) = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.is_personal && ephemeral_penalty(req, c.candidate.stable_id) <= 0.0)
        .max_by(|(ia, a), (ib, b)| a.final_score.total_cmp(&b.final_score).then_with(|| ib.cmp(ia)))
        .map(|(i, _)| i)
    {
        return personal_idx;
    }

    if (req.locks_homepage || req.explicit_literal_in_context) && !rank0_penalized {
        return rank0_idx;
    }

    let rank0 = &candidates[rank0_idx];
    if rank0.unknown_chars {
        return rank0_idx;
    }

    let non_han_struct = has_engaged_non_han_struct(structured_slots, candidates);
    let effective_ctx = han_ctx || non_han_struct;
    let exact_res = req.baseline.kind == CandidateResolutionKind::Exact;
    let held_by_dictionary = exact_res && !effective_ctx && syllables < 3;

    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_by(|&a, &b| {
        candidates[b]
            .final_score
            .total_cmp(&candidates[a].final_score)
            .then_with(|| a.cmp(&b))
    });

    if rank0_penalized {
        if let Some(challenger_idx) = order.iter().copied().find(|&idx| {
            let cand = &candidates[idx];
            idx != rank0_idx
                && !cand.unknown_chars
                && cand.final_score > rank0.final_score
                && (!exact_res
                    || cand.source == CandidateSource::Primary
                    || cand.has_whole_entry
                    || whole_entry(&cand.candidate))
        }) {
            return challenger_idx;
        }
        return order
            .into_iter()
            .find(|&idx| {
                idx != rank0_idx
                    && !candidates[idx].unknown_chars
                    && candidates[idx].final_score > rank0.final_score
            })
            .unwrap_or(rank0_idx);
    }

    if held_by_dictionary {
        for idx in order {
            if idx == rank0_idx {
                break;
            }
            let cand = &candidates[idx];
            if cand.source == CandidateSource::Primary
                && (cand.has_whole_entry || whole_entry(&cand.candidate))
                && !cand.unknown_chars
                && (cand.final_score - rank0.final_score) >= req.weights.held_exact_margin
            {
                return idx;
            }
        }
        return rank0_idx;
    }

    let max_primary_whole = candidates
        .iter()
        .filter(|other| other.source == CandidateSource::Primary && !other.unknown_chars)
        .map(|other| other.final_score)
        .fold(f32::NEG_INFINITY, f32::max);

    for idx in order {
        if idx == rank0_idx {
            break;
        }
        let cand = &candidates[idx];
        if cand.unknown_chars {
            continue;
        }
        if cand.source != CandidateSource::Primary && ends_stranded(&cand.candidate.terms) {
            continue;
        }
        let soft_active = soft_weight > 0.0;
        let is_lexicon_backed = cand.source == CandidateSource::Primary
            || cand.has_whole_entry
            || is_trusted_whole(whole_trusted, &cand.candidate.term);
        let lead = cand.final_score - rank0.final_score;
        let mut required = if soft_active {
            let scale = soft_weight.clamp(0.35, 1.0);
            if is_lexicon_backed {
                (if exact_res {
                    2.0
                } else {
                    req.weights.promotion_margin
                }) / scale
            } else {
                (if exact_res {
                    req.weights.exact_yield_margin
                } else {
                    req.weights.promotion_margin
                }) / scale
            }
        } else if exact_res {
            2.0
        } else {
            req.weights.promotion_margin
        };
        if !cand.has_whole_entry && cand.covered_syllables < rank0.covered_syllables {
            required += req.weights.fragmentation_margin;
        }
        let rank0_trusted = is_trusted_whole(whole_trusted, &rank0.candidate.term);
        let lex_deficit = rank0.lexical_score - cand.lexical_score;
        if exact_res && syllables >= 3 && rank0_trusted && lex_deficit >= 3.0 {
            if !effective_ctx && !soft_active {
                continue;
            }
            let strong_req = if soft_active {
                req.weights.exact_yield_margin / soft_weight.clamp(0.35, 1.0)
            } else {
                req.weights.exact_yield_margin
            };
            required = required.max(strong_req);
        }
        if lead < required {
            continue;
        }

        if exact_res && cand.source != CandidateSource::Primary {
            let yield_ok = if han_ctx {
                let whole_req = if rank0_trusted {
                    req.weights.exact_yield_margin
                } else {
                    2.0
                };
                lead >= req.weights.exact_yield_margin
                    && (cand.final_score - max_primary_whole) >= whole_req
            } else if non_han_struct
                && (cand.has_whole_entry || is_trusted_whole(whole_trusted, &cand.candidate.term))
            {
                lead >= 2.0 && (cand.final_score - max_primary_whole) >= 2.0
            } else if soft_active {
                if cand.has_whole_entry || is_trusted_whole(whole_trusted, &cand.candidate.term) {
                    true
                } else {
                    let per_syl_lp =
                        cand.char_lp / cand.candidate.term.chars().count().max(1) as f32;
                    lead >= (req.weights.exact_yield_margin / soft_weight.clamp(0.35, 1.0))
                        && (cand.final_score - max_primary_whole) >= 2.0
                        && per_syl_lp >= req.weights.exact_yield_fluency_per_syl
                }
            } else {
                syllables >= 3
                    && !rank0_trusted
                    && lead >= 8.0
                    && (cand.final_score - max_primary_whole) >= 2.0
                    && (cand.char_lp / cand.candidate.term.chars().count().max(1) as f32) >= -6.5
            };
            if !yield_ok {
                continue;
            }
        } else if cand.source != CandidateSource::Primary {
            // Non-exact recalled candidate must dominate every better-covered Primary candidate
            let dominates_primary = candidates.iter().all(|other| {
                other.source != CandidateSource::Primary
                    || other.covered_syllables <= cand.covered_syllables
                    || (cand.final_score - other.final_score) >= req.weights.fragmentation_margin
            });
            if !dominates_primary {
                continue;
            }
        }

        if entry_holds(
            effective_ctx,
            soft_weight,
            rank0,
            cand,
            whole_trusted,
            exact_res,
            syllables,
            &req.weights,
        ) {
            continue;
        }

        return idx;
    }

    rank0_idx
}

fn apply_document_right_context(
    req: &EngineRequest<'_>,
    candidates: &[RankedCandidate],
    whole_trusted: &HashMap<String, bool>,
    combined_ctx: &str,
    soft_clause: &str,
    syllables: usize,
    current_top: usize,
) -> usize {
    let right_head: String = req
        .document_right_context
        .chars()
        .take_while(|&c| han(c))
        .take(4)
        .collect();
    if right_head.is_empty()
        || req.locks_first
        || req.locks_homepage
        || req.explicit_literal_in_context
        || candidates[current_top].is_personal
    {
        return current_top;
    }
    let exact_res = req.baseline.kind == CandidateResolutionKind::Exact;

    let mut eligible = Vec::<usize>::new();
    for (idx, cand) in candidates.iter().enumerate() {
        if cand.unknown_chars {
            continue;
        }
        let eligible_source = cand.source == CandidateSource::Primary
            || cand.has_whole_entry
            || is_trusted_whole(whole_trusted, &cand.candidate.term)
            || (cand.covered_syllables == syllables && !ends_stranded(&cand.candidate.terms));
        if idx == current_top
            || (eligible_source
                && !ends_stranded(&cand.candidate.terms)
                && !entry_holds(
                    true,
                    0.0,
                    &candidates[current_top],
                    cand,
                    whole_trusted,
                    exact_res,
                    syllables,
                    &req.weights,
                ))
        {
            eligible.push(idx);
        }
    }
    if eligible.len() < 2 {
        return current_top;
    }
    eligible.sort_by(|&a, &b| {
        candidates[b]
            .final_score
            .total_cmp(&candidates[a].final_score)
            .then_with(|| a.cmp(&b))
    });
    if let Some(pos) = eligible.iter().position(|&idx| idx == current_top) {
        if pos >= 6 {
            eligible.truncate(5);
            eligible.push(current_top);
        } else {
            eligible.truncate(6);
        }
    } else {
        return current_top;
    }

    #[cfg_attr(not(feature = "ort"), allow(unused_mut))]
    let mut neural_right_lp = HashMap::<usize, f32>::new();
    #[cfg(feature = "ort")]
    if let Some(neural_mutex) = req.neural
        && req.weights.neural_weight > 0.0
    {
        let right_chars = right_head.chars().count();
        let neural_cands: Vec<usize> = eligible
            .iter()
            .copied()
            .filter(|&idx| {
                candidates[idx].candidate.term.chars().count() + right_chars
                    <= MAX_NEURAL_CANDIDATE_CHARACTERS
            })
            .collect();
        if neural_cands.len() >= 2 && neural_cands.contains(&current_top) {
            let neural_ctx = if !soft_clause.is_empty() {
                soft_clause
            } else {
                combined_ctx
            };
            let base_strs: Vec<String> = neural_cands
                .iter()
                .map(|&idx| candidates[idx].candidate.term.clone())
                .collect();
            let ext_strs: Vec<String> = base_strs
                .iter()
                .map(|term| format!("{term}{right_head}"))
                .collect();
            let mut all_refs = Vec::with_capacity(base_strs.len() + ext_strs.len());
            for s in &base_strs {
                all_refs.push(s.as_str());
            }
            for s in &ext_strs {
                all_refs.push(s.as_str());
            }
            if let Ok(mut guard) = neural_mutex.lock()
                && let Ok(scores) = guard.score(neural_ctx, &all_refs, 48)
                && scores.len() == all_refs.len()
                && scores.iter().all(|s| s.is_finite())
            {
                let half = neural_cands.len();
                for (pos, &idx) in neural_cands.iter().enumerate() {
                    neural_right_lp.insert(idx, scores[half + pos] - scores[pos]);
                }
            }
        }
    }
    let _ = soft_clause;
    let top_neural_r = neural_right_lp.get(&current_top).copied();

    let score_with_right = |idx: usize| -> Option<(f32, f32)> {
        let rc = &candidates[idx];
        let after = format!("{combined_ctx}{}", rc.candidate.term);
        let (r_lp, r_unk) = req.hybrid_lm.char_continuation_score(&after, &right_head);
        if r_unk {
            return None;
        }
        let n_r = neural_right_lp.get(&idx).copied().unwrap_or(0.0);
        Some((
            rc.final_score
                + req.weights.right_context_weight * r_lp
                + req.weights.neural_weight * n_r,
            r_lp,
        ))
    };

    let Some((base_total, base_r_lp)) = score_with_right(current_top) else {
        return current_top;
    };
    let mut best_idx = current_top;
    let mut best_total = base_total;

    for idx in eligible {
        if idx == current_top {
            continue;
        }
        let cand = &candidates[idx];
        let Some((total, cand_r_lp)) = score_with_right(idx) else {
            continue;
        };
        let both_trusted_whole =
            is_trusted_whole(whole_trusted, &candidates[current_top].candidate.term)
                && is_trusted_whole(whole_trusted, &cand.candidate.term);
        let neural_delta = top_neural_r
            .zip(neural_right_lp.get(&idx).copied())
            .map(|(base_nr, cand_nr)| cand_nr - base_nr);
        let req_margin = if both_trusted_whole
            && (neural_delta.is_some_and(|d| d >= 0.5)
                || ((cand_r_lp - base_r_lp) >= 2.2
                    && neural_delta.map_or(true, |d| d >= -0.25)))
        {
            1.0
        } else if neural_delta.is_some_and(|d| d >= 0.5)
            && (cand.source == CandidateSource::Primary
                || cand.has_whole_entry
                || is_trusted_whole(whole_trusted, &cand.candidate.term))
        {
            2.2
        } else {
            req.weights.right_context_margin
        };
        if (total - base_total) >= req_margin && total > best_total {
            best_idx = idx;
            best_total = total;
        }
    }

    best_idx
}

fn stage3_format_window(
    req: &EngineRequest<'_>,
    candidates: Vec<RankedCandidate>,
    whole_trusted: &HashMap<String, bool>,
    top_idx: usize,
    syllables: usize,
) -> io::Result<Vec<(Candidate, usize)>> {
    let mut out = Vec::<(Candidate, usize)>::with_capacity(req.limit);
    let mut seen_terms = HashSet::<String>::new();
    let mut seen_ids = HashSet::<u64>::new();
    let full = req.raw_pinyin.len();

    let push_complete = |rc: &RankedCandidate,
                         out: &mut Vec<(Candidate, usize)>,
                         seen_terms: &mut HashSet<String>,
                         seen_ids: &mut HashSet<u64>| {
        if seen_terms.insert(rc.candidate.term.clone())
            && seen_ids.insert(rc.candidate.stable_id)
        {
            let mut cand = rc.candidate.clone();
            cand.weight = rc.final_score;
            cand.score_kind = CandidateScoreKind::DecoderLogScore;
            out.push((cand, full));
            true
        } else {
            false
        }
    };

    if req.locks_homepage {
        push_complete(&candidates[top_idx], &mut out, &mut seen_terms, &mut seen_ids);
        for (cand, consumed) in req.baseline_rows {
            if out.len() >= req.limit {
                break;
            }
            if seen_terms.insert(cand.term.clone()) && seen_ids.insert(cand.stable_id) {
                out.push((cand.clone(), *consumed));
            }
        }
        return Ok(out);
    }

    let top = &candidates[top_idx];
    let top_score = top.final_score;
    // When `top` bypassed LM selection (locked first, explicit literal hold, personal term,
    // or contains UNK chars), its `final_score` is not a valid fluency anchor: measuring
    // alternative gaps against a very low `top_score` would produce negative/tiny gaps and
    // let low-quality composed sentences flood page 1. Anchor those cases to the strongest
    // admissible candidate score; keep `top_score` for normal LM-selected winners.
    let top_unanchored =
        req.locks_first || req.explicit_literal_in_context || top.is_personal || top.unknown_chars;
    let window_ref_score = if top_unanchored {
        candidates
            .iter()
            .filter(|rc| {
                !rc.unknown_chars
                    && !rc.chimera_penalized
                    && (rc.source == CandidateSource::Primary || !ends_stranded(&rc.candidate.terms))
            })
            .map(|rc| rc.final_score)
            .fold(top_score, f32::max)
    } else {
        top_score
    };
    push_complete(top, &mut out, &mut seen_terms, &mut seen_ids);

    let mut single_tail_prefix_counts = HashMap::<Vec<String>, usize>::new();
    let record_single_tail_prefix =
        |counts: &mut HashMap<Vec<String>, usize>, terms: &[String]| {
            if terms.len() >= 2 && terms.last().is_some_and(|t| t.chars().count() == 1) {
                let prefix = terms[..terms.len() - 1].to_vec();
                *counts.entry(prefix).or_insert(0) += 1;
            }
        };
    record_single_tail_prefix(&mut single_tail_prefix_counts, &top.candidate.terms);

    let rank0_idx = candidates
        .iter()
        .position(|c| c.primary_rank == Some(0))
        .unwrap_or(0);
    let mut composed_alts = 0_usize;
    let exact_res = req.baseline.kind == CandidateResolutionKind::Exact;

    let mut rank0_kept = false;
    if rank0_idx != top_idx {
        let rank0 = &candidates[rank0_idx];
        let keep_displaced = !rank0.chimera_penalized
            && ((top_score - rank0.final_score) <= req.weights.fallback_window
                || is_trusted_whole(whole_trusted, &rank0.candidate.term));
        if keep_displaced
            && out.len() < req.limit
            && push_complete(rank0, &mut out, &mut seen_terms, &mut seen_ids)
        {
            rank0_kept = true;
            record_single_tail_prefix(&mut single_tail_prefix_counts, &rank0.candidate.terms);
            if !rank0.has_whole_entry
                && !is_trusted_whole(whole_trusted, &rank0.candidate.term)
                && rank0.candidate.terms.len() >= 2
            {
                composed_alts += 1;
            }
        }
    }

    let top_is_word = (top.has_whole_entry || whole_entry(&top.candidate))
        && is_trusted_whole(whole_trusted, &top.candidate.term);
    let comp_window = if top_is_word {
        1.5_f32
    } else {
        (1.5 * syllables as f32).clamp(6.0, 13.0)
    };
    let primary_complete_count = candidates
        .iter()
        .filter(|rc| rc.source == CandidateSource::Primary)
        .count();
    let single_whole_exact_alt_idx = if top_is_word
        && exact_res
        && syllables == 3
        && primary_complete_count == 1
        && req.weights.max_composed_alternatives > 0
    {
        (0..candidates.len())
            .filter(|&idx| {
                let rc = &candidates[idx];
                idx != top_idx
                    && !rc.unknown_chars
                    && !rc.chimera_penalized
                    && !rc.has_whole_entry
                    && !whole_entry(&rc.candidate)
                    && rc.covered_syllables == 3
                    && rc.candidate.terms.len() == 2
                    && !ends_stranded(&rc.candidate.terms)
                    && (rc.is_personal || (window_ref_score - rc.final_score) <= 4.2)
            })
            .max_by(|&a, &b| {
                candidates[a]
                    .final_score
                    .total_cmp(&candidates[b].final_score)
                    .then_with(|| b.cmp(&a))
            })
    } else {
        None
    };
    let max_complete_total = if exact_res { req.limit } else { 4.min(req.limit) };

    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_by(|&a, &b| {
        candidates[b]
            .final_score
            .total_cmp(&candidates[a].final_score)
            .then_with(|| a.cmp(&b))
    });

    let alt_seg_window = (3.0 * syllables as f32).clamp(11.0, 16.0);
    let mut has_alt_reading = out
        .iter()
        .any(|(c, _)| c.pinyin != top.candidate.pinyin);
    let best_alt_reading_idx = (!has_alt_reading && req.weights.max_composed_alternatives > 0)
        .then(|| {
            order.iter().copied().find(|&idx| {
                if idx == top_idx || idx == rank0_idx {
                    return false;
                }
                let rc = &candidates[idx];
                let cand_syls = rc.candidate.pinyin.split_ascii_whitespace().count();
                !rc.unknown_chars
                    && rc.candidate.pinyin != top.candidate.pinyin
                    && cand_syls <= syllables
                    && rc.covered_syllables * 4 >= syllables * 3
                    && !rc.has_whole_entry
                    && !whole_entry(&rc.candidate)
                    && (rc.source == CandidateSource::Primary
                        || !ends_stranded(&rc.candidate.terms))
                    && (rc.is_personal || (window_ref_score - rc.final_score) <= alt_seg_window)
            })
        })
        .flatten();

    let mut used_full_word_sibling = false;
    for idx in order {
        if out.len() >= max_complete_total {
            break;
        }
        if idx == top_idx || (idx == rank0_idx && rank0_kept) {
            continue;
        }
        let rc = &candidates[idx];
        if rc.unknown_chars {
            continue;
        }
        if rc.source != CandidateSource::Primary && ends_stranded(&rc.candidate.terms) {
            continue;
        }
        let gap = window_ref_score - rc.final_score;
        let is_whole = rc.has_whole_entry
            || whole_entry(&rc.candidate)
            || is_trusted_whole(whole_trusted, &rc.candidate.term);
        let is_reserved_alt = !has_alt_reading && best_alt_reading_idx == Some(idx);
        let is_full_word_tail_sibling = !used_full_word_sibling
            && syllables >= 3
            && (rc.covered_syllables == syllables
                || (top.candidate.terms.len() == 2 && rc.covered_syllables + 1 == syllables))
            && top.candidate.terms.len() >= 2
            && rc.candidate.terms.len() == top.candidate.terms.len()
            && rc.candidate.terms[..rc.candidate.terms.len() - 1]
                == top.candidate.terms[..top.candidate.terms.len() - 1];
        if !is_whole
            && !rc.is_personal
            && !is_reserved_alt
            && rc.candidate.terms.len() >= 2
            && rc
                .candidate
                .terms
                .last()
                .is_some_and(|t| t.chars().count() == 1)
            && single_tail_prefix_counts
                .get(&rc.candidate.terms[..rc.candidate.terms.len() - 1])
                .copied()
                .unwrap_or(0)
                >= 2
        {
            continue;
        }
        if is_whole {
            if !rc.is_personal && gap > req.weights.word_window {
                continue;
            }
        } else {
            let cap = if !has_alt_reading
                && best_alt_reading_idx.is_some_and(|alt| alt != idx)
                && req.weights.max_composed_alternatives >= 2
            {
                req.weights.max_composed_alternatives - 1
            } else {
                req.weights.max_composed_alternatives
            };
            if composed_alts >= cap {
                continue;
            }
            let allowed_gap = if is_reserved_alt {
                alt_seg_window
            } else if single_whole_exact_alt_idx == Some(idx) {
                4.2
            } else if is_full_word_tail_sibling {
                comp_window + 3.5
            } else {
                comp_window
            };
            if !rc.is_personal && gap > allowed_gap {
                continue;
            }
        }
        if push_complete(rc, &mut out, &mut seen_terms, &mut seen_ids) {
            record_single_tail_prefix(&mut single_tail_prefix_counts, &rc.candidate.terms);
            if is_full_word_tail_sibling {
                used_full_word_sibling = true;
            }
            if rc.candidate.pinyin != top.candidate.pinyin {
                has_alt_reading = true;
            }
            if !is_whole {
                composed_alts += 1;
            }
        }
    }

    // Preserve/refresh partial word prefixes matching the top winner + competing segmentation + baseline partials
    if req.baseline.kind == CandidateResolutionKind::Decoded && syllables > 2 {
        let max_prefix_syls = (syllables - 1).min(ime_lexicon::MAX_PREFIX_WORD_SYLLABLES);
        if top_idx != rank0_idx
            && max_prefix_syls >= 2
            && let Ok(prefixes) = req.lexicon.query_decoded_prefix_terms(
                &top.candidate.term,
                &top.candidate.pinyin,
                max_prefix_syls,
                req.limit,
            )
        {
            for p in prefixes {
                if out.len() >= req.limit {
                    break;
                }
                if seen_terms.insert(p.candidate.term.clone())
                    && seen_ids.insert(p.candidate.stable_id)
                {
                    out.push((
                        p.candidate,
                        ime_lexicon::raw_consumed_bytes_for_letters(
                            req.raw_pinyin,
                            p.consumed_input_bytes,
                        ),
                    ));
                }
            }
        }
    }

    for (cand, consumed) in req.baseline_rows {
        if out.len() >= req.limit {
            break;
        }
        if *consumed < full
            && cand.term.chars().count() >= 2
            && seen_terms.insert(cand.term.clone())
            && seen_ids.insert(cand.stable_id)
        {
            out.push((cand.clone(), *consumed));
        }
    }

    if req.baseline.kind == CandidateResolutionKind::Decoded && syllables > 2 {
        let max_prefix_syls = (syllables - 1).min(ime_lexicon::MAX_PREFIX_WORD_SYLLABLES);
        let top_first_syl = top.candidate.pinyin.split_ascii_whitespace().next();
        if max_prefix_syls >= 2
            && let Some(alt_rc) = candidates
                .iter()
                .filter(|rc| {
                    !rc.unknown_chars
                        && rc.candidate.pinyin.split_ascii_whitespace().count() <= syllables
                        && rc.candidate.pinyin.split_ascii_whitespace().next() != top_first_syl
                        && (rc.is_personal || top_score - rc.final_score <= alt_seg_window)
                })
                .max_by(|a, b| a.final_score.total_cmp(&b.final_score))
            && let Ok(prefixes) = req.lexicon.query_decoded_prefix_terms(
                &alt_rc.candidate.term,
                &alt_rc.candidate.pinyin,
                max_prefix_syls,
                4,
            )
        {
            for p in prefixes {
                if out.len() >= req.limit {
                    break;
                }
                if alt_rc.candidate.term.starts_with(&p.candidate.term)
                    && seen_terms.insert(p.candidate.term.clone())
                    && seen_ids.insert(p.candidate.stable_id)
                {
                    out.push((
                        p.candidate,
                        ime_lexicon::raw_consumed_bytes_for_letters(
                            req.raw_pinyin,
                            p.consumed_input_bytes,
                        ),
                    ));
                    break;
                }
            }
        }
    }

    let top_first_syl = top.candidate.pinyin.split_ascii_whitespace().next();
    let top_leading_char = top.candidate.term.chars().next();
    let single_query_limit = req.limit.clamp(16, ime_lexicon::MAX_TOP_K);
    if out.len() < req.limit
        && let Ok(singles) = req.lexicon.query_leading_single_characters_preferring(
            req.raw_pinyin,
            top_first_syl,
            single_query_limit,
        )
    {
        if let (Some(first_char), Some(first_syl)) = (top_leading_char, top_first_syl)
            && let Some(lead) = singles.iter().find(|s| {
                s.candidate.pinyin == first_syl
                    && s.candidate.term.chars().eq(std::iter::once(first_char))
            })
        {
            let max_first_syl_single_w = singles
                .iter()
                .filter(|s| s.candidate.pinyin == first_syl)
                .map(|s| s.candidate.weight)
                .fold(0.0_f32, f32::max);
            let already_covered_by_prefix = out.iter().any(|(c, cons)| {
                *cons < full && c.term.chars().count() >= 2 && c.term.starts_with(first_char)
            });
            if (!already_covered_by_prefix || lead.candidate.weight >= max_first_syl_single_w * 0.02)
                && seen_terms.insert(lead.candidate.term.clone())
                && seen_ids.insert(lead.candidate.stable_id)
            {
                out.push((lead.candidate.clone(), lead.consumed_input_bytes));
            }
        }
        for s in singles {
            if out.len() >= req.limit {
                break;
            }
            if seen_terms.insert(s.candidate.term.clone())
                && seen_ids.insert(s.candidate.stable_id)
            {
                out.push((s.candidate, s.consumed_input_bytes));
            }
        }
    }

    for (cand, consumed) in req.baseline_rows {
        if out.len() >= req.limit {
            break;
        }
        if *consumed < full
            && seen_terms.insert(cand.term.clone())
            && seen_ids.insert(cand.stable_id)
        {
            out.push((cand.clone(), *consumed));
        }
    }

    for (orig_idx, (cand, consumed)) in req.baseline_rows.iter().enumerate() {
        if *consumed == full
            && !cand.term.chars().all(han)
            && seen_terms.insert(cand.term.clone())
            && seen_ids.insert(cand.stable_id)
        {
            let pos = orig_idx.min(out.len());
            out.insert(pos, (cand.clone(), *consumed));
        }
    }

    out.truncate(req.limit);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_lexicon::hybrid_lm::{HybridLmBuildInput, encode_hybrid_lm};
    use ime_lexicon::{IncrementalDecoder, SourceEntry, TolerancePolicy, encode};

    fn test_lexicon_and_lm() -> (Lexicon, HybridLanguageModel) {
        let entries = vec![
            SourceEntry { term: "建".into(), pinyin: "jian".into(), weight: 200.0 },
            SourceEntry { term: "见".into(), pinyin: "jian".into(), weight: 5000.0 },
            SourceEntry { term: "好".into(), pinyin: "hao".into(), weight: 8000.0 },
            SourceEntry { term: "建好".into(), pinyin: "jian hao".into(), weight: 1500.0 },
            SourceEntry { term: "仓库".into(), pinyin: "cang ku".into(), weight: 9000.0 },
            SourceEntry { term: "仓".into(), pinyin: "cang".into(), weight: 100.0 },
            SourceEntry { term: "库".into(), pinyin: "ku".into(), weight: 100.0 },
            SourceEntry { term: "即使".into(), pinyin: "ji shi".into(), weight: 50_000.0 },
            SourceEntry { term: "及时".into(), pinyin: "ji shi".into(), weight: 40_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("建好".into(), 0.02, 0.5),
                ("仓库".into(), 0.03, 0.5),
                ("见".into(), 0.02, 0.5),
                ("好".into(), 0.02, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('建', 0.02, 0.5),
                ('好', 0.05, 0.5),
                ('见', 0.02, 0.5),
                ('仓', 0.02, 0.5),
                ('库', 0.02, 0.5),
                ('即', 0.02, 0.5),
                ('时', 0.04, 0.5),
                ('及', 0.01, 0.5),
                ('使', 0.01, 0.5),
            ],
            word_bigrams: vec![(2, 3, 0.60, 0.4), (5, 3, 0.005, 0.8)],
            word_trigrams: vec![(1, 2, 3, 0.65)],
            char_bigrams: vec![(2, 3, 0.45, 0.4), (3, 5, 0.30, 0.5), (5, 6, 0.85, 0.3)],
            char_trigrams: vec![(2, 3, 5, 0.40)],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        (lexicon, lm)
    }

    fn base_request<'a>(
        lexicon: &'a Lexicon,
        hybrid_lm: &'a HybridLanguageModel,
        personal: &'a HashSet<u64>,
        raw_pinyin: &'a str,
        baseline: &'a CandidateResolution,
        baseline_rows: &'a [(Candidate, usize)],
    ) -> EngineRequest<'a> {
        EngineRequest {
            lexicon,
            hybrid_lm,
            neural: None,
            user_data: None,
            time_bucket: 0,
            personal_term_ids: personal,
            raw_pinyin,
            context: "",
            converted_prefix: "",
            document_right_context: "",
            baseline,
            recall_candidates: &[],
            baseline_rows,
            limit: 8,
            weights: EngineWeights::default(),
            locks_first: false,
            locks_homepage: false,
            association_scorer: None,
            explicit_literal_in_context: false,
            ephemeral_penalties: None,
        }
    }

    #[test]
    fn three_stage_pipeline_promotes_fluent_vr_composition_over_single_char_noise() {
        let (lexicon, lm) = test_lexicon_and_lm();
        let mut decoder = IncrementalDecoder::default();
        let baseline = decoder
            .resolve_with_policy(&lexicon, "jianhaocangku", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let mut baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), baseline.consumed_input_bytes))
            .collect();
        if let Ok(prefixes) = lexicon.query_decoded_prefix_terms("建好仓库", "jian hao cang ku", 2, 4)
        {
            for p in prefixes {
                baseline_rows.push((p.candidate, p.consumed_input_bytes));
            }
        }
        let personal = HashSet::new();
        let out = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "jianhaocangku",
            &baseline,
            &baseline_rows,
        ))
        .unwrap();
        assert_eq!(out[0].0.term, "建好仓库");
        assert!(out.iter().any(|(c, bytes)| c.term == "建好" && *bytes == 7));
    }

    #[test]
    fn three_stage_pipeline_respects_user_personal_preference() {
        let (lexicon, lm) = test_lexicon_and_lm();
        let mut decoder = IncrementalDecoder::default();
        let baseline = decoder
            .resolve_with_policy(&lexicon, "jianhaocangku", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), baseline.consumed_input_bytes))
            .collect();
        let alt = baseline
            .candidates
            .iter()
            .find(|c| c.term == "见好仓库")
            .cloned()
            .unwrap();
        let mut personal = HashSet::new();
        personal.insert(alt.stable_id);
        let out = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "jianhaocangku",
            &baseline,
            &baseline_rows,
        ))
        .unwrap();
        assert_eq!(out[0].0.term, "见好仓库");
    }

    #[test]
    fn held_exact_two_syllable_without_context_requires_strong_margin() {
        let (lexicon, lm) = test_lexicon_and_lm();
        let mut decoder = IncrementalDecoder::default();
        let baseline = decoder
            .resolve_with_policy(&lexicon, "jishi", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), baseline.consumed_input_bytes))
            .collect();
        let personal = HashSet::new();
        let out = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "jishi",
            &baseline,
            &baseline_rows,
        ))
        .unwrap();
        assert_eq!(out[0].0.term, "即使");
    }

    #[test]
    fn competing_equal_syllable_segmentation_exposes_whole_prefix_and_interleaved_singles() {
        let entries = vec![
            SourceEntry { term: "相".into(), pinyin: "xiang".into(), weight: 9000.0 },
            SourceEntry { term: "想".into(), pinyin: "xiang".into(), weight: 8000.0 },
            SourceEntry { term: "向".into(), pinyin: "xiang".into(), weight: 7000.0 },
            SourceEntry { term: "像".into(), pinyin: "xiang".into(), weight: 6000.0 },
            SourceEntry { term: "象".into(), pinyin: "xiang".into(), weight: 5000.0 },
            SourceEntry { term: "爱".into(), pinyin: "ai".into(), weight: 8000.0 },
            SourceEntry { term: "相爱".into(), pinyin: "xiang ai".into(), weight: 60_000.0 },
            SourceEntry { term: "先".into(), pinyin: "xian".into(), weight: 9500.0 },
            SourceEntry { term: "现".into(), pinyin: "xian".into(), weight: 8500.0 },
            SourceEntry { term: "改".into(), pinyin: "gai".into(), weight: 7000.0 },
            SourceEntry { term: "先改".into(), pinyin: "xian gai".into(), weight: 3000.0 },
            SourceEntry { term: "改这个".into(), pinyin: "gai zhe ge".into(), weight: 5000.0 },
            SourceEntry { term: "这".into(), pinyin: "zhe".into(), weight: 9000.0 },
            SourceEntry { term: "个".into(), pinyin: "ge".into(), weight: 9000.0 },
            SourceEntry { term: "这个".into(), pinyin: "zhe ge".into(), weight: 80_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("相爱".into(), 0.02, 0.5),
                ("先".into(), 0.03, 0.5),
                ("先改".into(), 0.01, 0.5),
                ("这个".into(), 0.04, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('相', 0.02, 0.5),
                ('爱', 0.02, 0.5),
                ('先', 0.03, 0.5),
                ('改', 0.02, 0.5),
                ('这', 0.04, 0.5),
                ('个', 0.04, 0.5),
                ('想', 0.02, 0.5),
                ('向', 0.01, 0.5),
                ('像', 0.01, 0.5),
                ('象', 0.01, 0.5),
                ('现', 0.02, 0.5),
            ],
            word_bigrams: vec![(4, 5, 0.50, 0.4)],
            word_trigrams: vec![],
            char_bigrams: vec![(4, 5, 0.45, 0.4), (5, 6, 0.40, 0.4), (6, 7, 0.85, 0.3)],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let baseline = decoder
            .resolve_with_policy(&lexicon, "xiangaizhege", 16, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let mut baseline_rows: Vec<(Candidate, usize)> = vec![(
            baseline.candidates[0].clone(),
            baseline.consumed_input_bytes,
        )];
        for p in lexicon
            .query_decoded_prefix_terms("相爱这个", "xiang ai zhe ge", 3, 4)
            .unwrap()
        {
            baseline_rows.push((p.candidate, p.consumed_input_bytes));
        }
        let personal = HashSet::new();
        let mut req = base_request(
            &lexicon,
            &lm,
            &personal,
            "xiangaizhege",
            &baseline,
            &baseline_rows,
        );
        req.recall_candidates = &baseline.candidates;
        req.limit = 10;
        let out = rank_and_format(req).unwrap();
        assert!(
            out.iter().take(5).any(|(c, b)| c.term == "先改这个" && *b == 12),
            "competing minimal segmentation whole phrase must appear on page 1: {out:?}"
        );
        assert!(
            out.iter().any(|(c, b)| c.term == "先改" && *b == 7),
            "competing minimal segmentation prefix word must be exposed: {out:?}"
        );
        let xian_pos = out.iter().position(|(c, _)| c.term == "先").unwrap();
        let xiang_tail_pos = out.iter().position(|(c, _)| c.term == "象");
        assert!(
            xiang_tail_pos.is_none_or(|tail| xian_pos < tail),
            "先 must interleave ahead of tail xiang homophones: {out:?}"
        );

        // When the `xian` reading itself wins rank-1, `xian` leading singles must come ahead of
        // `xiang` singles even if `baseline_rows` still carried `xiang` partials first.
        let mut baseline_with_xiang_singles = baseline_rows.clone();
        for s in lexicon.query_leading_single_characters("xiangaizhege", 6).unwrap() {
            baseline_with_xiang_singles.push((s.candidate, s.consumed_input_bytes));
        }
        let xian_id = baseline
            .candidates
            .iter()
            .chain(std::slice::from_ref(&out.iter().find(|(c, _)| c.term == "先改这个").unwrap().0))
            .find(|c| c.term == "先改这个")
            .unwrap()
            .stable_id;
        let personal_xian = HashSet::from([xian_id]);
        let mut req_xian = base_request(
            &lexicon,
            &lm,
            &personal_xian,
            "xiangaizhege",
            &baseline,
            &baseline_with_xiang_singles,
        );
        req_xian.recall_candidates = &baseline.candidates;
        req_xian.limit = 10;
        let out_xian = rank_and_format(req_xian).unwrap();
        assert_eq!(out_xian[0].0.term, "先改这个");
        let first_single = out_xian
            .iter()
            .find(|(c, _)| c.term.chars().count() == 1)
            .map(|(c, _)| c.term.as_str());
        assert_eq!(first_single, Some("先"), "winning xian reading must lead singles: {out_xian:?}");
    }

    #[test]
    fn whole_entry_retains_word_window_after_split_path_merge() {
        let entries = vec![
            SourceEntry { term: "在".into(), pinyin: "zai".into(), weight: 5_000_000.0 },
            SourceEntry { term: "再".into(), pinyin: "zai".into(), weight: 500_000.0 },
            SourceEntry { term: "是".into(), pinyin: "shi".into(), weight: 5_000_000.0 },
            SourceEntry { term: "实".into(), pinyin: "shi".into(), weight: 500_000.0 },
            SourceEntry { term: "试".into(), pinyin: "shi".into(), weight: 500_000.0 },
            SourceEntry { term: "实施".into(), pinyin: "shi shi".into(), weight: 500_000.0 },
            SourceEntry { term: "实时".into(), pinyin: "shi shi".into(), weight: 400_000.0 },
            SourceEntry { term: "事实".into(), pinyin: "shi shi".into(), weight: 450_000.0 },
            SourceEntry { term: "试试".into(), pinyin: "shi shi".into(), weight: 420_000.0 },
            SourceEntry { term: "在实施".into(), pinyin: "zai shi shi".into(), weight: 20_000.0 },
            SourceEntry { term: "再试试".into(), pinyin: "zai shi shi".into(), weight: 1_100.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("在实施".into(), 0.05, 0.5),
                ("再试试".into(), 0.01, 0.5),
                ("在".into(), 0.05, 0.5),
                ("实施".into(), 0.04, 0.5),
                ("事实".into(), 0.04, 0.5),
                ("实时".into(), 0.04, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('在', 0.06, 0.5),
                ('再', 0.02, 0.5),
                ('实', 0.05, 0.5),
                ('施', 0.04, 0.5),
                ('时', 0.05, 0.5),
                ('事', 0.05, 0.5),
                ('试', 0.01, 0.5),
            ],
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![(2, 4, 0.5, 0.4), (4, 5, 0.5, 0.4)],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let baseline = decoder
            .resolve_with_policy(&lexicon, "zaishishi", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        assert_eq!(baseline.kind, CandidateResolutionKind::Exact);
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), baseline.consumed_input_bytes))
            .collect();
        let personal = HashSet::new();
        let mut req = base_request(
            &lexicon,
            &lm,
            &personal,
            "zaishishi",
            &baseline,
            &baseline_rows,
        );
        req.limit = 8;
        let out = rank_and_format(req).unwrap();
        assert!(
            out.iter().any(|(c, b)| c.term == "再试试" && *b == 9),
            "whole dictionary entry merged with split path must retain word_window eligibility: {out:?}"
        );
    }

    #[test]
    fn untrusted_placeholder_whole_entry_does_not_collapse_comp_window() {
        let entries = vec![
            SourceEntry { term: "已".into(), pinyin: "yi".into(), weight: 200_000.0 },
            SourceEntry { term: "打分".into(), pinyin: "da fen".into(), weight: 140_000.0 },
            SourceEntry { term: "大".into(), pinyin: "da".into(), weight: 150_000.0 },
            SourceEntry { term: "份".into(), pinyin: "fen".into(), weight: 30_000.0 },
            SourceEntry { term: "一大份".into(), pinyin: "yi da fen".into(), weight: 85.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("已".into(), 0.03, 0.5),
                ("打分".into(), 0.03, 0.5),
                ("一大份".into(), 0.02, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('一', 0.04, 0.5),
                ('大', 0.04, 0.5),
                ('份', 0.02, 0.5),
                ('已', 0.03, 0.5),
                ('打', 0.03, 0.5),
                ('分', 0.03, 0.5),
            ],
            word_bigrams: vec![(2, 3, 0.05, 0.5)],
            word_trigrams: vec![],
            char_bigrams: vec![(5, 6, 0.08, 0.5), (6, 7, 0.6, 0.4), (2, 3, 0.3, 0.5), (3, 4, 0.4, 0.5)],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let baseline = decoder
            .resolve_with_policy(&lexicon, "yidafen", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), baseline.consumed_input_bytes))
            .collect();
        let personal = HashSet::new();
        let mut req = base_request(&lexicon, &lm, &personal, "yidafen", &baseline, &baseline_rows);
        req.context = "老师";
        req.limit = 8;
        let out = rank_and_format(req).unwrap();
        assert!(
            out.iter().any(|(c, _)| c.term == "已打分"),
            "placeholder 85.0 whole entry must not collapse comp_window and evict 已打分: {out:?}"
        );
    }

    #[test]
    fn stage1_recalls_trusted_whole_dictionary_entries_for_contextual_decode() {
        let entries = vec![
            SourceEntry { term: "字".into(), pinyin: "zi".into(), weight: 50_000.0 },
            SourceEntry { term: "段".into(), pinyin: "duan".into(), weight: 50_000.0 },
            SourceEntry { term: "字段".into(), pinyin: "zi duan".into(), weight: 80_000.0 },
            SourceEntry { term: "泄漏".into(), pinyin: "xie lou".into(), weight: 300_000.0 },
            SourceEntry { term: "写漏".into(), pinyin: "xie lou".into(), weight: 26_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("字段".into(), 0.04, 0.5),
                ("泄漏".into(), 0.04, 0.5),
                ("写漏".into(), 0.02, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('字', 0.04, 0.5),
                ('段', 0.04, 0.5),
                ('泄', 0.04, 0.5),
                ('漏', 0.04, 0.5),
                ('写', 0.04, 0.5),
            ],
            word_bigrams: vec![(2, 4, 0.40, 0.4), (2, 3, 0.01, 0.8)],
            word_trigrams: vec![],
            char_bigrams: vec![(3, 6, 0.5, 0.4)],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let baseline = decoder
            .resolve_with_policy(&lexicon, "xielou", 1, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), baseline.consumed_input_bytes))
            .collect();
        assert_eq!(baseline_rows.len(), 1);
        let personal = HashSet::new();
        let mut req = base_request(&lexicon, &lm, &personal, "xielou", &baseline, &baseline_rows);
        req.context = "字段";
        req.limit = 8;
        let out = rank_and_format(req).unwrap();
        assert!(
            out.iter().any(|(c, _)| c.term == "写漏"),
            "stage1 must recall trusted dictionary entries even if truncated from baseline_rows: {out:?}"
        );
    }

    #[test]
    fn three_syllable_trusted_exact_winner_holds_over_minor_homophone_until_strong_context() {
        let entries = vec![
            SourceEntry { term: "补进去".into(), pinyin: "bu jin qu".into(), weight: 220_000.0 },
            SourceEntry { term: "不进去".into(), pinyin: "bu jin qu".into(), weight: 4_500.0 },
            SourceEntry { term: "把".into(), pinyin: "ba".into(), weight: 80_000.0 },
            SourceEntry { term: "他".into(), pinyin: "ta".into(), weight: 80_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("把".into(), 0.03, 0.5),
                ("他".into(), 0.03, 0.005),
                ("补进去".into(), 0.02, 0.5),
                ("不进去".into(), 0.02, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('把', 0.03, 0.5),
                ('他', 0.03, 0.005),
                ('补', 0.005, 0.8),
                ('不', 0.08, 0.3),
                ('进', 0.04, 0.5),
                ('去', 0.04, 0.5),
            ],
            // Mildly favor 不 over 补 on 把 (< 6.0 final lead), strongly favor 不进去 on 他 (>= 6.0)
            word_bigrams: vec![(2, 5, 0.04, 0.5), (2, 4, 0.04, 0.5), (3, 5, 0.95, 0.05), (3, 4, 1e-6, 0.5)],
            word_trigrams: vec![],
            char_bigrams: vec![(5, 6, 0.25, 0.4), (3, 5, 0.95, 0.02), (3, 4, 1e-6, 0.5)],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let baseline = decoder
            .resolve_with_policy(&lexicon, "bujinqu", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), baseline.consumed_input_bytes))
            .collect();
        let personal = HashSet::new();

        // Empty context: trusted exact winner holds #1 despite minor homophone char_lp
        let req_empty = base_request(&lexicon, &lm, &personal, "bujinqu", &baseline, &baseline_rows);
        let out_empty = rank_and_format(req_empty).unwrap();
        assert_eq!(out_empty[0].0.term, "补进去", "empty: {out_empty:?}");
        assert!(out_empty.iter().any(|(c, _)| c.term == "不进去"));

        // Mild context (< exact_yield_margin): 补进去 holds #1
        let mut req_mild = base_request(&lexicon, &lm, &personal, "bujinqu", &baseline, &baseline_rows);
        req_mild.context = "把";
        let out_mild = rank_and_format(req_mild).unwrap();
        assert_eq!(out_mild[0].0.term, "补进去", "mild context: {out_mild:?}");

        // Strong negation context (>= exact_yield_margin): 不进去 promotes to #1
        let mut req_strong = base_request(&lexicon, &lm, &personal, "bujinqu", &baseline, &baseline_rows);
        req_strong.context = "他";
        let out_strong = rank_and_format(req_strong).unwrap();
        assert_eq!(out_strong[0].0.term, "不进去", "strong negation context: {out_strong:?}");

        // Non-Han complete mixed-English rows in baseline_rows are preserved at their slot.
        let mut rows_with_mixed = baseline_rows.clone();
        let mixed_cand = Candidate {
            stable_id: ime_lexicon::stable_candidate_id("补进GUI去", "mixed:bujinqu"),
            term: "补进GUI去".into(),
            pinyin: "mixed:bujinqu".into(),
            weight: 20.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: ime_lexicon::LexiconLayerRole::RecallOnly,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 3,
            },
            terms: vec!["补进".into(), "GUI".into(), "去".into()],
            term_pinyin: vec!["bu jin".into(), "<ascii:gui>".into(), "qu".into()],
        };
        rows_with_mixed.insert(1, (mixed_cand, "bujinqu".len()));
        let req_mixed = base_request(&lexicon, &lm, &personal, "bujinqu", &baseline, &rows_with_mixed);
        let out_mixed = rank_and_format(req_mixed).unwrap();
        assert!(
            out_mixed.iter().any(|(c, cons)| c.term == "补进GUI去" && *cons == "bujinqu".len()),
            "mixed complete candidate must survive Han ranker formatting: {out_mixed:?}"
        );
    }

    #[test]
    fn chimera_penalty_stops_locked_word_theft_while_preserving_attested_phrases_and_skips_bound_single_hoist() {
        let entries = vec![
            SourceEntry { term: "刹".into(), pinyin: "cha".into(), weight: 1_000.0 },
            SourceEntry { term: "查".into(), pinyin: "cha".into(), weight: 417_000.0 },
            SourceEntry { term: "那".into(), pinyin: "na".into(), weight: 900_000.0 },
            SourceEntry { term: "哪".into(), pinyin: "na".into(), weight: 900_000.0 },
            SourceEntry { term: "张".into(), pinyin: "zhang".into(), weight: 1_000_000.0 },
            SourceEntry { term: "间".into(), pinyin: "jian".into(), weight: 1_000_000.0 },
            SourceEntry { term: "刹那".into(), pinyin: "cha na".into(), weight: 49_000.0 },
            SourceEntry { term: "那张".into(), pinyin: "na zhang".into(), weight: 140_000.0 },
            SourceEntry { term: "哪张".into(), pinyin: "na zhang".into(), weight: 40_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("刹那".into(), 0.01, 0.5),
                ("那张".into(), 0.01, 0.5),
                ("哪张".into(), 0.005, 0.5),
                ("查".into(), 0.01, 0.5),
                ("张".into(), 0.01, 0.5),
                ("间".into(), 0.01, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('刹', 0.0003, 0.5),
                ('那', 0.02, 0.1),
                ('哪', 0.01, 0.5),
                ('张', 0.005, 0.5),
                ('查', 0.01, 0.5),
                ('间', 0.01, 0.5),
            ],
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 3, 0.92, 0.5), // 刹->那 near-zero entropy
                (3, 5, 0.25, 0.4), // 那->张 high bigram theft
                (6, 3, 0.006, 0.5), // 查->那
                (6, 4, 0.008, 0.5), // 查->哪
                (4, 5, 0.20, 0.4),  // 哪->张
            ],
            char_trigrams: vec![
                (2, 3, 7, 0.70), // 刹那间 attested
                (1, 2, 3, 0.92),
            ],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let mut decoder = IncrementalDecoder::default();

        // Unattested Chimera 刹那|张 must be penalized below 查|哪张 and 查|那张
        let baseline = decoder
            .resolve_with_policy(&lexicon, "chanazhang", 16, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let mut baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), baseline.consumed_input_bytes))
            .collect();
        if let Ok(prefixes) = lexicon.query_decoded_prefix_terms("刹那张", "cha na zhang", 2, 4) {
            for p in prefixes {
                baseline_rows.push((p.candidate, p.consumed_input_bytes));
            }
        }
        let personal = HashSet::new();
        let mut req = base_request(
            &lexicon,
            &lm,
            &personal,
            "chanazhang",
            &baseline,
            &baseline_rows,
        );
        req.recall_candidates = &baseline.candidates;
        req.limit = 8;
        let out = rank_and_format(req).unwrap();
        assert!(
            matches!(out[0].0.term.as_str(), "查哪张" | "查那张"),
            "expected 查哪张 or 查那张 to beat Chimera 刹那张: {out:?}"
        );

        // Attested 刹那间 must remain #1
        let base_jian = decoder
            .resolve_with_policy(&lexicon, "chanajian", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_jian: Vec<(Candidate, usize)> = base_jian
            .candidates
            .iter()
            .map(|c| (c.clone(), base_jian.consumed_input_bytes))
            .collect();
        let req_jian = base_request(&lexicon, &lm, &personal, "chanajian", &base_jian, &rows_jian);
        let out_jian = rank_and_format(req_jian).unwrap();
        assert_eq!(out_jian[0].0.term, "刹那间", "attested 刹那间 must stay #1: {out_jian:?}");

        // stage3_format_window must not hoist bound low-weight 刹 (1000) ahead of 查 (417000) when 刹那 prefix exists
        let mut prefix_rows = rows_jian.clone();
        if let Ok(prefixes) = lexicon.query_decoded_prefix_terms("刹那间", "cha na jian", 2, 2) {
            for p in prefixes {
                prefix_rows.push((p.candidate, p.consumed_input_bytes));
            }
        }
        let mut req_page1 = base_request(&lexicon, &lm, &personal, "chanajian", &base_jian, &prefix_rows);
        req_page1.limit = 5;
        let out_page1 = rank_and_format(req_page1).unwrap();
        assert!(
            out_page1.iter().any(|(c, _)| c.term == "查"),
            "查 must remain on page 1 instead of being displaced by low-weight bound 刹: {out_page1:?}"
        );
    }

    #[test]
    fn full_coverage_final_word_sibling_is_preserved_in_homepage_alternatives() {
        let entries = vec![
            SourceEntry { term: "用户".into(), pinyin: "yong hu".into(), weight: 500_000.0 },
            SourceEntry { term: "停止".into(), pinyin: "ting zhi".into(), weight: 500_000.0 },
            SourceEntry { term: "跟头".into(), pinyin: "gen tou".into(), weight: 12_000.0 },
            SourceEntry { term: "跟投".into(), pinyin: "gen tou".into(), weight: 8_000.0 },
            SourceEntry { term: "跟".into(), pinyin: "gen".into(), weight: 1_500_000.0 },
            SourceEntry { term: "根".into(), pinyin: "gen".into(), weight: 800_000.0 },
            SourceEntry { term: "头".into(), pinyin: "tou".into(), weight: 4_000_000.0 },
            SourceEntry { term: "投".into(), pinyin: "tou".into(), weight: 300_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("用户".into(), 0.02, 0.5),
                ("停止".into(), 0.02, 0.5),
                ("跟头".into(), 0.005, 0.5),
                ("跟投".into(), 0.004, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('用', 0.02, 0.5),
                ('户', 0.02, 0.5),
                ('停', 0.02, 0.5),
                ('止', 0.02, 0.5),
                ('跟', 0.01, 0.5),
                ('根', 0.01, 0.5),
                ('头', 0.03, 0.5),
                ('投', 0.003, 0.5),
            ],
            word_bigrams: vec![(2, 3, 0.2, 0.5)],
            word_trigrams: vec![],
            char_bigrams: vec![(2, 3, 0.5, 0.4), (4, 5, 0.5, 0.4), (6, 8, 0.5, 0.4), (6, 9, 0.02, 0.4)],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let baseline = decoder
            .resolve_with_policy(&lexicon, "yonghutingzhigentou", 16, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), baseline.consumed_input_bytes))
            .collect();
        let personal = HashSet::new();
        let mut req = base_request(
            &lexicon,
            &lm,
            &personal,
            "yonghutingzhigentou",
            &baseline,
            &baseline_rows,
        );
        req.recall_candidates = &baseline.candidates;
        req.limit = 8;
        let out = rank_and_format(req).unwrap();
        assert!(
            out.iter().any(|(c, _)| c.term == "用户停止跟投"),
            "full-coverage final-word sibling 用户停止跟投 must be preserved in page-1 alternatives: {out:?}"
        );
    }

    #[test]
    fn repelling_singleton_split_yields_to_full_word_coverage_phrase() {
        let entries = vec![
            SourceEntry { term: "跟单".into(), pinyin: "gen dan".into(), weight: 30_600.0 },
            SourceEntry { term: "终止".into(), pinyin: "zhong zhi".into(), weight: 392_000.0 },
            SourceEntry { term: "原因".into(), pinyin: "yuan yin".into(), weight: 501_000.0 },
            SourceEntry { term: "跟".into(), pinyin: "gen".into(), weight: 1_547_000.0 },
            SourceEntry { term: "根".into(), pinyin: "gen".into(), weight: 886_000.0 },
            SourceEntry { term: "但".into(), pinyin: "dan".into(), weight: 7_505_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("跟单".into(), 0.002, 0.5),
                ("终止".into(), 0.01, 0.5),
                ("原因".into(), 0.01, 0.5),
                ("跟".into(), 0.004, 0.5),
                ("但".into(), 0.015, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('跟', 0.004, 0.5),
                ('根', 0.002, 0.5),
                ('但', 0.015, 0.5),
                ('终', 0.005, 0.5),
                ('止', 0.005, 0.5),
                ('原', 0.005, 0.5),
                ('因', 0.005, 0.5),
            ],
            word_bigrams: vec![(2, 3, 0.05, 0.5), (3, 4, 0.10, 0.5)],
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 4, 0.0002, 0.5), // 跟->但 repelling pair
                (3, 4, 0.0002, 0.5), // 根->但 repelling pair
                (4, 5, 0.05, 0.4),   // 但->终
                (5, 6, 0.50, 0.4),   // 终->止
                (7, 8, 0.50, 0.4),   // 原->因
            ],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let baseline = decoder
            .resolve_with_policy(&lexicon, "gendanzhongzhiyuanyin", 16, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), baseline.consumed_input_bytes))
            .collect();
        let personal = HashSet::new();
        let mut req = base_request(
            &lexicon,
            &lm,
            &personal,
            "gendanzhongzhiyuanyin",
            &baseline,
            &baseline_rows,
        );
        req.recall_candidates = &baseline.candidates;
        req.limit = 8;
        let out = rank_and_format(req).unwrap();
        assert_eq!(
            out[0].0.term, "跟单终止原因",
            "expected 跟单终止原因 to beat fragmented 跟但/根但 split: {out:?}"
        );
    }

    #[test]
    fn intra_sentence_comma_clause_and_right_context_unlock_contextual_promotion() {
        assert!(context_has_intra_sentence_han_clause("先看这段话，"));
        assert!(context_has_intra_sentence_han_clause("国际化、"));
        assert!(context_has_intra_sentence_han_clause("字段： "));
        assert!(!context_has_intra_sentence_han_clause("先看这段话。"));
        assert!(!context_has_intra_sentence_han_clause("，"));
        assert!(!context_has_intra_sentence_han_clause("先，"));

        let entries = vec![
            SourceEntry { term: "不起".into(), pinyin: "bu qi".into(), weight: 180_000.0 },
            SourceEntry { term: "补齐".into(), pinyin: "bu qi".into(), weight: 56_000.0 },
            SourceEntry { term: "了".into(), pinyin: "le".into(), weight: 5_000_000.0 },
            SourceEntry { term: "给不起".into(), pinyin: "gei bu qi".into(), weight: 800.0 },
            SourceEntry { term: "给".into(), pinyin: "gei".into(), weight: 2_000_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("不起".into(), 0.01, 0.5),
                ("补齐".into(), 0.008, 0.5),
                ("了".into(), 0.03, 0.5),
                ("给".into(), 0.01, 0.5),
                ("给不起".into(), 0.004, 0.5),
                ("缺失".into(), 0.005, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('不', 0.02, 0.5),
                ('起', 0.01, 0.5),
                ('补', 0.006, 0.5),
                ('齐', 0.006, 0.5),
                ('了', 0.03, 0.5),
                ('给', 0.01, 0.5),
                ('缺', 0.005, 0.5),
                ('失', 0.005, 0.5),
            ],
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![
                (4, 5, 0.40, 0.4), // 补->齐
                (5, 8, 0.01, 0.4), // 齐->缺
                (2, 8, 1e-5, 0.4), // 起->缺 (unnatural before 缺失)
                (8, 9, 0.80, 0.4), // 缺->失
            ],
            char_trigrams: vec![
                (4, 5, 8, 0.25),   // 补齐缺
                (5, 8, 9, 0.45),   // 齐缺失
            ],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let mut decoder = IncrementalDecoder::default();
        let baseline = decoder
            .resolve_with_policy(&lexicon, "buqi", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let baseline_rows: Vec<(Candidate, usize)> = baseline
            .candidates
            .iter()
            .map(|c| (c.clone(), baseline.consumed_input_bytes))
            .collect();
        let personal = HashSet::new();
        let mut req_right = base_request(&lexicon, &lm, &personal, "buqi", &baseline, &baseline_rows);
        req_right.document_right_context = "缺";
        let out_right = rank_and_format(req_right).unwrap();
        assert_eq!(
            out_right[0].0.term, "补齐",
            "right context 缺 should promote trusted 补齐 over 不起: {out_right:?}"
        );

        let entries_gei = vec![
            SourceEntry { term: "给不起".into(), pinyin: "gei bu qi".into(), weight: 8_000.0 },
            SourceEntry { term: "给补齐".into(), pinyin: "gei bu qi".into(), weight: 145_000.0 },
            SourceEntry { term: "给".into(), pinyin: "gei".into(), weight: 2_000_000.0 },
            SourceEntry { term: "不起".into(), pinyin: "bu qi".into(), weight: 180_000.0 },
            SourceEntry { term: "补齐".into(), pinyin: "bu qi".into(), weight: 56_000.0 },
        ];
        let lexicon_gei = Lexicon::from_bytes(encode(&entries_gei).unwrap()).unwrap();
        let lm_gei_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("给不起".into(), 0.02, 0.5),
                ("给补齐".into(), 0.002, 0.5),
                ("给".into(), 0.01, 0.5),
                ("不起".into(), 0.01, 0.5),
                ("补齐".into(), 0.004, 0.5),
                ("差额".into(), 0.005, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('给', 0.015, 0.5),
                ('不', 0.02, 0.5),
                ('起', 0.01, 0.5),
                ('补', 0.004, 0.5),
                ('齐', 0.004, 0.5),
                ('差', 0.005, 0.5),
                ('额', 0.005, 0.5),
            ],
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![
                (2, 3, 0.30, 0.4),  // 给->不
                (3, 4, 0.40, 0.4),  // 不->起
                (2, 5, 0.04, 0.4),  // 给->补
                (5, 6, 0.30, 0.4),  // 补->齐
                (6, 7, 0.25, 0.4),  // 齐->差
                (4, 7, 1e-5, 0.4),  // 起->差
                (7, 8, 0.85, 0.4),  // 差->额
            ],
            char_trigrams: vec![
                (2, 3, 4, 0.50), // 给不起
                (5, 6, 7, 0.45), // 补齐差
                (6, 7, 8, 0.70), // 齐差额
            ],
        })
        .unwrap();
        let lm_gei = HybridLanguageModel::from_bytes(lm_gei_bytes).unwrap();
        let mut dec_gei = IncrementalDecoder::default();
        let base_gei = dec_gei
            .resolve_with_policy(&lexicon_gei, "geibuqi", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_gei: Vec<(Candidate, usize)> = base_gei
            .candidates
            .iter()
            .map(|c| (c.clone(), base_gei.consumed_input_bytes))
            .collect();
        let req_gei_bare = base_request(&lexicon_gei, &lm_gei, &personal, "geibuqi", &base_gei, &rows_gei);
        let out_gei_bare = rank_and_format(req_gei_bare).unwrap();
        assert_eq!(
            out_gei_bare[0].0.term, "给不起",
            "bare geibuqi should default to 给不起 when lex_deficit < 3.0: {out_gei_bare:?}"
        );
        let mut req_gei_right = base_request(&lexicon_gei, &lm_gei, &personal, "geibuqi", &base_gei, &rows_gei);
        req_gei_right.document_right_context = "差额";
        let out_gei_right = rank_and_format(req_gei_right).unwrap();
        assert_eq!(
            out_gei_right[0].0.term, "给补齐",
            "right context 差额 should promote peer trusted 给补齐 over 给不起: {out_gei_right:?}"
        );
    }

    #[test]
    fn structured_numeric_right_and_list_guards_rank_consistently() {
        let entries = vec![
            SourceEntry { term: "越".into(), pinyin: "yue".into(), weight: 1_069_000.0 },
            SourceEntry { term: "月".into(), pinyin: "yue".into(), weight: 546_000.0 },
            SourceEntry { term: "约".into(), pinyin: "yue".into(), weight: 526_000.0 },
            SourceEntry { term: "这".into(), pinyin: "zhe".into(), weight: 17_600_000.0 },
            SourceEntry { term: "折".into(), pinyin: "zhe".into(), weight: 248_000.0 },
            SourceEntry { term: "分支".into(), pinyin: "fen zhi".into(), weight: 109_000.0 },
            SourceEntry { term: "分".into(), pinyin: "fen".into(), weight: 4_500_000.0 },
            SourceEntry { term: "之".into(), pinyin: "zhi".into(), weight: 1_170_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("分支".into(), 0.01, 0.5),
                ("分".into(), 0.02, 0.5),
                ("之".into(), 0.02, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('越', 0.02, 0.5),
                ('月', 0.01, 0.5),
                ('约', 0.01, 0.5),
                ('这', 0.03, 0.5),
                ('折', 0.005, 0.5),
                ('分', 0.02, 0.5),
                ('之', 0.02, 0.5),
                ('支', 0.01, 0.5),
            ],
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![(7, 8, 0.25, 0.4)],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let personal = HashSet::new();
        let mut dec = IncrementalDecoder::default();

        // 1. "12" + yue -> 月, while "" | "100人" + yue -> 约
        let base_yue = dec
            .resolve_with_policy(&lexicon, "yue", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_yue: Vec<(Candidate, usize)> = base_yue
            .candidates
            .iter()
            .map(|c| (c.clone(), base_yue.consumed_input_bytes))
            .collect();
        let mut req_month = base_request(&lexicon, &lm, &personal, "yue", &base_yue, &rows_yue);
        req_month.context = "12";
        assert_eq!(rank_and_format(req_month).unwrap()[0].0.term, "月");

        let mut req_approx = base_request(&lexicon, &lm, &personal, "yue", &base_yue, &rows_yue);
        req_approx.document_right_context = "100人";
        assert_eq!(rank_and_format(req_approx).unwrap()[0].0.term, "约");

        // 2. "\n1. " + zhe MUST stay 这 (list marker guard), while "打8" + zhe -> 折
        let base_zhe = dec
            .resolve_with_policy(&lexicon, "zhe", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_zhe: Vec<(Candidate, usize)> = base_zhe
            .candidates
            .iter()
            .map(|c| (c.clone(), base_zhe.consumed_input_bytes))
            .collect();
        let mut req_list = base_request(&lexicon, &lm, &personal, "zhe", &base_zhe, &rows_zhe);
        req_list.context = "\n1. ";
        assert_eq!(rank_and_format(req_list).unwrap()[0].0.term, "这");

        let mut req_disc = base_request(&lexicon, &lm, &personal, "zhe", &base_zhe, &rows_zhe);
        req_disc.context = "打8";
        assert_eq!(rank_and_format(req_disc).unwrap()[0].0.term, "折");

        // 3. "3" + fenzhi recalls and promotes 分之 over 分支
        let base_fz = dec
            .resolve_with_policy(&lexicon, "fenzhi", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_fz: Vec<(Candidate, usize)> = base_fz
            .candidates
            .iter()
            .map(|c| (c.clone(), base_fz.consumed_input_bytes))
            .collect();
        let mut req_fz = base_request(&lexicon, &lm, &personal, "fenzhi", &base_fz, &rows_fz);
        req_fz.context = "3";
        assert_eq!(rank_and_format(req_fz).unwrap()[0].0.term, "分之");
    }

    #[test]
    fn ephemeral_penalties_demote_rejected_top1_in_single_and_held_two_syllable_inputs() {
        let lex_bytes = ime_lexicon::encode(&[
            SourceEntry {
                term: "好".to_owned(),
                pinyin: "hao".to_owned(),
                weight: 400.0,
            },
            SourceEntry {
                term: "号".to_owned(),
                pinyin: "hao".to_owned(),
                weight: 280.0,
            },
            SourceEntry {
                term: "不及".to_owned(),
                pinyin: "bu ji".to_owned(),
                weight: 300.0,
            },
            SourceEntry {
                term: "不急".to_owned(),
                pinyin: "bu ji".to_owned(),
                weight: 200.0,
            },
        ])
        .unwrap();
        let lexicon = Lexicon::from_bytes(lex_bytes).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("好".into(), 0.30, 0.5),
                ("号".into(), 0.15, 0.5),
                ("不及".into(), 0.25, 0.5),
                ("不急".into(), 0.15, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('好', 0.3, 0.5),
                ('号', 0.2, 0.5),
                ('不', 0.3, 0.5),
                ('及', 0.2, 0.5),
                ('急', 0.1, 0.5),
            ],
            word_bigrams: Vec::new(),
            word_trigrams: Vec::new(),
            char_bigrams: Vec::new(),
            char_trigrams: Vec::new(),
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let personal = HashSet::new();
        let mut dec = IncrementalDecoder::default();

        // 1. Single-syllable retype within 3s even in empty/structured context flips Top-1 from 好 -> 号.
        let base_hao = dec
            .resolve_with_policy(&lexicon, "hao", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_hao: Vec<(Candidate, usize)> = base_hao
            .candidates
            .iter()
            .map(|c| (c.clone(), base_hao.consumed_input_bytes))
            .collect();
        let hao_id = rows_hao[0].0.stable_id;
        assert_eq!(rows_hao[0].0.term, "好");

        let mut penalties = HashMap::new();
        penalties.insert(hao_id, 4.5);
        let mut req_hao = base_request(&lexicon, &lm, &personal, "hao", &base_hao, &rows_hao);
        req_hao.context = "12";
        req_hao.ephemeral_penalties = Some(&penalties);
        assert_eq!(rank_and_format(req_hao).unwrap()[0].0.term, "号");

        // 2. Two-syllable exact match (held_by_dictionary at empty context) yields 不及 -> 不急 when penalized.
        let base_buji = dec
            .resolve_with_policy(&lexicon, "buji", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_buji: Vec<(Candidate, usize)> = base_buji
            .candidates
            .iter()
            .map(|c| (c.clone(), base_buji.consumed_input_bytes))
            .collect();
        assert_eq!(rows_buji[0].0.term, "不及");
        let buji_penalties: HashMap<u64, f32> = [(rows_buji[0].0.stable_id, 4.5)].into_iter().collect();
        let mut req_buji = base_request(&lexicon, &lm, &personal, "buji", &base_buji, &rows_buji);
        req_buji.ephemeral_penalties = Some(&buji_penalties);
        assert_eq!(rank_and_format(req_buji).unwrap()[0].0.term, "不急");
    }

    #[test]
    fn non_han_soft_carry_promotes_single_syllable_structured_candidate() {
        let lex_bytes = ime_lexicon::encode(&[
            SourceEntry {
                term: "段".to_owned(),
                pinyin: "duan".to_owned(),
                weight: 300.0,
            },
            SourceEntry {
                term: "端".to_owned(),
                pinyin: "duan".to_owned(),
                weight: 220.0,
            },
        ])
        .unwrap();
        let lexicon = Lexicon::from_bytes(lex_bytes).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("段".into(), 0.25, 0.5),
                ("端".into(), 0.15, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('段', 0.25, 0.5),
                ('端', 0.15, 0.5),
            ],
            word_bigrams: Vec::new(),
            word_trigrams: Vec::new(),
            char_bigrams: Vec::new(),
            char_trigrams: Vec::new(),
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let personal = HashSet::new();
        let mut dec = IncrementalDecoder::default();

        let base_duan = dec
            .resolve_with_policy(&lexicon, "duan", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_duan: Vec<(Candidate, usize)> = base_duan
            .candidates
            .iter()
            .map(|c| (c.clone(), base_duan.consumed_input_bytes))
            .collect();
        assert_eq!(rows_duan[0].0.term, "段");

        // Without soft carry, empty context keeps lexical Top-1 ("段").
        let req_empty = base_request(&lexicon, &lm, &personal, "duan", &base_duan, &rows_duan);
        assert_eq!(
            rank_and_format_with_soft_carry(req_empty, "", 0.0).unwrap()[0].0.term,
            "段"
        );

        // With cross-Enter non-Han soft carry "Web", single-syllable "duan" inherits `ascii:web`
        // structured slot and promotes "端" over "段".
        let req_soft = base_request(&lexicon, &lm, &personal, "duan", &base_duan, &rows_duan);
        assert_eq!(
            rank_and_format_with_soft_carry(req_soft, "Web", 1.0).unwrap()[0].0.term,
            "端"
        );
    }

    #[test]
    fn locked_low_score_top_anchors_alternative_window_to_strongest_admissible_candidate() {
        // Reproduces the cascade where locking rank0 on a poor-LM-score exact entry
        // collapsed `top_score` and let low-quality composed alternatives pass `comp_window`.
        let lex_bytes = ime_lexicon::encode_layered(&[
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "窗前明月咣".to_owned(),
                    pinyin: "chuang qian ming yue guang".to_owned(),
                    weight: 6_719.75,
                },
                role: LexiconLayerRole::RecallOnly,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "床前明月光".to_owned(),
                    pinyin: "chuang qian ming yue guang".to_owned(),
                    weight: 3_560.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "窗前明月光".to_owned(),
                    pinyin: "chuang qian ming yue guang".to_owned(),
                    weight: 100.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "床前".to_owned(),
                    pinyin: "chuang qian".to_owned(),
                    weight: 26_740.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "窗前".to_owned(),
                    pinyin: "chuang qian".to_owned(),
                    weight: 46_625.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "明月".to_owned(),
                    pinyin: "ming yue".to_owned(),
                    weight: 40_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "逛".to_owned(),
                    pinyin: "guang".to_owned(),
                    weight: 68_458.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "光".to_owned(),
                    pinyin: "guang".to_owned(),
                    weight: 2_185_664.0,
                },
                role: LexiconLayerRole::Trusted,
            },
        ])
        .unwrap();
        let lexicon = Lexicon::from_bytes(lex_bytes).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("床前明月光".into(), 0.25, 0.5),
                ("窗前明月光".into(), 0.05, 0.5),
                ("窗前明月咣".into(), 1e-6, 0.5),
                ("床前".into(), 0.05, 0.5),
                ("明月".into(), 0.05, 0.5),
                ("逛".into(), 1e-4, 0.5),
                ("光".into(), 0.1, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('床', 0.1, 0.5),
                ('窗', 0.1, 0.5),
                ('前', 0.1, 0.5),
                ('明', 0.1, 0.5),
                ('月', 0.1, 0.5),
                ('光', 0.1, 0.5),
                ('咣', 1e-5, 0.5),
                ('逛', 1e-4, 0.5),
            ],
            // Vocab indices: 0="<unk>", 1="<s>", 2="床前明月光", 3="窗前明月光", 4="窗前明月咣", ...
            word_bigrams: vec![(1, 2, 0.8, 0.5)],
            word_trigrams: Vec::new(),
            // Char indices: 0='\0', 1='\x01', 2='床', 3='窗', 4='前', 5='明', 6='月', 7='光', 8='咣', 9='逛'
            char_bigrams: vec![
                (1, 2, 0.7, 0.5),
                (1, 3, 0.05, 0.5),
                (2, 4, 0.8, 0.5),
                (3, 4, 0.2, 0.5),
                (4, 5, 0.8, 0.5),
                (5, 6, 0.9, 0.5),
                (6, 7, 0.9, 0.5),
                (6, 8, 1e-5, 0.5),
                (6, 9, 1e-5, 0.5),
            ],
            char_trigrams: Vec::new(),
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let personal = HashSet::new();
        let mut dec = IncrementalDecoder::default();

        let base = dec
            .resolve_with_policy(
                &lexicon,
                "chuangqianmingyueguang",
                12,
                16,
                TolerancePolicy::disabled(),
            )
            .unwrap()
            .unwrap();
        let raw_len = "chuangqianmingyueguang".len();
        let rows: Vec<(Candidate, usize)> = lexicon
            .query("chuangqianmingyueguang", 3)
            .unwrap()
            .into_iter()
            .map(|c| (c, raw_len))
            .collect();
        assert_eq!(rows[0].0.term, "窗前明月咣");
        // Also include a low-quality composed recall candidate (`床前|明月|逛`).
        let junk_composed = lexicon
            .compose_exact_path(
                &["床前".into(), "明月".into(), "逛".into()],
                &["chuang qian".into(), "ming yue".into(), "guang".into()],
            )
            .unwrap()
            .expect("compose 床前|明月|逛");
        let recall = vec![junk_composed.clone()];

        // Even when rank0 (`窗前明月咣`) is locked via explicit_literal_in_context,
        // `stage3_format_window` must anchor gaps against the strongest admissible candidate
        // (`床前明月光`) so the low-quality composed sentence `床前明月逛` is filtered out.
        let mut req = base_request(&lexicon, &lm, &personal, "chuangqianmingyueguang", &base, &rows);
        req.recall_candidates = &recall;
        req.explicit_literal_in_context = true;
        let out = rank_and_format(req).unwrap();
        let terms: Vec<&str> = out.iter().map(|(c, _)| c.term.as_str()).collect();
        assert!(terms.contains(&"床前明月光"), "fluent exact whole must survive: {terms:?}");
        assert!(
            !terms.contains(&"床前明月逛"),
            "low-quality composed alternative must not flood page 1 when top is locked to a weak row: {terms:?}"
        );

        // Without explicit_literal_in_context, normal LM ranking promotes `床前明月光` to #1
        // and still excludes `床前明月逛`.
        let mut req_unlocked =
            base_request(&lexicon, &lm, &personal, "chuangqianmingyueguang", &base, &rows);
        req_unlocked.recall_candidates = &recall;
        let out_unlocked = rank_and_format(req_unlocked).unwrap();
        assert_eq!(out_unlocked[0].0.term, "床前明月光");
        assert!(
            out_unlocked.iter().all(|(c, _)| c.term != "床前明月逛"),
            "unlocked ranking must also exclude low-quality composed alternative"
        );
    }
}
