#![forbid(unsafe_code)]

pub mod spoken_collocations;
pub mod t9;
pub mod structured_adjacency;

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::Mutex;

pub use t9::{T9EngineRequest, T9RankedCandidate, rank_t9_and_format, rank_t9_candidates};

use ime_context::{
    ContextFeaturesV2, StructuredBoundaryExtractor, StructuredContextSlots,
};
use ime_lexicon::hybrid_lm::{
    COMMA_CHAR_ALPHA, COMMA_WORD_ALPHA, ClauseAwareContinuationScorer, HybridLanguageModel,
    extract_intra_sentence_pre_comma_han, is_clause_final_modal_clitic,
    is_medial_structural_particle,
};
use ime_lexicon::standalone_table::lookup_measured_standalone;
use ime_lexicon::{
    Candidate, CandidateResolution, CandidateResolutionKind, CandidateScoreKind, DecodeResult,
    LanguageGuidedOptions, Lexicon, LexiconLayerRole, has_f2b_ba_disposal_at,
    has_na_disposal_pivot, monotonic_construction_bonus, stable_candidate_id,
    starts_with_demonstrative_classifier,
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
    pub recall_only_word_window: f32,
    pub max_composed_alternatives: usize,
    pub single_syllable_margin: f32,
    pub held_exact_margin: f32,
    pub exact_yield_margin: f32,
    pub exact_yield_fluency_per_syl: f32,
    pub right_context_margin: f32,
    pub same_frame_rival_margin: f32,
    pub subword_slot_cap: f32,
    pub subword_sentence_cap: f32,
}

impl EngineWeights {
    /// Fusion weights calibrated for large-tier (`>= 16 MiB`, e.g. `29.5M 8L×512d` INT8)
    /// primary neural models whose lower perplexity (`~4.6 bpt`) warrants stronger Stage-2
    /// weighting while `neural_score_scale` keeps Stage-3 recall windows & fragmentation guards
    /// invariant.
    #[must_use]
    pub fn for_large_neural() -> Self {
        Self {
            neural_weight: 2.25,
            ..Self::default()
        }
    }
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
            word_window: 16.0,
            recall_only_word_window: 9.5,
            max_composed_alternatives: 2,
            single_syllable_margin: 5.0,
            held_exact_margin: 8.0,
            exact_yield_margin: 6.0,
            exact_yield_fluency_per_syl: -5.5,
            right_context_margin: 5.0,
            same_frame_rival_margin: 0.85,
            subword_slot_cap: 0.95,
            subword_sentence_cap: 1.40,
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

const STAGE1_RECALL_ONLY_MIN_WEIGHT: f32 = 1_500.0;

#[derive(Default)]
struct Stage1Hints {
    #[cfg_attr(not(feature = "ort"), allow(dead_code))]
    priority_neural_terms: HashSet<String>,
    /// Maps a `Primary` candidate term to its non-aspect low-weight (`< 8_000.0`) `>= 3`-syllable
    /// sub-terms `(sub_term, weight)` so shared long idioms are excluded at promotion time.
    low_weight_long_terms: HashMap<String, Vec<(String, f32)>>,
    /// Per-candidate Bayesian pronunciation-consistency penalty parallel to `stage1`'s `ranked`
    /// output, applied in `stage2_score_contextual`'s `held_by_dictionary` branch as well.
    pron_mismatch_penalties: Vec<f32>,
    /// Marks candidates with a phonetically impossible cross-term pronunciation chimera
    /// (`is_composed == true`, e.g. `行|动` under `hang dong`, `石|昊` under `dan hao`), which
    /// must never defeat a phonetically valid candidate even under strong neural context.
    pron_chimeras: Vec<bool>,
    /// Marks candidates that received soft M2-B / M2-C1 aspect calibration (`zai_pen > 0.0`,
    /// `!zai_marks_chimera`), enabling symmetric Stage-2 neural twin prior neutralization on the
    /// matching `'再'` twin without dragging either twin below unrelated homophones.
    zai_aspect_soft_penalized: Vec<bool>,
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
    pub(crate) neural_evaluated: bool,
    pub(crate) neural_closure: Option<f32>,
    pub(crate) neural_eos: Option<f32>,
    pub(crate) neural_closure_bonus: f32,
    pub(crate) user_score: f32,
    pub(crate) subword_user_score: f32,
    pub(crate) final_score: f32,
    pub(crate) is_personal: bool,
    pub(crate) has_whole_entry: bool,
    pub(crate) chimera_penalized: bool,
    pub(crate) spoken_total_bonus: f32,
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
    pub spoken_collocations: Option<&'a dyn spoken_collocations::SpokenCollocationScorer>,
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

    let (mut ranked, whole_trusted, stage1_hints) = stage1_collect_and_score(
        &req,
        &complete_rows,
        &combined_ctx,
        &soft_clause,
        soft_weight,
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
        &whole_trusted,
        &combined_ctx,
        &soft_clause,
        soft_weight,
        syllables,
        han_ctx,
        &structured_slots,
        &stage1_hints,
    );
    let top_idx = select_top_candidate_with_soft_carry_clause_and_hints(
        &req,
        &ranked,
        &whole_trusted,
        &combined_ctx,
        &soft_clause,
        han_ctx,
        soft_weight,
        syllables,
        &structured_slots,
        &stage1_hints,
    );
    let top_idx = apply_document_right_context(
        &req,
        &ranked,
        &whole_trusted,
        &combined_ctx,
        &soft_clause,
        syllables,
        top_idx,
        &stage1_hints,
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

// Pure bound morphemes & bound disyllabic fragments that cannot stand alone as a sentence-final
// single-character word (33 free modal particles, separable V-O objects/classifiers, and
// resultative/potential complements were removed per docs/170 L1.1).
const BOUND_CHARS: &str = "\
     国子生学发成分家行们自作现度法方化电同机主合体应部明性经公物间样工\
     进什力量然业数种民十特结安文重制期系知政意代情产直海形感员入利果\
     喜乐计己怎建提程设立常欢接影管教世反保候品流身运解些统质战色口务友几院\
     试构示级规交目认料记格模界据校研布标导展资收始油司服节持师术联传具复演温究视题\
     义测府广列备调造技社香士增论效参证确速验权办响显音思注首观议整根存决专容必游眼告\
     置赛素阳续支朋曲积京商湾领材失境望采许害息致际限象况降历推纪密言委例域施育\
     护职精营艺划射功终识农击引居织消析围案优医控移适济吸孩责般粒举附预征创检防\
     争午助协律评简幸括继念衣止承企绝监异录似洲独势婚陆众落述航突稳诉紧印担察毕溶批\
     径皇严遇宣习肯督昨估户序典激污险执择慕讨劳审坚销沉警财扩损浓筑束舍策免央频革探\
     遗努闻释予尺厉裂逐羡临益训概弃符申购渐竟虑误阻刻旋否络辑盟股暴拥售植漂乎拟餐迎鲜\
     授判顾疗缩答触描阴违亡阵础默献玻呼融恭惜途综摄凝貌庭挥燃婆衡寸漫塑轨址秘操璃危陷\
     汽恐幕娘促迹循享障罚疑避映竞睛妇徒访殖税讯隙螺刑趣侵腐迫蚀涉措媒耗励援械梯忆龄\
     递壤毫眠荐稀扰匀趋姨倾绩肚暂夺驱贡怜册偿殊辐辈厦恢爵刊捕繁鉴肤贸垃疫圾俗圳逝愉炼\
     衍详谋忽糕萄纤灾幻纠彼欺暑患颁腊览誉诞诱旦抑疾碍杭奋绪袖宵遵慰烷苹矩浙悔篮妒啡谐\
     疆跃询娱阅宙履乳嫉滋辩擦矿怖畜棉羞筹乏株荧悉纷厘瞬谅疲胁逻舶燥狱悠揭诊尴厨侦叛陕\
     荡隧寂骤胀厕禽涯践踪缴饺拾淀掘萃搅郊寞榴媳泄膨悄擅惑勉歧驳丈侣溃讼姻噪饲恼蜗\
     橡拘乾咨脾漠憾潇巾焚晰粹蔽惧氛愤俯骄掩唤谊矫谣玫凰斥耦瑰擎膀厢慨惩俘辱募讽蔬孢茫\
     愧汰牲鄙缔蹈耻肪唧贷寓汕厥嘲琐纺阐簧倡馈拯稣奠椭奢姥葩酵酬牺菩浏匆匙溯柠祷馏翌\
     摧哺骚睫犀锚弛翡蕉猥啮檬腺沦腓伺恍葫缆顷菠衷嗓蝴妨昧馒柬瑚蠕噩烛莞惚僚";

fn is_bound_han(ch: char) -> bool {
    BOUND_CHARS.contains(ch)
}

fn is_hard_bound_lianmian_char(ch: char) -> bool {
    matches!(
        ch,
        '刹' | '尴'
            | '尬'
            | '萄'
            | '葡'
            | '圾'
            | '垃'
            | '圳'
            | '惚'
            | '僚'
            | '彷'
            | '徨'
            | '徘'
            | '徊'
            | '蝴'
            | '蝶'
            | '蜘'
            | '蛛'
            | '蟑'
            | '螂'
    )
}

pub(crate) fn ends_stranded(terms: &[String]) -> bool {
    terms.len() >= 2
        && terms.last().is_some_and(|last| {
            let mut chars = last.chars();
            matches!((chars.next(), chars.next()), (Some(only), None) if is_bound_han(only))
        })
}

pub(crate) fn ends_stranded_with_lm(terms: &[String], lm: &HybridLanguageModel) -> bool {
    if !ends_stranded(terms) {
        return false;
    }
    let Some(last_ch) = terms.last().and_then(|t| t.chars().next()) else {
        return true;
    };
    let prev = terms[terms.len() - 2].as_str();
    if matches!(prev, "的" | "得" | "不" | "个" | "点" | "些" | "这" | "那" | "哪")
        && !is_hard_bound_lianmian_char(last_ch)
        && lm.char_unigram_log_prob(last_ch).is_some_and(|lp| lp >= -9.2)
    {
        return false;
    }
    true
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

pub(crate) fn representation_score_cached(
    lexicon: &Lexicon,
    candidate: &Candidate,
    min_syllables: usize,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
) -> io::Result<Option<f32>> {
    if candidate.term.is_empty()
        || !candidate.term.chars().all(han)
        || candidate.terms.concat() != candidate.term
        || candidate.terms.is_empty()
        || candidate.terms.len() != candidate.term_pinyin.len()
    {
        return Ok(None);
    }
    lexicon.path_lexical_score_with(
        &candidate.terms,
        &candidate.term_pinyin,
        min_syllables,
        |term, reading| {
            let key = (term.to_owned(), reading.to_owned());
            if let Some(&cached) = weight_cache.get(&key) {
                return Ok(cached);
            }
            let w = lexicon.term_weight(term, reading)?;
            weight_cache.insert(key, w);
            Ok(w)
        },
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NeuralClosureMode {
    None,
    Eos,
    Sep,
    EosOrSep,
}

/// Maps `document_right_context` to the training-time right-boundary closure target:
/// - Immediate Han or ASCII alphanumeric continuation (even after leading horizontal space,
///   e.g. `"问题解决"`, `"API改一下"`, `" API改一下"`, `"100个"`), or mid-sentence opening
///   quotes/guillemets/backticks introducing an object/title/code span (`"《规范》改一下"`,
///   `"“接口”改一下"`, ``"`API`改一下"``, `"\"API\"改一下"`): `None`
/// - Empty / horizontal whitespace only: `EosOrSep` (`logaddexp(<eos>, <sep>)`)
/// - Sentence-final punctuation (`。！？!?；;…\n\r`): `Eos`
/// - Other clause / closing punctuation (`，、,:：）)】》」』”’` etc.): `Sep`
pub(crate) fn neural_closure_mode(document_right_context: &str) -> NeuralClosureMode {
    let mut chars = document_right_context.chars();
    let Some(first) = chars.next() else {
        return NeuralClosureMode::EosOrSep;
    };
    if han(first) || first.is_ascii_alphanumeric() {
        return NeuralClosureMode::None;
    }
    let trimmed = document_right_context.trim_start_matches([' ', '\t', '\u{3000}']);
    let mut trimmed_chars = trimmed.chars();
    let Some(sig) = trimmed_chars.next() else {
        return NeuralClosureMode::EosOrSep;
    };
    if han(sig) || sig.is_ascii_alphanumeric() {
        return NeuralClosureMode::None;
    }
    // Opening quotes and guillemets introduce a quoted title/object span mid-sentence
    // (`把《规范》改一下`, `把“接口”改一下`).
    if matches!(sig, '《' | '“' | '‘' | '「' | '『') {
        return NeuralClosureMode::None;
    }
    // Symmetric quotes and inline-code backticks (`"`, `'`, `` ` ``) act as opening delimiters
    // when immediately followed by Han or ASCII alphanumeric (`把"API"改一下`, ``把`API`改一下``),
    // and as closing delimiters otherwise (`改吧"，`, ``改吧`。``, ``改吧` ``).
    if matches!(sig, '"' | '\'' | '`')
        && trimmed_chars
            .next()
            .is_some_and(|next| han(next) || next.is_ascii_alphanumeric())
    {
        return NeuralClosureMode::None;
    }
    if matches!(
        sig,
        '。' | '！' | '？' | '!' | '?' | '；' | ';' | '…' | '\n' | '\r'
    ) {
        NeuralClosureMode::Eos
    } else {
        NeuralClosureMode::Sep
    }
}

/// Extracts up to 4 Han characters from mid-sentence `document_right_context` (`NeuralClosureMode::None`),
/// returning `(han_head, is_direct_han)`:
/// - Direct Han or Han immediately inside opening quotes / book-title marks
///   (`"问题解决"` -> `("问题解决", true)`, `"《规范》改一下"` -> `("规范", true)`,
///    `"“接口”改一下"` -> `("接口", true)`): directly adjacent to the cursor (`is_direct_han = true`).
/// - Han following a leading short inline ASCII / code / quoted ASCII span
///   (`"API改一下"`, ``"`API`改一下"``, `"\"API\"改一下"` -> `("改一下", false)`): an inline non-Han
///   object sits between the cursor and the Han predicate (`is_direct_han = false`).
/// Returns `None` whenever `neural_closure_mode(document_right_context) != NeuralClosureMode::None`.
pub(crate) fn extract_right_context_han_head(document_right_context: &str) -> Option<(String, bool)> {
    if neural_closure_mode(document_right_context) != NeuralClosureMode::None {
        return None;
    }
    let trimmed = document_right_context.trim_start_matches([' ', '\t', '\u{3000}']);
    let mut rest = trimmed;
    let first = rest.chars().next()?;
    if han(first) {
        let head: String = rest.chars().take_while(|&c| han(c)).take(4).collect();
        return (!head.is_empty()).then_some((head, true));
    }
    let mut closing_quote: Option<char> = None;
    if matches!(first, '《' | '“' | '‘' | '「' | '『' | '`' | '"' | '\'') {
        closing_quote = Some(match first {
            '《' => '》',
            '“' => '”',
            '‘' => '’',
            '「' => '」',
            '『' => '』',
            other => other,
        });
        rest = rest[first.len_utf8()..].trim_start_matches([' ', '\t', '\u{3000}']);
        if let Some(after_q) = rest.chars().next()
            && han(after_q)
        {
            let head: String = rest.chars().take_while(|&c| han(c)).take(4).collect();
            return (!head.is_empty()).then_some((head, true));
        }
    }
    // Look past up to 2 short inline ASCII / code tokens (`API`, `v2`, `API v2`, `` `API` ``,
    // `"API"`), bounded to 24 bytes total so long English prose does not pull a distant Han head.
    let mut consumed_ascii = 0_usize;
    let mut tokens_skipped = 0_usize;
    while tokens_skipped < 2 && consumed_ascii < 24 {
        let tok_len = rest
            .bytes()
            .take(24 - consumed_ascii)
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
            .count();
        if tok_len == 0 {
            break;
        }
        rest = &rest[tok_len..];
        consumed_ascii += tok_len;
        tokens_skipped += 1;
        if let Some(cq) = closing_quote
            && let Some(stripped) = rest.strip_prefix(cq)
        {
            rest = stripped;
            break;
        }
        let after_sp = rest.trim_start_matches([' ', '\t', '\u{3000}']);
        if after_sp.chars().next().is_some_and(han) {
            rest = after_sp;
            break;
        }
        if after_sp.len() < rest.len() {
            rest = after_sp;
        } else {
            break;
        }
    }
    if consumed_ascii == 0 {
        return None;
    }
    rest = rest.trim_start_matches([' ', '\t', '\u{3000}']);
    let head: String = rest.chars().take_while(|&c| han(c)).take(4).collect();
    (!head.is_empty()).then_some((head, false))
}

/// Computes the clause-final modal particle portion of `ime-lexicon`'s `grammatical_frame_bonus`
/// (`吗/呢/吧/啊/呀`, strictly excluding medial aspectual `了/过/着`), which is suppressed when
/// mid-sentence right context (`NeuralClosureMode::None`) proves the clause is not closing.
fn mid_sentence_modal_frame_suppression(terms: &[String], term_pinyin: &[String]) -> f32 {
    if terms.len() < 2 || terms.len() != term_pinyin.len() {
        return 0.0;
    }
    let is_modal_particle = terms
        .last()
        .is_some_and(|t| matches!(t.as_str(), "吗" | "呢" | "吧" | "啊" | "呀"));
    if !is_modal_particle {
        return 0.0;
    }
    let is_negation = terms
        .first()
        .is_some_and(|t| matches!(t.as_str(), "不" | "没" | "未" | "别" | "莫" | "勿"));
    let has_negated_lexical_predicate = terms.len() >= 3
        && term_pinyin[1..term_pinyin.len() - 1]
            .iter()
            .any(|r| r.split_ascii_whitespace().count() >= 2);
    let has_productive_head = term_pinyin[..term_pinyin.len() - 1]
        .iter()
        .any(|r| r.split_ascii_whitespace().count() >= 2);
    if is_negation && has_negated_lexical_predicate {
        5.0
    } else if has_productive_head {
        2.0
    } else {
        0.0
    }
}

/// Returns `true` when `a` and `b` have the same character length `n > k` and share their first
/// `n - k` characters verbatim (while differing in the last `k` characters).
fn shares_n_minus_k_char_prefix(a: &str, b: &str, k: usize) -> bool {
    if k == 0 || a == b {
        return false;
    }
    let n = a.chars().count();
    if n <= k || b.chars().count() != n {
        return false;
    }
    a.chars().take(n - k).eq(b.chars().take(n - k))
}

/// Returns `true` when `a` and `b` both have at least `k > 0` characters and share their last `k`
/// characters verbatim.
fn shares_last_k_chars(a: &str, b: &str, k: usize) -> bool {
    if k == 0 {
        return false;
    }
    let mut ai = a.chars().rev();
    let mut bi = b.chars().rev();
    for _ in 0..k {
        match (ai.next(), bi.next()) {
            (Some(ca), Some(cb)) if ca == cb => {}
            _ => return false,
        }
    }
    true
}

/// Returns `true` for 2-char auxiliary/adverb + disposal-preposition `把` glue entries
/// (`该把/要把/能把/...`) that cannot close a clause without an object + verb predicate, while
/// leaving noun/classifier `把` compounds (`火把/拖把/扫把/一把/两把`) untouched.
fn is_dangling_aux_ba_tail(term: &str, reading: &str) -> bool {
    term.chars().count() == 2
        && term.ends_with('把')
        && reading.ends_with(" ba")
        && term.chars().next().is_some_and(|c0| {
            matches!(
                c0,
                '该' | '要'
                    | '应'
                    | '能'
                    | '会'
                    | '想'
                    | '别'
                    | '不'
                    | '没'
                    | '就'
                    | '再'
                    | '都'
                    | '才'
                    | '又'
                    | '还'
                    | '只'
                    | '先'
                    | '快'
                    | '硬'
                    | '光'
                    | '也'
                    | '总'
                    | '常'
                    | '已'
            )
        })
}

/// Computes the neural right-boundary closure scale for single-char sentence tails.
/// Only reduces from `1.55` to `1.00` when the LM's `<eos>` closure bonus is ALSO active
/// (`has_char_eos && matches!(closure_mode, Eos | EosOrSep)`), keeping full `1.55` scale in
/// comma/colon `Sep` mode where `lm_eos_closure_bonus` is inactive.
fn decoded_single_tail_closure_scale(
    syllables: usize,
    has_char_eos: bool,
    closure_mode: NeuralClosureMode,
) -> f32 {
    if syllables < 4 {
        DECODED_CLOSURE_SCALE_SINGLE_TAIL_SHORT
    } else if has_char_eos
        && matches!(
            closure_mode,
            NeuralClosureMode::Eos | NeuralClosureMode::EosOrSep
        )
    {
        DECODED_CLOSURE_SCALE_SINGLE_TAIL_WITH_LM_EOS
    } else {
        DECODED_CLOSURE_SCALE_SINGLE_TAIL_NO_LM_EOS
    }
}

/// Shared effective neural weight calculation used by both Stage-2 contextual scoring and Stage-2.5
/// top-candidate arbitration so closure-delta unscaling never drifts from Stage-2.
#[inline]
fn neural_score_scale(neural_weight: f32) -> f32 {
    // Stage 1 combines lexical (~1.0) + n-gram LM (0.70) = ~1.70 log-prob units; baseline Stage 2
    // adds `1.15 * neural_score` (~2.85 total). When a stronger large-tier neural model uses a
    // higher `neural_weight`, normalize Stage-3 pruning gaps and fragmentation margins back to
    // the baseline 1.15 scale so Top-3/Hit recall windows and fragmentation guards stay invariant.
    const BASELINE_STAGE1_UNITS: f32 = 1.70;
    const BASELINE_NEURAL_WEIGHT: f32 = 1.15;
    if neural_weight <= BASELINE_NEURAL_WEIGHT {
        1.0
    } else {
        (BASELINE_STAGE1_UNITS + neural_weight)
            / (BASELINE_STAGE1_UNITS + BASELINE_NEURAL_WEIGHT)
    }
}

fn effective_neural_weight_for_soft_carry(
    base_neural_weight: f32,
    soft_clause: &str,
    soft_weight: f32,
) -> f32 {
    if soft_weight > 0.0 && !soft_clause.is_empty() {
        base_neural_weight * (0.45 + 0.55 * soft_weight.clamp(0.0, 1.0))
    } else {
        base_neural_weight
    }
}

const DECODED_CLOSURE_SCALE_MULTI_TAIL_SHORT: f32 = 0.40;
const DECODED_CLOSURE_SCALE_MULTI_TAIL_LONG: f32 = 0.50;
const DECODED_CLOSURE_SCALE_SINGLE_TAIL_SHORT: f32 = 0.55;
const DECODED_CLOSURE_SCALE_SINGLE_TAIL_NO_LM_EOS: f32 = 1.55;
const DECODED_CLOSURE_SCALE_SINGLE_TAIL_WITH_LM_EOS: f32 = 1.00;
const SINGLE_SYL_CLOSURE_SCALE: f32 = 1.00;
const TAIL_SINGLE_LEX_DAMP: f32 = 0.70;
const LM_EOS_HEALTHY_CEILING: f32 = -1.60;
const LM_EOS_WEIGHT_EOS: f32 = 0.40;
const LM_EOS_WEIGHT_EOS_OR_SEP: f32 = 0.30;
#[cfg(feature = "ort")]
const CLOSURE_SINGLE_HEALTHY_CEILING_LSE: f32 = -1.40;
#[cfg(feature = "ort")]
const CLOSURE_SINGLE_HEALTHY_CEILING_SEP: f32 = -1.75;
#[cfg(feature = "ort")]
const CLOSURE_MULTI_HEALTHY_CEILING_LSE: f32 = -1.85;
#[cfg(feature = "ort")]
const CLOSURE_MULTI_HEALTHY_CEILING_SEP: f32 = -2.10;
#[cfg(feature = "ort")]
const CLOSURE_SINGLE_EOS_FLOOR: f32 = -5.50;
#[cfg(feature = "ort")]
const CLOSURE_SINGLE_EOS_EXTRA_WEIGHT: f32 = 0.45;
#[cfg(feature = "ort")]
const CLOSURE_MULTI_EOS_FLOOR: f32 = -5.50;
#[cfg(feature = "ort")]
const CLOSURE_MULTI_EOS_EXTRA_WEIGHT: f32 = 1.80;
#[cfg(feature = "ort")]
const CLOSURE_EXPLICIT_EOS_FLOOR: f32 = -5.00;
#[cfg(feature = "ort")]
const CLOSURE_EXPLICIT_SINGLE_EOS_EXTRA_WEIGHT: f32 = 0.85;
#[cfg(feature = "ort")]
const CLOSURE_EXPLICIT_MULTI_EOS_EXTRA_WEIGHT: f32 = 1.80;
#[cfg(feature = "ort")]
const CLOSURE_MAX_PENALTY: f32 = -5.00;

/// Computes `(raw_closure_ln, bounded_closure_penalty)` for right-boundary closure.
/// Healthy ceilings are calibrated separately for single-char vs multi-char tails and for each
/// boundary mode (`EosOrSep` / `Eos` / `Sep`), so healthy multi-char nouns (`代码/单测/资源/词组`)
/// pay zero spurious penalty while syntactically unclosable tails (`此/把/该把/...`, `eos <= -5.0`)
/// receive bounded discrimination (`>= CLOSURE_MAX_PENALTY`) across empty, period (`。`), and
/// comma (`，`) boundaries without extreme `-8..-10` fragment outliers overriding strong prefix leads.
#[cfg(feature = "ort")]
fn closure_raw_and_penalty(
    mode: NeuralClosureMode,
    cs: ime_model_ort::NeuralClosureScore,
    apply_eos_extra: bool,
    is_single_tail: bool,
) -> (f32, f32) {
    let eos_extra = |eos: f32, explicit_eos: bool| -> f32 {
        if !apply_eos_extra {
            0.0
        } else if explicit_eos {
            let w = if is_single_tail {
                CLOSURE_EXPLICIT_SINGLE_EOS_EXTRA_WEIGHT
            } else {
                CLOSURE_EXPLICIT_MULTI_EOS_EXTRA_WEIGHT
            };
            w * (eos - CLOSURE_EXPLICIT_EOS_FLOOR).min(0.0)
        } else if is_single_tail {
            CLOSURE_SINGLE_EOS_EXTRA_WEIGHT * (eos - CLOSURE_SINGLE_EOS_FLOOR).min(0.0)
        } else {
            CLOSURE_MULTI_EOS_EXTRA_WEIGHT * (eos - CLOSURE_MULTI_EOS_FLOOR).min(0.0)
        }
    };
    match mode {
        NeuralClosureMode::None => (0.0, 0.0),
        NeuralClosureMode::Eos => {
            // Right before sentence-final punctuation (`。！？`), keep `eos_or_sep` as the
            // boundary-termination anchor (avoiding sparse-`<eos>` bias against valid nouns like
            // `词` where `<sep>` holds 3-4x more mass) while sharpening the `<eos>` floor penalty.
            let raw = cs.eos_or_sep();
            let ceiling = if is_single_tail {
                CLOSURE_SINGLE_HEALTHY_CEILING_LSE
            } else {
                CLOSURE_MULTI_HEALTHY_CEILING_LSE
            };
            let pen = ((raw - ceiling).min(0.0) + eos_extra(cs.eos, true)).max(CLOSURE_MAX_PENALTY);
            (raw, pen)
        }
        NeuralClosureMode::Sep => {
            let raw = cs.sep;
            let ceiling = if is_single_tail {
                CLOSURE_SINGLE_HEALTHY_CEILING_SEP
            } else {
                CLOSURE_MULTI_HEALTHY_CEILING_SEP
            };
            // Before a clause break (`，`), a candidate that fails BOTH `<sep>` and `<eos>`
            // (e.g. `组成此，` or `该把，`) is still syntactically unclosable.
            let extra = if raw <= -2.80 {
                eos_extra(cs.eos, false)
            } else {
                0.0
            };
            let pen = ((raw - ceiling).min(0.0) + extra).max(CLOSURE_MAX_PENALTY);
            (raw, pen)
        }
        NeuralClosureMode::EosOrSep => {
            let raw = cs.eos_or_sep();
            let ceiling = if is_single_tail {
                CLOSURE_SINGLE_HEALTHY_CEILING_LSE
            } else {
                CLOSURE_MULTI_HEALTHY_CEILING_LSE
            };
            let pen = ((raw - ceiling).min(0.0) + eos_extra(cs.eos, false)).max(CLOSURE_MAX_PENALTY);
            (raw, pen)
        }
    }
}

#[cfg(feature = "ort")]
#[allow(dead_code)]
pub(crate) fn run_neural_tree(
    neural_opt: Option<&Mutex<NeuralLanguageModel>>,
    context: &str,
    candidates: &mut [RankedCandidate],
    stage1_order: &[usize],
    top_k: usize,
    edge_budget: usize,
    syllables: usize,
) -> bool {
    run_neural_tree_with_hints(
        neural_opt,
        context,
        candidates,
        stage1_order,
        top_k,
        edge_budget,
        syllables,
        &Stage1Hints::default(),
        NeuralClosureMode::None,
        1.0,
        1.0,
    )
}

#[cfg(feature = "ort")]
#[allow(clippy::too_many_arguments)]
fn run_neural_tree_with_closure(
    neural_opt: Option<&Mutex<NeuralLanguageModel>>,
    context: &str,
    candidates: &mut [RankedCandidate],
    stage1_order: &[usize],
    top_k: usize,
    edge_budget: usize,
    syllables: usize,
    closure_mode: NeuralClosureMode,
    closure_scale: f32,
) -> bool {
    run_neural_tree_with_hints(
        neural_opt,
        context,
        candidates,
        stage1_order,
        top_k,
        edge_budget,
        syllables,
        &Stage1Hints::default(),
        closure_mode,
        closure_scale,
        closure_scale,
    )
}

#[cfg_attr(not(any(feature = "ort", test)), allow(dead_code))]
fn allows_long_root_trie_fork(
    cand: &RankedCandidate,
    seen_first_chars: &HashSet<char>,
    s1_top: f32,
    rank0_chimera_penalized: bool,
) -> bool {
    if cand
        .candidate
        .term
        .chars()
        .next()
        .is_some_and(|ch| seen_first_chars.contains(&ch))
    {
        return true;
    }
    let first_term = cand
        .candidate
        .terms
        .first()
        .map_or("", String::as_str);
    let is_structural_head = first_term.chars().count() == 1
        || first_term.ends_with('在')
        || first_term.ends_with('再')
        || first_term.starts_with(['拿', '那', '哪'])
        || rank0_chimera_penalized;
    is_structural_head && (s1_top - cand.stage1_score) <= 7.0
}

#[cfg(feature = "ort")]
struct NeuralTreeSelectionPlan {
    eval_order: Vec<usize>,
    base_set: HashSet<usize>,
    base_chosen_len: usize,
}

#[cfg(feature = "ort")]
fn plan_neural_tree_candidates(
    context: &str,
    candidates: &[RankedCandidate],
    stage1_order: &[usize],
    top_k: usize,
    _syllables: usize,
    hints: &Stage1Hints,
) -> Option<NeuralTreeSelectionPlan> {
    if candidates.len() < 2 {
        return None;
    }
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
    let r0_single_tail_term = chosen.first().and_then(|&idx| {
        let r0 = &candidates[idx];
        (r0.primary_rank == Some(0)
            && r0.candidate.terms.len() >= 2
            && r0.candidate.terms.last().is_some_and(|t| t.chars().count() == 1))
        .then_some(r0.candidate.term.as_str())
    });
    for &i in stage1_order {
        if chosen.len() >= effective_top_k {
            break;
        }
        if !chosen.contains(&i) {
            let n = candidates[i].candidate.term.chars().count();
            if n > 0 && n <= MAX_NEURAL_CANDIDATE_CHARACTERS {
                // Keep `n-1`-prefix tail siblings out of the general `effective_top_k` seats so
                // final-slot substitutions NEVER crowd out genuinely different-prefix competitors
                // (`少写了一个字` vs `烧写了一个*`); up to 4 low-cost 1-node tail siblings receive
                // dedicated extra seats right after `chosen[0]` below.
                if let Some(r0_term) = r0_single_tail_term
                    && candidates[i].candidate.pinyin == r0_py
                    && shares_n_minus_k_char_prefix(&candidates[i].candidate.term, r0_term, 1)
                {
                    continue;
                }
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
    // Reserve up to 4 low-cost 1-node neural tree seats for tail-char siblings sharing rank0's
    // exact `n - 1` character prefix when rank0 ends in a single-character term (especially vital
    // on `syllables >= 7` long sentences where `词/字/句/事` would otherwise be crowded out).
    // Reserving `tail_sibs` and capping `chosen` to `max_chosen` BEFORE the priority / diversity /
    // lexical-clean swaps guarantees those tail-slot swaps are NEVER truncated away when `top_k`
    // plus `alt_readings` fills `chosen` close to `MAX_NEURAL_CANDIDATES`.
    const MAX_RESERVED_TAIL_SIBS: usize = 4;
    let mut tail_sibs = Vec::<usize>::with_capacity(MAX_RESERVED_TAIL_SIBS);
    if let Some(r0_term) = r0_single_tail_term {
        let max_tail_sibs = MAX_RESERVED_TAIL_SIBS.min(MAX_NEURAL_CANDIDATES.saturating_sub(1));
        for &i in stage1_order {
            if tail_sibs.len() >= max_tail_sibs {
                break;
            }
            if chosen.contains(&i) || tail_sibs.contains(&i) {
                continue;
            }
            let cand = &candidates[i];
            let n = cand.candidate.term.chars().count();
            if n > 0
                && n <= MAX_NEURAL_CANDIDATE_CHARACTERS
                && cand.candidate.pinyin == r0_py
                && !cand.unknown_chars
                && !cand.chimera_penalized
                && (s1_top - cand.stage1_score) <= 14.0
                && shares_n_minus_k_char_prefix(&cand.candidate.term, r0_term, 1)
            {
                tail_sibs.push(i);
            }
        }
        // Fallback when ALL competitors in `stage1_order` were skipped `n - 1`-prefix siblings
        // (`chosen.len() == 1`) and none met the strict clean/14-nat filter above: still evaluate
        // up to `max_tail_sibs` non-unknown siblings so neural & closure scoring are not skipped.
        if chosen.len() + tail_sibs.len() < 2 {
            for &i in stage1_order {
                if tail_sibs.len() >= max_tail_sibs {
                    break;
                }
                if chosen.contains(&i) || tail_sibs.contains(&i) {
                    continue;
                }
                let cand = &candidates[i];
                let n = cand.candidate.term.chars().count();
                if n > 0
                    && n <= MAX_NEURAL_CANDIDATE_CHARACTERS
                    && cand.candidate.pinyin == r0_py
                    && !cand.unknown_chars
                    && shares_n_minus_k_char_prefix(&cand.candidate.term, r0_term, 1)
                {
                    tail_sibs.push(i);
                }
            }
        }
    }
    let max_chosen = MAX_NEURAL_CANDIDATES.saturating_sub(tail_sibs.len()).max(1);
    if chosen.len() > max_chosen {
        chosen.truncate(max_chosen);
    }
    let long_input = _syllables >= 7;
    let with_diversity_cap = if long_input {
        effective_top_k.min(max_chosen)
    } else {
        (effective_top_k + 2).min(max_chosen)
    };
    let mut long_input_swapped = false;
    let rank0_chimera_penalized = chosen.first().is_some_and(|&idx| {
        candidates[idx].primary_rank == Some(0) && candidates[idx].chimera_penalized
    });
    let prio_opt = stage1_order
        .iter()
        .copied()
        .filter(|&i| {
            let cand = &candidates[i];
            let n = cand.candidate.term.chars().count();
            !chosen.contains(&i)
                && !tail_sibs.contains(&i)
                && n > 0
                && n <= MAX_NEURAL_CANDIDATE_CHARACTERS
                && cand.candidate.pinyin == r0_py
                && !cand.unknown_chars
                && !cand.chimera_penalized
                && hints.priority_neural_terms.contains(&cand.candidate.term)
        })
        .max_by(|&a, &b| {
            candidates[a]
                .covered_syllables
                .cmp(&candidates[b].covered_syllables)
                .then_with(|| {
                    candidates[a]
                        .stage1_score
                        .total_cmp(&candidates[b].stage1_score)
                })
        })
        .or_else(|| {
            // Multi-reading pools (e.g. T9 competing syllable paths) can place priority-recalled
            // candidates on an alternative equal-length reading outside `r0_py`.
            stage1_order
                .iter()
                .copied()
                .filter(|&i| {
                    let cand = &candidates[i];
                    let n = cand.candidate.term.chars().count();
                    !chosen.contains(&i)
                        && !tail_sibs.contains(&i)
                        && n > 0
                        && n <= MAX_NEURAL_CANDIDATE_CHARACTERS
                        && cand.candidate.pinyin.split_ascii_whitespace().count() <= _syllables
                        && !cand.unknown_chars
                        && !cand.chimera_penalized
                        && hints.priority_neural_terms.contains(&cand.candidate.term)
                })
                .max_by(|&a, &b| {
                    candidates[a]
                        .covered_syllables
                        .cmp(&candidates[b].covered_syllables)
                        .then_with(|| {
                            candidates[a]
                                .stage1_score
                                .total_cmp(&candidates[b].stage1_score)
                        })
                })
        })
        .or_else(|| {
            if !rank0_chimera_penalized {
                return None;
            }
            stage1_order.iter().copied().find(|&i| {
                let cand = &candidates[i];
                let n = cand.candidate.term.chars().count();
                !chosen.contains(&i)
                    && !tail_sibs.contains(&i)
                    && n > 0
                    && n <= MAX_NEURAL_CANDIDATE_CHARACTERS
                    && cand.candidate.pinyin == r0_py
                    && !cand.unknown_chars
                    && !cand.chimera_penalized
            })
        })
        .or_else(|| {
            stage1_order.iter().copied().find(|&i| {
                let cand = &candidates[i];
                let n = cand.candidate.term.chars().count();
                !chosen.contains(&i)
                    && !tail_sibs.contains(&i)
                    && n > 0
                    && n <= MAX_NEURAL_CANDIDATE_CHARACTERS
                    && cand.candidate.pinyin == r0_py
                    && !cand.unknown_chars
                    && hints.priority_neural_terms.contains(&cand.candidate.term)
            })
        });
    if let Some(prio_idx) = prio_opt {
        if long_input && chosen.len() >= 5 {
            let last_slot = chosen.len() - 1;
            chosen[last_slot] = prio_idx;
            long_input_swapped = true;
        } else if chosen.len() < with_diversity_cap {
            chosen.push(prio_idx);
        } else if chosen.len() >= 5 && candidates[prio_idx].candidate.pinyin != r0_py {
            // Multi-reading T9 fallback: when competing readings already filled `chosen`, still
            // admit a cross-reading priority-recalled candidate without altering single-reading 26-key.
            let last_slot = chosen.len() - 1;
            chosen[last_slot] = prio_idx;
        }
    }
    let mut seen_first_chars = HashSet::<char>::new();
    let mut seen_first_terms = HashSet::<&str>::new();
    let mut seen_multi_terms = HashSet::<&str>::new();
    for &c_idx in &chosen {
        if let Some(ch) = candidates[c_idx].candidate.term.chars().next() {
            seen_first_chars.insert(ch);
        }
        if let Some(first) = candidates[c_idx].candidate.terms.first() {
            seen_first_terms.insert(first.as_str());
        }
        for t in &candidates[c_idx].candidate.terms {
            if t.chars().count() >= 2 {
                seen_multi_terms.insert(t.as_str());
            }
        }
    }
    let max_diversity = if long_input { 1 } else { 2 };
    let mut diversity_added = 0_usize;
    for &i in stage1_order {
        if long_input {
            if long_input_swapped || diversity_added >= 1 || chosen.len() < 5 {
                break;
            }
        } else if diversity_added >= max_diversity || chosen.len() >= with_diversity_cap {
            break;
        }
        if chosen.contains(&i) || tail_sibs.contains(&i) {
            continue;
        }
        let cand = &candidates[i];
        let n = cand.candidate.term.chars().count();
        if n == 0 || n > MAX_NEURAL_CANDIDATE_CHARACTERS || cand.candidate.pinyin != r0_py {
            continue;
        }
        if long_input
            && !allows_long_root_trie_fork(
                cand,
                &seen_first_chars,
                s1_top,
                rank0_chimera_penalized,
            )
        {
            continue;
        }
        let has_novel_word = cand
            .candidate
            .terms
            .first()
            .is_some_and(|first| !seen_first_terms.contains(first.as_str()))
            || cand
                .candidate
                .terms
                .iter()
                .any(|t| t.chars().count() >= 2 && !seen_multi_terms.contains(t.as_str()));
        let is_high_cov_novel = cand.covered_syllables + 1 >= _syllables
            && cand.candidate.terms.len() >= 2
            && (s1_top - cand.stage1_score) <= 10.5
            && !cand.unknown_chars
            && !cand.chimera_penalized
            && has_novel_word;
        let is_na_twin = _syllables >= 3
            && cand.candidate.terms.len() >= 2
            && cand.covered_syllables * 3 >= _syllables * 2
            && cand
                .candidate
                .terms
                .iter()
                .any(|t| t.starts_with('哪') || t.starts_with('那'));
        if is_high_cov_novel || is_na_twin {
            if long_input {
                let last_slot = chosen.len() - 1;
                chosen[last_slot] = i;
                long_input_swapped = true;
            } else {
                chosen.push(i);
            }
            if let Some(ch) = cand.candidate.term.chars().next() {
                seen_first_chars.insert(ch);
            }
            if let Some(first) = cand.candidate.terms.first() {
                seen_first_terms.insert(first.as_str());
            }
            for t in &cand.candidate.terms {
                if t.chars().count() >= 2 {
                    seen_multi_terms.insert(t.as_str());
                }
            }
            diversity_added += 1;
        }
    }
    // Zero-overhead in-place slot swap on `long_input` (7+ syllables): guarantee that the
    // lexically strongest clean high-coverage path (e.g. `你改完一起提测就行` / `你写完一起提测就行`
    // crowded out of Stage-1 top-8 by cross-boundary char-LM chimeras) gets evaluated by the
    // neural tree without adding extra ONNX tree nodes.
    if long_input && chosen.len() >= 5 {
        let r0_cov = chosen
            .first()
            .map_or(0, |&idx| candidates[idx].covered_syllables);
        let replace_slot = if long_input_swapped && chosen.len() >= 6 {
            chosen.len() - 2
        } else {
            chosen.len() - 1
        };
        if let Some(best_lex_clean) = (0..candidates.len())
            .filter(|&i| {
                let c = &candidates[i];
                let n = c.candidate.term.chars().count();
                !chosen.contains(&i)
                    && !tail_sibs.contains(&i)
                    && c.candidate.pinyin == r0_py
                    && n > 0
                    && n <= MAX_NEURAL_CANDIDATE_CHARACTERS
                    && !c.unknown_chars
                    && !c.chimera_penalized
                    && c.covered_syllables >= r0_cov
                    && (s1_top - c.stage1_score) <= 10.5
            })
            .max_by(|&a, &b| {
                candidates[a]
                    .covered_syllables
                    .cmp(&candidates[b].covered_syllables)
                    .then_with(|| {
                        candidates[a]
                            .lexical_score
                            .total_cmp(&candidates[b].lexical_score)
                    })
                    .then_with(|| {
                        candidates[a]
                            .stage1_score
                            .total_cmp(&candidates[b].stage1_score)
                    })
            })
        {
            let tail_idx = chosen[replace_slot];
            let clearly_stronger = candidates[best_lex_clean].covered_syllables
                > candidates[tail_idx].covered_syllables
                || candidates[best_lex_clean].lexical_score > candidates[tail_idx].lexical_score + 0.8;
            if clearly_stronger {
                chosen[replace_slot] = best_lex_clean;
            }
        }
    }
    // Zero-overhead in-place slot swap: ensure a top fluency-guided path or `拿` competitor gets
    // evaluated by the neural tree WITHOUT expanding `chosen.len()` (0 extra ONNX tree nodes).
    // Skipped on `long_input` (7+ syllables) to strictly avoid full-pool scan & keep P95 tight.
    if !long_input && chosen.len() >= 5 && _syllables >= 4 {
        let protected_prefix = 4.min(chosen.len());
        let mut replace_slot = chosen.len() - 1;
        // 1. Fluency-guided candidate (high MKN char_lp) that was crowded out of Stage-1 top-K
        if let Some(best_fluent) = (0..candidates.len())
            .filter(|&i| {
                let c = &candidates[i];
                let n = c.candidate.term.chars().count();
                !chosen.contains(&i)
                    && !tail_sibs.contains(&i)
                    && c.candidate.pinyin == r0_py
                    && n > 0
                    && n <= MAX_NEURAL_CANDIDATE_CHARACTERS
                    && !c.unknown_chars
                    && !c.chimera_penalized
                    && c.covered_syllables * 2 >= _syllables
                    && (s1_top - c.stage1_score) <= 14.0
            })
            .max_by(|&a, &b| {
                candidates[a]
                    .char_lp
                    .total_cmp(&candidates[b].char_lp)
                    .then_with(|| {
                        candidates[a]
                            .stage1_score
                            .total_cmp(&candidates[b].stage1_score)
                    })
            })
        {
            let tail_idx = chosen[replace_slot];
            if candidates[best_fluent].char_lp > candidates[tail_idx].char_lp + 1.0 {
                chosen[replace_slot] = best_fluent;
                if replace_slot > protected_prefix {
                    replace_slot -= 1;
                }
            }
        }
        // 2. Instrumental `拿` competitor swap when reading contains `na`
        if replace_slot >= protected_prefix
            && r0_py.split_ascii_whitespace().any(|s| s == "na")
            && let Some(&best_na) = stage1_order.iter().find(|&&i| {
                let c = &candidates[i];
                let n = c.candidate.term.chars().count();
                !chosen.contains(&i)
                    && !tail_sibs.contains(&i)
                    && c.candidate.pinyin == r0_py
                    && n > 0
                    && n <= MAX_NEURAL_CANDIDATE_CHARACTERS
                    && !c.unknown_chars
                    && !c.chimera_penalized
                    && (c.covered_syllables + 2) * 3 >= _syllables * 2
                    && (s1_top - c.stage1_score) <= 10.0
                    && c.candidate
                        .terms
                        .iter()
                        .zip(&c.candidate.term_pinyin)
                        .enumerate()
                        .any(|(idx, (t, r))| {
                            t == "拿"
                                && r == "na"
                                && c.candidate.terms.get(idx + 1).is_none_or(|next_t| {
                                    !is_personal_pronoun_term(next_t)
                                        || has_na_disposal_pivot(&c.candidate.terms, idx, false)
                                })
                        })
            })
        {
            chosen[replace_slot] = best_na;
        }
    }
    if chosen.is_empty() {
        return None;
    }
    let base_chosen_len = base_chosen_len.min(chosen.len());
    let base_set: HashSet<usize> = chosen[..base_chosen_len].iter().copied().collect();

    let mut eval_order = Vec::<usize>::with_capacity(chosen.len() + tail_sibs.len());
    eval_order.push(chosen[0]);
    eval_order.extend_from_slice(&tail_sibs);
    eval_order.extend_from_slice(&chosen[1..]);
    if eval_order.len() < 2 {
        return None;
    }
    Some(NeuralTreeSelectionPlan {
        eval_order,
        base_set,
        base_chosen_len,
    })
}

/// Computes the neural fallback floor for unscored candidates.
/// Uses the minimum over accepted `base_set` scores only when at least 2 base candidates exist and
/// were accepted; otherwise falls back to the minimum across all `accepted` scores so unscored
/// candidates never inherit `scores[chosen[0]]` above scored `tail_sibs`.
#[cfg(feature = "ort")]
fn compute_neural_floor(
    accepted: &[usize],
    scores: &[f32],
    base_set: &HashSet<usize>,
    base_chosen_len: usize,
) -> f32 {
    let mut base_accepted = 0_usize;
    let mut base_floor = f32::INFINITY;
    for (&idx, &s) in accepted.iter().zip(scores) {
        if base_set.contains(&idx) {
            base_accepted += 1;
            base_floor = base_floor.min(s);
        }
    }
    if base_chosen_len >= 2 && base_accepted >= 2 && base_floor.is_finite() {
        base_floor
    } else {
        scores.iter().copied().fold(f32::INFINITY, f32::min)
    }
}

#[cfg(feature = "ort")]
#[allow(clippy::too_many_arguments)]
fn run_neural_tree_with_hints(
    neural_opt: Option<&Mutex<NeuralLanguageModel>>,
    context: &str,
    candidates: &mut [RankedCandidate],
    stage1_order: &[usize],
    top_k: usize,
    edge_budget: usize,
    _syllables: usize,
    hints: &Stage1Hints,
    closure_mode: NeuralClosureMode,
    multi_tail_closure_scale: f32,
    single_tail_closure_scale: f32,
) -> bool {
    let Some(neural_mutex) = neural_opt else {
        return false;
    };
    let Some(plan) = plan_neural_tree_candidates(
        context,
        candidates,
        stage1_order,
        top_k,
        _syllables,
        hints,
    ) else {
        return false;
    };

    let mut nodes = HashSet::<&str>::new();
    let mut accepted = Vec::<usize>::with_capacity(plan.eval_order.len());
    for (pos, &idx) in plan.eval_order.iter().enumerate() {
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
    let mut scores = Vec::<f32>::with_capacity(accepted.len());
    let mut closures = Vec::<Option<(f32, f32, f32)>>::with_capacity(accepted.len());
    if closure_mode == NeuralClosureMode::None
        || (multi_tail_closure_scale <= 0.0 && single_tail_closure_scale <= 0.0)
    {
        let Ok(raw_scores) = guard.score(context, &strs, 48) else {
            return false;
        };
        if raw_scores.len() != accepted.len() || raw_scores.iter().any(|s| !s.is_finite()) {
            return false;
        }
        scores.extend(raw_scores);
        closures.resize(accepted.len(), None);
    } else {
        let Ok(raw_closed) = guard.score_with_closure(context, &strs, 48) else {
            return false;
        };
        if raw_closed.len() != accepted.len() {
            return false;
        }
        let ctx_han_len = context.chars().filter(|&c| han(c)).count();
        let apply_eos_extra = _syllables >= 4 || (_syllables == 2 && ctx_han_len + _syllables >= 4);
        for (&idx, cs) in accepted.iter().zip(raw_closed) {
            let cand_ref = &candidates[idx].candidate;
            let is_two_syl_plus_xia_tail = cand_ref.terms.len() >= 2
                && cand_ref.terms.len() == cand_ref.term_pinyin.len()
                && cand_ref.terms.last().is_some_and(|t| t == "下")
                && cand_ref.term_pinyin.last().is_some_and(|r| r == "xia")
                && cand_ref.terms[cand_ref.terms.len() - 2].chars().count() == 2
                && cand_ref.term_pinyin[cand_ref.term_pinyin.len() - 2]
                    .split_ascii_whitespace()
                    .count()
                    == 2
                && !(cand_ref.terms[cand_ref.terms.len() - 2].ends_with('以')
                    && cand_ref.term_pinyin[cand_ref.term_pinyin.len() - 2].ends_with(" yi"));
            let is_single_tail = !is_two_syl_plus_xia_tail
                && cand_ref.terms.len() >= 2
                && cand_ref.terms.last().is_some_and(|t| t.chars().count() == 1);
            let (raw_closure, pen) =
                closure_raw_and_penalty(closure_mode, cs, apply_eos_extra, is_single_tail);
            if !cs.prefix.is_finite()
                || !raw_closure.is_finite()
                || !cs.eos.is_finite()
                || !pen.is_finite()
            {
                return false;
            }
            let scale = if is_single_tail {
                single_tail_closure_scale
            } else {
                multi_tail_closure_scale
            };
            let bonus = scale * pen;
            scores.push(cs.prefix + bonus);
            closures.push(Some((raw_closure, cs.eos, bonus)));
        }
    }
    let floor = compute_neural_floor(&accepted, &scores, &plan.base_set, plan.base_chosen_len);
    if !floor.is_finite() {
        return false;
    }
    for rc in candidates.iter_mut() {
        rc.neural_score = floor;
        rc.neural_evaluated = false;
        rc.neural_closure = None;
        rc.neural_eos = None;
        rc.neural_closure_bonus = 0.0;
    }
    for ((&idx, val), cl) in accepted.iter().zip(scores).zip(closures) {
        candidates[idx].neural_score = val;
        candidates[idx].neural_evaluated = true;
        if let Some((raw_closure, raw_eos, bonus)) = cl {
            candidates[idx].neural_closure = Some(raw_closure);
            candidates[idx].neural_eos = Some(raw_eos);
            candidates[idx].neural_closure_bonus = bonus;
        }
    }
    true
}

#[cfg(not(feature = "ort"))]
#[allow(dead_code)]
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

#[cfg(not(feature = "ort"))]
#[allow(clippy::too_many_arguments)]
fn run_neural_tree_with_closure(
    _neural_opt: Option<&Mutex<NeuralLanguageModel>>,
    _context: &str,
    _candidates: &mut [RankedCandidate],
    _stage1_order: &[usize],
    _top_k: usize,
    _edge_budget: usize,
    _syllables: usize,
    _closure_mode: NeuralClosureMode,
    _closure_scale: f32,
) -> bool {
    false
}

#[cfg(not(feature = "ort"))]
#[allow(clippy::too_many_arguments)]
fn run_neural_tree_with_hints(
    _neural_opt: Option<&Mutex<NeuralLanguageModel>>,
    _context: &str,
    _candidates: &mut [RankedCandidate],
    _stage1_order: &[usize],
    _top_k: usize,
    _edge_budget: usize,
    _syllables: usize,
    _hints: &Stage1Hints,
    _closure_mode: NeuralClosureMode,
    _multi_tail_closure_scale: f32,
    _single_tail_closure_scale: f32,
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
            neural_evaluated: false,
            neural_closure: None,
            neural_eos: None,
            neural_closure_bonus: 0.0,
            user_score: user_boost,
            subword_user_score: 0.0,
            final_score: stage1,
            is_personal: req.personal_term_ids.contains(&cand.stable_id),
            has_whole_entry: whole_entry(cand),
            chimera_penalized: false,
            spoken_total_bonus: 0.0,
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
        run_neural_tree_with_closure(
            req.neural,
            combined_ctx,
            &mut scored,
            &stage1_order,
            req.weights.neural_top_k,
            req.weights.neural_edge_budget,
            1,
            neural_closure_mode(req.document_right_context),
            SINGLE_SYL_CLOSURE_SCALE,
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

fn trailing_han_tail_slice(text: &str, max_chars: usize) -> &str {
    let trimmed = text.trim_end_matches(['，', ',', '、', ' ', '\u{3000}']);
    let mut start = trimmed.len();
    for (taken, (idx, ch)) in trimmed.char_indices().rev().enumerate() {
        if !han(ch) || taken >= max_chars {
            break;
        }
        start = idx;
    }
    &trimmed[start..]
}

fn trusted_two_syl_top_weight_cached(
    lexicon: &Lexicon,
    pair_reading: &str,
    min_weight: f32,
    cache: &mut HashMap<String, Option<f32>>,
) -> io::Result<Option<f32>> {
    if let Some(&cached) = cache.get(pair_reading) {
        return Ok(cached.filter(|&w| w >= min_weight));
    }
    let top_opt = match lexicon.peek_top_weight(pair_reading)? {
        None => None,
        Some((top_w, true)) if top_w >= 400.0 => Some(top_w),
        Some((top_w, false)) if top_w >= 400.0 => lexicon
            .query_dictionary_key(pair_reading, 4)?
            .into_iter()
            .find(|e| {
                e.source_role.is_trusted() && e.weight >= 400.0 && e.term.chars().count() == 2
            })
            .map(|e| e.weight),
        _ => None,
    };
    cache.insert(pair_reading.to_owned(), top_opt);
    Ok(top_opt.filter(|&w| w >= min_weight))
}

fn has_trusted_erhua_pair_cached(
    lexicon: &Lexicon,
    prev_syl: &str,
    prev_ch: char,
    cache: &mut HashMap<(String, char), bool>,
) -> io::Result<bool> {
    if prev_ch == '子' {
        return Ok(false);
    }
    let key = (prev_syl.to_owned(), prev_ch);
    if let Some(&cached) = cache.get(&key) {
        return Ok(cached);
    }
    let er_key = format!("{prev_syl} er");
    let found = if lexicon.peek_top_weight(&er_key)?.is_some() {
        let er_term = format!("{prev_ch}儿");
        lexicon
            .query_dictionary_key(&er_key, 8)?
            .iter()
            .any(|e| e.source_role.is_trusted() && e.term == er_term)
    } else {
        false
    };
    cache.insert(key, found);
    Ok(found)
}

fn is_high_weight_non_erhua_er_compound(
    lexicon: &Lexicon,
    next_syl: &str,
    cache: &mut HashMap<String, bool>,
) -> io::Result<bool> {
    if let Some(&cached) = cache.get(next_syl) {
        return Ok(cached);
    }
    let key = format!("er {next_syl}");
    let is_compound = match lexicon.peek_top_weight(&key)? {
        Some((w, _)) if w >= 15_000.0 => lexicon
            .query_dictionary_key(&key, 4)?
            .iter()
            .any(|e| {
                e.source_role.is_trusted()
                    && e.weight >= 15_000.0
                    && e.term.chars().count() == 2
                    && e.term.chars().next().is_some_and(|c| matches!(c, '而' | '二'))
            }),
        _ => false,
    };
    cache.insert(next_syl.to_owned(), is_compound);
    Ok(is_compound)
}

const SPOKEN_LIGHT_VERBS_AND_PREPS: &str =
    "拿把被给替跟往冲向朝让叫使帮找带搞弄整搁骑赖怪怨嫌怕欠趁顺照按凭赶";

fn is_sentence_final_blocked_prep(ch: char) -> bool {
    matches!(
        ch,
        '把' | '被' | '替' | '跟' | '往' | '冲' | '向' | '朝' | '趁' | '顺' | '照' | '按' | '凭'
    )
}

fn is_dangling_prep_pronoun_word(term: &str, reading: &str) -> bool {
    if term.chars().count() != 2 || reading.split_ascii_whitespace().count() != 2 {
        return false;
    }
    let mut chars = term.chars();
    let (Some(c0), Some(c1), None) = (chars.next(), chars.next(), chars.next()) else {
        return false;
    };
    (matches!(c0, '把' | '被' | '替' | '冲') || is_clause_final_modal_clitic(c0))
        && matches!(c1, '我' | '你' | '他' | '她' | '它' | '咱')
}

fn is_demonstrative_pronoun_glue_word(term: &str) -> bool {
    let mut chars = term.chars();
    matches!(
        (chars.next(), chars.next(), chars.next()),
        (
            Some('那' | '哪'),
            Some('我' | '你' | '他' | '她' | '它' | '咱' | '谁'),
            None
        )
    )
}

fn is_function_glue_long_term(term: &str) -> bool {
    let mut chars = term.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if matches!(first, '拿' | '那' | '哪' | '这') {
        let rest = &term[first.len_utf8()..];
        if starts_with_demonstrative_classifier(rest) {
            return true;
        }
    }
    if matches!(first, '那' | '哪' | '把' | '被' | '替' | '冲')
        && chars
            .next()
            .is_some_and(|c1| matches!(c1, '我' | '你' | '他' | '她' | '它' | '咱'))
    {
        return true;
    }
    // Only treat trailing clause-final modal clitics as function-glue long terms, excluding `'呵'`
    // and ABB reduplicated adjective tails (`笑呵呵`, `乐呵呵`, `笑哈哈`) as well as mid-word
    // lexical morphemes (`细心呵护`, `摇旗呐喊`, `啦啦队`).
    let mut rev = term.chars().rev();
    let Some(last) = rev.next() else {
        return false;
    };
    if last == '呵' || !is_clause_final_modal_clitic(last) {
        return false;
    }
    if rev.next() == Some(last) {
        return false;
    }
    true
}

#[inline]
fn is_personal_pronoun_term(term: &str) -> bool {
    matches!(term, "我" | "你" | "您" | "他" | "她" | "它" | "咱" | "谁")
}

fn trusted_ba_headed_two_syl_top_weight_cached(
    lexicon: &Lexicon,
    pair_reading: &str,
    min_weight: f32,
    cache: &mut HashMap<String, Option<f32>>,
) -> io::Result<Option<f32>> {
    if let Some(&cached) = cache.get(pair_reading) {
        return Ok(cached.filter(|&w| w >= min_weight));
    }
    let top_opt = match lexicon.peek_top_weight(pair_reading)? {
        Some((top_w, _)) if top_w >= 9_500.0 => lexicon
            .query_dictionary_key(pair_reading, 8)?
            .into_iter()
            .filter(|e| {
                e.source_role.is_trusted()
                    && e.weight >= 9_500.0
                    && e.term.chars().count() == 2
                    && e.term.starts_with('把')
                    && e.term.chars().all(han)
                    && !is_dangling_prep_pronoun_word(&e.term, pair_reading)
                    && !matches!(e.term.as_str(), "把门" | "把书" | "把家" | "把头")
            })
            .map(|e| e.weight)
            .fold(None, |acc: Option<f32>, w| Some(acc.map_or(w, |old| old.max(w)))),
        _ => None,
    };
    cache.insert(pair_reading.to_owned(), top_opt);
    Ok(top_opt.filter(|&w| w >= min_weight))
}

fn non_dangling_two_syl_top_weight_cached(
    lexicon: &Lexicon,
    pair_reading: &str,
    min_weight: f32,
    cache: &mut HashMap<String, Option<f32>>,
) -> io::Result<Option<f32>> {
    if let Some(&cached) = cache.get(pair_reading) {
        return Ok(cached.filter(|&w| w >= min_weight));
    }
    let top_opt = match lexicon.peek_top_weight(pair_reading)? {
        Some((top_w, _)) if top_w >= 2_500.0 => lexicon
            .query_dictionary_key(pair_reading, 6)?
            .into_iter()
            .filter(|e| {
                e.source_role.is_trusted()
                    && e.weight >= 2_500.0
                    && e.term.chars().count() == 2
                    && e.term.chars().all(han)
                    && !is_dangling_prep_pronoun_word(&e.term, pair_reading)
            })
            .map(|e| e.weight)
            .fold(None, |acc: Option<f32>, w| Some(acc.map_or(w, |old| old.max(w)))),
        _ => None,
    };
    cache.insert(pair_reading.to_owned(), top_opt);
    Ok(top_opt.filter(|&w| w >= min_weight))
}

#[inline]
fn is_locative_shang_head(ch: char) -> bool {
    matches!(
        ch,
        '脸' | '身'
            | '手'
            | '头'
            | '脚'
            | '街'
            | '网'
            | '桌'
            | '床'
            | '墙'
            | '地'
            | '天'
            | '山'
            | '路'
            | '心'
            | '嘴'
            | '眼'
            | '肩'
            | '背'
            | '楼'
            | '水'
    )
}

#[inline]
fn is_clause_end_or_particle_after_shang(ch: char) -> bool {
    matches!(
        ch,
        '了' | '啊'
            | '呀'
            | '呢'
            | '吗'
            | '吧'
            | '嘛'
            | '啦'
            | '就'
            | '还'
            | '都'
            | '也'
            | '可'
            | '但'
            | '只'
    )
}

#[inline]
fn is_clause_conjunction_or_adverb(term: &str) -> bool {
    matches!(
        term,
        "同时" | "但是"
            | "而且"
            | "所以"
            | "因此"
            | "如果"
            | "虽然"
            | "不过"
            | "然后"
            | "并且"
            | "或者"
            | "甚至"
            | "反而"
            | "否则"
            | "于是"
            | "从而"
            | "进而"
            | "既然"
            | "无论"
            | "不管"
            | "尽管"
            | "哪怕"
            | "即使"
            | "假如"
    )
}

fn attested_verb_shang_max_weight_cached(
    lexicon: &Lexicon,
    mid_syl: &str,
    cache: &mut HashMap<String, f32>,
) -> io::Result<f32> {
    if let Some(&w) = cache.get(mid_syl) {
        return Ok(w);
    }
    let key2 = format!("{mid_syl} shang");
    let mut best = 0.0_f32;
    if lexicon.peek_top_weight(&key2)?.is_some() {
        for e in lexicon.query_dictionary_key(&key2, 8)? {
            let mut cs = e.term.chars();
            if let (Some(c0), Some('上'), None) = (cs.next(), cs.next(), cs.next())
                && e.source_role.is_trusted()
                && !is_locative_shang_head(c0)
                && e.weight > best
            {
                best = e.weight;
            }
        }
    }
    let key3 = format!("mei {mid_syl} shang");
    if best < 5_000.0 && lexicon.peek_top_weight(&key3)?.is_some() {
        for e in lexicon.query_dictionary_key(&key3, 4)? {
            let mut cs = e.term.chars();
            if let (Some('没'), Some(c1), Some('上'), None) =
                (cs.next(), cs.next(), cs.next(), cs.next())
                && !is_locative_shang_head(c1)
                && e.weight >= 1_500.0
            {
                best = best.max(e.weight * 4.0);
            }
        }
    }
    cache.insert(mid_syl.to_owned(), best);
    Ok(best)
}

/// Shared grammatical guard (`ime-engine` + `ime-engine::t9`) against ungrammatical negation +
/// locative-`N上` (`没<名>上$`) and unattested `没X|上$` (`没差上$`) chimeras when
/// the same reading supports an attested resultative `V上` (`连上/插上/接上/装上/赶上/跟上`).
/// Never triggers on post-posed negation (`桌上没`) or verb-headed compounds (`没登上台/没赶上学`).
pub(crate) fn negation_locative_shang_penalty(
    lexicon: &Lexicon,
    cand: &Candidate,
    vshang_cache: &mut HashMap<String, f32>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
) -> io::Result<(f32, bool)> {
    if !cand.term.contains('没') || !cand.term.contains('上') {
        return Ok((0.0, false));
    }
    let chars: Vec<char> = cand.term.chars().collect();
    let syls: Vec<&str> = cand.pinyin.split_ascii_whitespace().collect();
    if chars.len() < 3 || chars.len() != syls.len() {
        return Ok((0.0, false));
    }
    let mut penalty = 0.0_f32;
    let mut marks_chimera = false;
    for k in 0..=(chars.len() - 3) {
        if chars[k] != '没'
            || syls[k] != "mei"
            || chars[k + 2] != '上'
            || syls[k + 2] != "shang"
        {
            continue;
        }
        // Only apply when `上` closes the clause or is followed by a clause particle — never
        // block verb-headed phrases like `没登上台` / `没走上去` / `没赶上学`.
        let tail_ok = k + 3 == chars.len()
            || is_clause_end_or_particle_after_shang(chars[k + 3]);
        if !tail_ok {
            continue;
        }
        let mid_ch = chars[k + 1];
        let mid_syl = syls[k + 1];
        let vshang_w = attested_verb_shang_max_weight_cached(lexicon, mid_syl, vshang_cache)?;
        if vshang_w < 5_000.0 {
            continue;
        }
        if is_locative_shang_head(mid_ch) {
            penalty += 13.5;
            marks_chimera = true;
        } else if vshang_w >= 15_000.0 {
            let pair_term = format!("{mid_ch}上");
            let pair_py = format!("{mid_syl} shang");
            let pair_w = cached_term_weight(lexicon, &pair_term, &pair_py, weight_cache)?
                .unwrap_or(0.0);
            let tri_term = format!("没{mid_ch}上");
            let tri_py = format!("mei {mid_syl} shang");
            let tri_w = cached_term_weight(lexicon, &tri_term, &tri_py, weight_cache)?
                .unwrap_or(0.0);
            if pair_w < 1_500.0 && tri_w < 1_500.0 {
                penalty += 4.8;
                marks_chimera = true;
            }
        }
    }
    Ok((penalty, marks_chimera))
}

fn attested_completive_wan_max_weight_cached(
    lexicon: &Lexicon,
    lead_syl: &str,
    cache: &mut HashMap<String, Option<(String, f32)>>,
) -> io::Result<Option<(String, f32)>> {
    if let Some(cached) = cache.get(lead_syl) {
        return Ok(cached.clone());
    }
    let key = format!("{lead_syl} wan");
    let mut best_wan: Option<(String, f32)> = None;
    let mut has_strong_non_wan = false;
    if lexicon.peek_top_weight(&key)?.is_some() {
        for e in lexicon.query_dictionary_key(&key, 8)? {
            if !e.source_role.is_trusted() || e.term.chars().count() != 2 || e.weight < 20_000.0 {
                continue;
            }
            if e.term.ends_with('完') {
                if best_wan.as_ref().is_none_or(|(_, bw)| e.weight > *bw) {
                    best_wan = Some((e.term, e.weight));
                }
            } else {
                has_strong_non_wan = true;
            }
        }
    }
    let res = if has_strong_non_wan { best_wan } else { None };
    cache.insert(lead_syl.to_owned(), res.clone());
    Ok(res)
}

#[inline]
fn is_past_night_temporal_adverb(term: &str) -> bool {
    matches!(term, "昨晚" | "昨夜" | "昨儿" | "前晚")
}

/// Grammatical temporal-aspect clash check: strictly past-time temporal adverbs (e.g. `昨晚`,
/// `前晚`) that compete on the same reading with a strong `Trusted` completive `V完` (`>= 20k`,
/// e.g. `做完`) cannot govern prospective sequential predicates (`再+V` excluding iterative
/// `再次/再度/再三/再也/再者`, `就行/就好/就可以/就成`, or bare prospective `一起+<Verb>` with zero
/// past-tense/interrogative markers).
/// Protects all past-tense, news, & interrogative sentences (`你昨晚去哪了`, `你昨晚几点睡`,
/// `你昨晚吃了什么`, `昨晚下雨了`, `昨晚再次爆炸`).
pub(crate) fn past_temporal_prospective_clash_penalty(
    lexicon: &Lexicon,
    cand: &Candidate,
    wan_cache: &mut HashMap<String, Option<(String, f32)>>,
) -> io::Result<(f32, bool)> {
    let has_past_or_query_marker = cand.term.chars().any(|c| {
        matches!(c, '了' | '过' | '没' | '吗' | '呢' | '哪' | '几' | '谁' | '的')
    }) || cand.term.contains("什么")
        || cand.term.contains("怎么");
    if has_past_or_query_marker {
        return Ok((0.0, false));
    }
    let chars: Vec<char> = cand.term.chars().collect();
    let syls: Vec<&str> = cand.pinyin.split_ascii_whitespace().collect();
    if chars.len() < 3 || chars.len() != syls.len() {
        return Ok((0.0, false));
    }
    for k in 0..(chars.len() - 1) {
        if syls[k + 1] != "wan" {
            continue;
        }
        let pair: String = [chars[k], chars[k + 1]].iter().collect();
        if !is_past_night_temporal_adverb(&pair) {
            continue;
        }
        if attested_completive_wan_max_weight_cached(lexicon, syls[k], wan_cache)?.is_none() {
            continue;
        }
        let after: String = chars[k + 2..].iter().collect();
        if after.is_empty() {
            continue;
        }
        // 1. Hard contradiction: prospective sequential `再+V` (never iterative `再次/再度/再三/再也/再者`)
        //    or prospective sufficiency suffix (`就行/就好/就可以/就成`).
        let is_prospective_zai = after.starts_with('再')
            && !after.starts_with("再次")
            && !after.starts_with("再度")
            && !after.starts_with("再三")
            && !after.starts_with("再也")
            && !after.starts_with("再者");
        if is_prospective_zai
            || after.ends_with("就行")
            || after.ends_with("就好")
            || after.ends_with("就可以")
            || after.ends_with("就成")
        {
            return Ok((8.5, true));
        }
        // 2. Bare prospective joint-action directive (`一起+<1+ han verb>`, e.g. `你做完一起提测`,
        //    `我们做完一起提测`, `这个需求你做完一起提测`, `他做完一起去`, `做完一起提测`)
        //    with zero past-tense/interrogative markers.
        if let Some(joint_rest) = after.strip_prefix("一起")
            && !joint_rest.is_empty()
        {
            return Ok((10.5, true));
        }
    }
    Ok((0.0, false))
}

pub(crate) const BOUND_RANGE_YIXIA_HEAD_CHARS: &str = "零一二三四五六七八九十百千万亿两半几多元角分块毛年月日天周岁时秒钟米尺寸里亩顷升斗斤克吨度倍成层号位名人个家项条款章节页行列省市县区乡镇村部局处科股校院系级等类代线及或于生师长员任裁士专值率额价费瓦赫贝币";

fn is_single_personal_pronoun_char(ch: char) -> bool {
    matches!(ch, '我' | '你' | '您' | '他' | '她' | '它' | '咱')
}

pub(crate) fn is_singular_or_plural_personal_pronoun_term(term: &str) -> bool {
    matches!(
        term,
        "我" | "你" | "您" | "他" | "她" | "它" | "咱" | "谁"
            | "我们" | "你们" | "他们" | "她们" | "它们" | "咱们"
    )
}

/// Returns true iff `a` and `b` have equal character length and differ at strictly one character
/// position where one holds `'在'` and the other holds `'再'`.
fn contrasts_single_zai_char(a: &str, b: &str) -> bool {
    let mut ca = a.chars();
    let mut cb = b.chars();
    let mut found_zai_pair = false;
    loop {
        match (ca.next(), cb.next()) {
            (None, None) => return found_zai_pair,
            (Some(x), Some(y)) if x == y => {}
            (Some('在'), Some('再')) | (Some('再'), Some('在')) => {
                if found_zai_pair {
                    return false;
                }
                found_zai_pair = true;
            }
            _ => return false,
        }
    }
}

/// Returns true iff `cand` is a same-reading resplit of `other` whose sole coverage deficit comes
/// from splitting a leading 2-char `<Pron>在` into `<Pron> | 再` or splitting a 3-char `在<V>` into
/// `再 | <V>` while preserving all other content words identically.
fn is_function_zai_glue_resplit(cand: &Candidate, other: &Candidate) -> bool {
    if cand.pinyin != other.pinyin
        || cand.terms.len() != cand.term_pinyin.len()
        || other.terms.len() != other.term_pinyin.len()
        || cand.terms.len() != other.terms.len() + 1
        || !contrasts_single_zai_char(&cand.term, &other.term)
    {
        return false;
    }
    for s in 0..other.terms.len() {
        if cand.terms[..s] != other.terms[..s] || cand.terms[s + 2..] != other.terms[s + 1..] {
            continue;
        }
        let ot = &other.terms[s];
        if s == 0 && ot.ends_with('在') {
            if ot.chars().count() == 2
                && let Some(pron) = ot.chars().next()
                && matches!(pron, '我' | '你' | '您' | '他' | '她' | '它' | '咱' | '谁')
                && cand.terms[0].chars().eq(std::iter::once(pron))
                && cand.terms[1] == "再"
            {
                return true;
            }
            if ot.chars().count() == 3
                && let Some(pron_pl) = ot.strip_suffix('在')
                && matches!(pron_pl, "我们" | "你们" | "他们" | "她们" | "它们" | "咱们")
                && cand.terms[0] == pron_pl
                && cand.terms[1] == "再"
            {
                return true;
            }
        }
        if ot.chars().count() == 3
            && let Some(stem) = ot.strip_prefix('在')
            && cand.terms[s] == "再"
            && cand.terms[s + 1] == stem
        {
            return true;
        }
    }
    false
}

/// Distinguishes genuine dictionary-backed `Exact` resolutions from `>= 4`-syllable pseudo-`Exact`
/// resolutions triggered solely by `RecallOnly` phrases (e.g. `你再看下`), which lack any `Trusted`
/// whole-word anchor and must use decoded closure & promotion arbitration (while preserving 4-char
/// non-`zai` technical phrases like `导出以下`).
fn has_trusted_or_short_exact_anchor(
    baseline: &CandidateResolution,
    whole_trusted: &HashMap<String, bool>,
    syllables: usize,
) -> bool {
    let has_zai = baseline
        .candidates
        .iter()
        .any(|c| c.pinyin.split_ascii_whitespace().any(|s| s == "zai"));
    baseline.kind == CandidateResolutionKind::Exact
        && (syllables < 4
            || whole_trusted.values().any(|&is_tr| is_tr)
            || (syllables == 4 && !has_zai))
}

/// Pure word-bigram PMI `ln P(v | u) - ln P(v)` using only attested word bigrams
/// (`lm.has_word_bigram(u, v)`). Never falls back to first-character `char_pmi` (unlike
/// `pair_empirical_pmi`, which is intended for single-char verb pivots and would otherwise
/// misclassify 2-char locative/temporal nouns like `前面/后面/七点/下午` via `前一/后一/七一`).
fn word_pair_pmi(lm: &HybridLanguageModel, u: &str, v: &str) -> Option<f32> {
    if !lm.has_word_bigram(u, v) {
        return None;
    }
    let wu = lm.word_id(u);
    let wv = lm.word_id(v);
    let uni_v = lm.single_word_unigram_log_prob(v)?;
    let bi_lp = lm.word_log_prob(None, wu, wv);
    let pmi = bi_lp - uni_v;
    pmi.is_finite().then_some(pmi)
}

/// Pure lexicon/LM statistical classifier for 1..=2 syllable action/cognitive verb stems that take
/// delimitative `一下` / bare `下` or iterative `再 + V`. Zero hardcoded verb lists:
/// 1) requires `Trusted` `v_term` (`>= 1_000`), automatically rejecting cross-word spans (`家看/线等/这看`);
/// 2) vetoes spatial/domain frozen `在<V>下` (`在楼下/在地下/在水下/在阳光下`);
/// 3) requires single-char stems to have attested `再+V` (`>= 1_000` or `pmi("再", V) >= 1.0`),
///    immunizing single-char spatial nouns (`楼/树/桌/地/水/...`);
/// 4) in bare-`下` mode, excludes directional/resultative `V下` (`w(V下) > 1.30 * w(V一下)`) and
///    nominalized preposition frame heads (`指导下/帮助下/支持下/条件下/...`);
/// 5) requires positive delimitative/iterative statistical support (`V一下`, pure word-bigram
///    `word_pair_pmi(V, 一下)`, `再V`, or `pmi(再, V)` — using pure word-bigram PMI for 2-char stems).
pub(crate) fn is_delimitative_verb_stem(
    lexicon: &Lexicon,
    lm: &HybridLanguageModel,
    v_term: &str,
    v_py: &str,
    for_bare_xia: bool,
    stem_cache: &mut HashMap<(String, String, bool), bool>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
) -> io::Result<bool> {
    let key = (v_term.to_owned(), v_py.to_owned(), for_bare_xia);
    if let Some(&cached) = stem_cache.get(&key) {
        return Ok(cached);
    }
    let res = (|| -> io::Result<bool> {
        let v_syls = v_py.split_ascii_whitespace().count();
        if !(1..=2).contains(&v_syls) || v_term.chars().count() != v_syls {
            return Ok(false);
        }
        // Demonstratives (`这/那/哪`) opening a 2-char span after `在` form locative
        // `在这/在那/在哪 + V` (e.g. `在这看一下`), never a single verb stem (`这看`).
        if v_syls == 2 && v_term.starts_with(['这', '那', '哪']) {
            return Ok(false);
        }
        if !lexicon
            .trusted_term_weight(v_term, v_py)?
            .is_some_and(|w| w >= 1_000.0)
        {
            return Ok(false);
        }
        let zai_v_xia_term = format!("在{v_term}下");
        let zai_v_xia_py = format!("zai {v_py} xia");
        if lexicon
            .trusted_term_weight(&zai_v_xia_term, &zai_v_xia_py)?
            .is_some()
        {
            return Ok(false);
        }
        let zai2_v_term = format!("再{v_term}");
        let zai2_v_py = format!("zai {v_py}");
        let w_zai2_v = lexicon
            .trusted_term_weight(&zai2_v_term, &zai2_v_py)?
            .unwrap_or(0.0);
        // Only single-char `再 + V` (real adjacent 1+1 chars) may consult `pair_empirical_pmi`;
        // 2-char stems strictly require attested word-bigram `word_pair_pmi("再", V)`.
        let pmi_zai2_v = if v_syls == 1 {
            lm.pair_empirical_pmi("再", v_term)
        } else {
            word_pair_pmi(lm, "再", v_term)
        };
        if v_syls == 1 && !(w_zai2_v >= 1_000.0 || pmi_zai2_v.is_some_and(|p| p >= 1.0)) {
            return Ok(false);
        }
        let v_yixia_term = format!("{v_term}一下");
        let v_yixia_py = format!("{v_py} yi xia");
        let w_v_yixia =
            cached_term_weight(lexicon, &v_yixia_term, &v_yixia_py, weight_cache)?.unwrap_or(0.0);
        if for_bare_xia {
            let v_xia_term = format!("{v_term}下");
            let v_xia_py = format!("{v_py} xia");
            let w_v_xia = lexicon
                .trusted_term_weight(&v_xia_term, &v_xia_py)?
                .unwrap_or(0.0);
            if v_syls == 1 {
                // Single-char directional/resultative compounds (`拍下 1.43x / 吃下 1.41x /
                // 收下 1.41x / 走下 1.47x / 定下 1.52x / 跳下 1.56x / 坐下 3.42x / 写下 2.51x /
                // 放下 5.75x / 停下 2.07x / 留下 14.06x`) and lexical adverbs (`私下`) dominate
                // `V一下` (`w(V下) > 1.30 * w(V一下)`), whereas spoken delimitative shortenings
                // (`看下/试下/查下/等下/问下/改下/做下/比下/测下/算下`) all stay `<= 1.25x`.
                if w_v_xia >= 10_000.0 && w_v_xia > 1.30 * w_v_yixia.max(1.0) {
                    return Ok(false);
                }
            } else if w_v_xia >= 10_000.0
                && w_v_xia > 6.0 * w_v_yixia.max(1.0)
                && pmi_zai2_v.unwrap_or(0.0) < 2.5
            {
                return Ok(false);
            }
        }
        Ok(w_v_yixia >= 100.0
            || word_pair_pmi(lm, v_term, "一下").is_some_and(|p| p >= 1.0)
            || w_zai2_v >= 300.0
            || pmi_zai2_v.is_some_and(|p| p >= 1.4))
    })()?;
    stem_cache.insert(key, res);
    Ok(res)
}

#[allow(clippy::too_many_arguments)]
fn zai_twin_prior_skew(
    lexicon: &Lexicon,
    hybrid_lm: &HybridLanguageModel,
    cand: &Candidate,
    cand_lex_score: f32,
    cand_char_lp: f32,
    cand_word_pmi: f32,
    lm_weight: f32,
    collocation_weight: f32,
    chars: &[char],
    zai_pos: usize,
    pool_scores: &HashMap<(String, String), (f32, f32, f32)>,
    char_ctx_state: (u16, u16),
    decayed_pre_char_state: Option<(u16, u16, f32)>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
) -> io::Result<(f32, f32, f32, bool)> {
    let mut twin_term = String::with_capacity(cand.term.len());
    for (idx, &ch) in chars.iter().enumerate() {
        twin_term.push(if idx == zai_pos { '再' } else { ch });
    }
    if let Some(&(twin_lex, twin_char_lp, twin_word_pmi)) =
        pool_scores.get(&(twin_term.clone(), cand.pinyin.clone()))
    {
        let lex_skew = (cand_lex_score - twin_lex).clamp(0.0, 6.5);
        let char_skew = (lm_weight * (cand_char_lp - twin_char_lp)).clamp(0.0, 6.5);
        let pmi_skew = (collocation_weight * (cand_word_pmi - twin_word_pmi)).clamp(0.0, 4.0);
        return Ok((lex_skew, char_skew, pmi_skew, true));
    }
    let (twin_char_lp, _) = if let Some((pre_c1, pre_c2, alpha)) = decayed_pre_char_state {
        hybrid_lm.score_char_with_decayed_pre_clause_state(pre_c1, pre_c2, alpha, &twin_term)
    } else {
        hybrid_lm.score_char_with_state(char_ctx_state.0, char_ctx_state.1, &twin_term)
    };
    let char_skew = (lm_weight * (cand_char_lp - twin_char_lp)).clamp(0.0, 6.5);
    let mut lex_skew = 0.0_f32;
    let mut off = 0_usize;
    for (term_u, py_u) in cand.terms.iter().zip(&cand.term_pinyin) {
        let len = term_u.chars().count();
        if zai_pos >= off && zai_pos < off + len {
            let local = zai_pos - off;
            let twin_u: String = term_u
                .chars()
                .enumerate()
                .map(|(k, ch)| if k == local { '再' } else { ch })
                .collect();
            let w_bad = cached_term_weight(lexicon, term_u, py_u, weight_cache)?
                .unwrap_or(1.0)
                .max(1.0);
            let w_good = cached_term_weight(lexicon, &twin_u, py_u, weight_cache)?.unwrap_or(0.0);
            lex_skew = if w_good >= 100.0 {
                (w_bad.ln() - w_good.ln()).clamp(0.0, 6.5)
            } else {
                (w_bad.ln() - 100.0_f32.ln()).clamp(0.0, 4.5)
            };
            break;
        }
        off += len;
    }
    let pmi_skew = (collocation_weight * cand_word_pmi.max(0.0)).clamp(0.0, 4.0);
    Ok((lex_skew, char_skew, pmi_skew, false))
}

/// Shared 26-key + 9-key T9 grammatical calibration for:
/// - **M2-A** (`marks_chimera = true`): open-right-boundary clause-final dangling cataphoric
///   `V + 以下$` (e.g. `你在确认以下$`, `请确认以下$`), protecting quantitative/hierarchical bounds
///   (`一万元以下/三年以下/六十岁以下/零度以下/县以下`) and right-continued / colon cataphors;
/// - **M2-B** (`marks_chimera = false`): progressive `在` + single verb stem `V(1..=2)` +
///   delimitative `一下$` aspect clash, neutralizing dual-counted lexicon + 3-gram prefix skew
///   while protecting `正+在`, `在+处所+V+一下` (`在家看一下/在线等一下/在这看一下/在本地测试一下`);
/// - **M2-C1** (`marks_chimera = false`): open-right-boundary single-char personal pronoun +
///   `在` + action verb stem `V(1..=2)` + bare `下$` aspect clash (strictly protecting bare
///   pronounless `在核对下/在对比下`, spatial `你在楼下/地下/水下`, nominalized `在帮助下/指导下`);
/// - **M2-C2** (`marks_chimera = true`): open-right-boundary 4-char `<Pron> + 在/再 + [该/某/各/每]下$`
///   dangling modal/demonstrative glue fragment when a homophone delimitative verb stem exists (`改下`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn progressive_delimitative_and_cataphoric_xia_penalty(
    lexicon: &Lexicon,
    hybrid_lm: &HybridLanguageModel,
    cand: &Candidate,
    cand_lex_score: f32,
    cand_char_lp: f32,
    cand_word_pmi: f32,
    lm_weight: f32,
    collocation_weight: f32,
    neural_weight: f32,
    pool_scores: &HashMap<(String, String), (f32, f32, f32)>,
    char_ctx_state: (u16, u16),
    decayed_pre_char_state: Option<(u16, u16, f32)>,
    right_closed: bool,
    stem_cache: &mut HashMap<(String, String, bool), bool>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
) -> io::Result<(f32, bool)> {
    if !cand.term.ends_with('下') || cand.terms.len() != cand.term_pinyin.len() {
        return Ok((0.0, false));
    }
    let chars: Vec<char> = cand.term.chars().collect();
    let syls: Vec<&str> = cand.pinyin.split_ascii_whitespace().collect();
    let n = chars.len();
    if n < 4 || n != syls.len() || syls[n - 1] != "xia" {
        return Ok((0.0, false));
    }

    // M2-A: Clause-final dangling cataphoric `V + 以下$` (hard chimera penalty).
    // Requires `n >= 5` so bare 4-syllable technical-doc phrases (`导出以下/使用以下/支持以下`)
    // typed before a colon remain strictly untouched (`0.0`), while prefixed clauses
    // (`请确认以下/在确认以下/你在确认以下`) are cleanly demoted.
    // Strictly align verb-stem extraction with `cand.terms` boundaries so `>= 3`-char nouns
    // (`研究生/大学生/小学生/副主任/副总裁/五十分钟`) are never sliced at their tail char.
    if right_closed && n >= 5 && chars[n - 2] == '以' && syls[n - 2] == "yi" {
        let head_ch = chars[n - 3];
        if BOUND_RANGE_YIXIA_HEAD_CHARS.contains(head_ch) {
            return Ok((0.0, false));
        }
        let (v_term_opt, v_py_opt): (Option<&str>, Option<String>) =
            if let (Some(last_t), Some(last_r)) = (cand.terms.last(), cand.term_pinyin.last()) {
                let last_len = last_t.chars().count();
                if (3..=4).contains(&last_len)
                    && let Some(prefix) = last_t.strip_suffix("以下")
                    && let Some(prefix_py) = last_r.strip_suffix(" yi xia")
                    && prefix.chars().count() == prefix_py.split_ascii_whitespace().count()
                {
                    (Some(prefix), Some(prefix_py.to_owned()))
                } else {
                    let prev_idx_opt =
                        if last_t == "以下" && last_r == "yi xia" && cand.terms.len() >= 2 {
                            Some(cand.terms.len() - 2)
                        } else if cand.terms.len() >= 3
                            && last_t == "下"
                            && last_r == "xia"
                            && cand.terms[cand.terms.len() - 2] == "以"
                            && cand.term_pinyin[cand.terms.len() - 2] == "yi"
                        {
                            Some(cand.terms.len() - 3)
                        } else {
                            None
                        };
                    if let Some(prev_idx) = prev_idx_opt {
                        let prev_t = &cand.terms[prev_idx];
                        let prev_r = &cand.term_pinyin[prev_idx];
                        let prev_len = prev_t.chars().count();
                        let prev_syls: Vec<&str> = prev_r.split_ascii_whitespace().collect();
                        if (1..=2).contains(&prev_len) && prev_len == prev_syls.len() {
                            (Some(prev_t.as_str()), Some(prev_r.clone()))
                        } else if prev_len == 3
                            && prev_syls.len() == 3
                            && matches!(prev_syls[0], "zai" | "qing")
                            && prev_t.starts_with(['在', '再', '请'])
                        {
                            let mut cs = prev_t.chars();
                            let _ = cs.next();
                            (
                                Some(cs.as_str()),
                                Some(format!("{} {}", prev_syls[1], prev_syls[2])),
                            )
                        } else {
                            (None, None)
                        }
                    } else {
                        (None, None)
                    }
                }
            } else {
                (None, None)
            };
        let matched_verb = if let (Some(v_term), Some(v_py)) = (v_term_opt, v_py_opt) {
            !matches!(v_term, "在于" | "在" | "于" | "及" | "或")
                && is_delimitative_verb_stem(
                    lexicon,
                    hybrid_lm,
                    v_term,
                    &v_py,
                    false,
                    stem_cache,
                    weight_cache,
                )?
        } else {
            false
        };
        if !matched_verb {
            return Ok((0.0, false));
        }
        let mut glued_excess = 0.0_f32;
        if let (Some(last_t), Some(last_r)) = (cand.terms.last(), cand.term_pinyin.last())
            && last_t.chars().count() >= 3
            && let Some(prefix) = last_t.strip_suffix("以下")
            && last_r.ends_with(" yi xia")
        {
            let w_bad = cached_term_weight(lexicon, last_t, last_r, weight_cache)?.unwrap_or(0.0);
            let good_t = format!("{prefix}一下");
            let w_good = cached_term_weight(lexicon, &good_t, last_r, weight_cache)?.unwrap_or(0.0);
            glued_excess = if w_good >= 100.0 {
                (w_bad.max(1.0).ln() - w_good.ln()).max(0.0)
            } else {
                6.0
            };
        }
        return Ok((4.5 + glued_excess, true));
    }

    // M2-B: `[non-"正/现" prefix?] + 在 + [single verb stem V(1..=2)] + 一下$` (soft calibration only).
    // Strictly term-boundary aware so non-pronominal compounds ending in `'在'`
    // (`现在/好在/意在/旨在/实在/存在/潜在/自在/所在/内在/外在/健在` and spatial `V在`) and
    // locative `在X|V` spans (`在家|看一下`, `在这|看一下`, `在|家|看一下`) are never matched.
    if chars[n - 2] == '一' && syls[n - 2] == "yi" {
        let yixia_pos = n - 2;
        let mut term_spans = Vec::with_capacity(cand.terms.len());
        let mut span_off = 0_usize;
        for t in &cand.terms {
            let len = t.chars().count();
            term_spans.push((span_off, span_off + len));
            span_off += len;
        }
        for v_len in [2_usize, 1_usize] {
            if yixia_pos <= v_len {
                continue;
            }
            let zai_pos = yixia_pos - v_len - 1;
            if chars[zai_pos] != '在' || syls[zai_pos] != "zai" {
                continue;
            }
            let Some((t_idx, &(t_start, t_end))) = term_spans
                .iter()
                .enumerate()
                .find(|&(_, &(s, e))| zai_pos >= s && zai_pos < e)
            else {
                continue;
            };
            let t = &cand.terms[t_idx];
            let t_len = t_end - t_start;
            let zai_term_ok = if t == "在" {
                if zai_pos == 0 {
                    true
                } else if matches!(chars[zai_pos - 1], '正' | '现') {
                    false
                } else if t_idx > 0
                    && is_singular_or_plural_personal_pronoun_term(&cand.terms[t_idx - 1])
                {
                    true
                } else if t_idx > 0 && cand.terms[t_idx - 1].chars().count() == 1 {
                    // Reject split `1+1` lexical compounds ending in `'在'` (`好|在`, `意|在`,
                    // `旨|在`, `实|在`, `存|在`, `潜|在`, `骑|在`, `坐|在`) backed by a Trusted
                    // 2-char lexicon word, while keeping free clauses before `"在"`.
                    let prev_zai_term = format!("{}在", chars[zai_pos - 1]);
                    let prev_zai_py = format!("{} zai", syls[zai_pos - 1]);
                    !lexicon
                        .trusted_term_weight(&prev_zai_term, &prev_zai_py)?
                        .is_some_and(|w| w >= 2_000.0)
                } else {
                    true
                }
            } else if zai_pos + 1 == t_end {
                (t_len == 2
                    && t.starts_with(['我', '你', '您', '他', '她', '它', '咱', '谁'])
                    && t.ends_with('在'))
                    || (t_len == 3
                        && t.starts_with(['我', '你', '他', '她', '它', '咱'])
                        && t.ends_with("们在"))
            } else if zai_pos == t_start && t_len == 3 && t_end == yixia_pos {
                zai_pos == 0 || !matches!(chars[zai_pos - 1], '正' | '现')
            } else {
                zai_pos == t_start + 1
                    && t_end == n
                    && t_len == v_len + 4
                    && is_single_personal_pronoun_char(chars[t_start])
                    && t.ends_with("一下")
            };
            if !zai_term_ok {
                continue;
            }
            let v_boundary_ok = if zai_pos + 1 == t_end {
                term_spans
                    .get(t_idx + 1)
                    .is_some_and(|&(ns, ne)| ns == zai_pos + 1 && (ne == yixia_pos || ne == n))
            } else {
                true
            };
            if !v_boundary_ok {
                continue;
            }
            let v_term: String = chars[zai_pos + 1..yixia_pos].iter().collect();
            let v_py = syls[zai_pos + 1..yixia_pos].join(" ");
            if is_delimitative_verb_stem(
                lexicon,
                hybrid_lm,
                &v_term,
                &v_py,
                false,
                stem_cache,
                weight_cache,
            )? {
                let (lex_skew, char_skew, pmi_skew, twin_in_pool) = zai_twin_prior_skew(
                    lexicon,
                    hybrid_lm,
                    cand,
                    cand_lex_score,
                    cand_char_lp,
                    cand_word_pmi,
                    lm_weight,
                    collocation_weight,
                    &chars,
                    zai_pos,
                    pool_scores,
                    char_ctx_state,
                    decayed_pre_char_state,
                    weight_cache,
                )?;
                // Never apply a unilateral soft penalty when no same-reading `'再'` twin exists
                // in the pool (prevents dragging valid `'在'` below unrelated third-party noise).
                if !twin_in_pool {
                    return Ok((0.0, false));
                }
                let neural_extra = (1.5 * (neural_weight - 1.15).max(0.0)).min(2.5);
                return Ok((lex_skew + char_skew + pmi_skew + 2.2 + neural_extra, false));
            }
        }
        return Ok((0.0, false));
    }

    // M2-C: Open-right-boundary personal pronoun (`我/你/您/他/她/它/咱` or plural `<pron>们`)
    // + `在` + `V(1..=2)` + bare `下$`.
    let pron_end = if is_single_personal_pronoun_char(chars[0]) {
        if n >= 5 && chars[1] == '们' && syls[1] == "men" && chars[0] != '您' {
            Some(2_usize)
        } else {
            Some(1_usize)
        }
    } else {
        None
    };
    if right_closed
        && let Some(zai_pos) = pron_end
        && (n == zai_pos + 3 || n == zai_pos + 4)
        && syls[zai_pos] == "zai"
        && !(syls[n - 2] == "yi" && matches!(chars[n - 2], '一' | '以'))
    {
        // Branch C2 (hard chimera): dangling `[该/某/各/每]下$` glued tail when homophone verb stem exists.
        if n == zai_pos + 3
            && matches!(chars[zai_pos], '在' | '再')
            && matches!(chars[zai_pos + 1], '该' | '某' | '各' | '每')
            && cand
                .terms
                .last()
                .is_some_and(|t| t.chars().count() == 2 && t.ends_with('下'))
        {
            let mut has_verb_rival = false;
            for e in lexicon.query_dictionary_key(syls[zai_pos + 1], 12)? {
                if !e.source_role.is_trusted() || e.term.chars().count() != 1 {
                    continue;
                }
                if e.term
                    .chars()
                    .next()
                    .is_some_and(|c| matches!(c, '该' | '某' | '各' | '每'))
                {
                    continue;
                }
                if is_delimitative_verb_stem(
                    lexicon,
                    hybrid_lm,
                    &e.term,
                    syls[zai_pos + 1],
                    true,
                    stem_cache,
                    weight_cache,
                )? {
                    has_verb_rival = true;
                    break;
                }
            }
            if has_verb_rival {
                return Ok((4.5, true));
            }
        }
        // Branch C1 (soft calibration): `<Pron> + 在 + action verb V(1..=2) + 下$`.
        // Strictly align `zai_pos` and `v_term` with `cand.terms` boundaries (symmetric with M2-B)
        // and require a competing `'再'` twin in `pool_scores` before deducting soft calibration.
        if chars[zai_pos] == '在' {
            let mut term_spans = Vec::with_capacity(cand.terms.len());
            let mut span_off = 0_usize;
            for t in &cand.terms {
                let len = t.chars().count();
                term_spans.push((span_off, span_off + len));
                span_off += len;
            }
            let boundary_ok = if let Some((t_idx, &(t_start, t_end))) = term_spans
                .iter()
                .enumerate()
                .find(|&(_, &(s, e))| zai_pos >= s && zai_pos < e)
            {
                let zai_span_ok = (t_start == zai_pos && t_end == zai_pos + 1)
                    || (t_start == 0 && t_end == zai_pos + 1)
                    || (t_start == zai_pos && t_end == n - 1)
                    || (t_start == 0 && t_end == n);
                if !zai_span_ok {
                    false
                } else if t_end == zai_pos + 1 {
                    // Next term must cover exact `v_term` (`[zai_pos+1..n-1)`) or glued
                    // `<v_term>下` (`[zai_pos+1..n)`), never slicing across unrelated multi-word spans.
                    term_spans
                        .get(t_idx + 1)
                        .is_some_and(|&(ns, ne)| ns == zai_pos + 1 && (ne == n - 1 || ne == n))
                } else {
                    true
                }
            } else {
                false
            };
            if boundary_ok {
                let v_term: String = chars[zai_pos + 1..n - 1].iter().collect();
                let v_py = syls[zai_pos + 1..n - 1].join(" ");
                if is_delimitative_verb_stem(
                    lexicon,
                    hybrid_lm,
                    &v_term,
                    &v_py,
                    true,
                    stem_cache,
                    weight_cache,
                )? {
                    let (lex_skew, char_skew, pmi_skew, twin_in_pool) = zai_twin_prior_skew(
                        lexicon,
                        hybrid_lm,
                        cand,
                        cand_lex_score,
                        cand_char_lp,
                        cand_word_pmi,
                        lm_weight,
                        collocation_weight,
                        &chars,
                        zai_pos,
                        pool_scores,
                        char_ctx_state,
                        decayed_pre_char_state,
                        weight_cache,
                    )?;
                    if !twin_in_pool {
                        return Ok((0.0, false));
                    }
                    let neural_extra = (1.5 * (neural_weight - 1.15).max(0.0)).min(2.5);
                    return Ok((lex_skew + char_skew + pmi_skew + 2.4 + neural_extra, false));
                }
            }
        }
    }

    Ok((0.0, false))
}

/// Neutralizes the neural LM's cold-start BOS narrative prior skew on 3rd-person pronouns
/// (`他在 >> 他再`, `他们在 >> 他们再`) symmetrically on the clean `'再'` twin AFTER exact
/// Stage-2 neural scoring. Strictly scoped to:
/// 1) empty Han context (`!han_ctx`) so left context remains sole semantic arbiter;
/// 2) 3rd-person pronouns (`他/她/它` and plural `他们/她们/它们`);
/// 3) evaluated pairs (`zai.neural_evaluated && zai2.neural_evaluated`) where `zai` triggered
///    M2-B/M2-C1 soft aspect calibration;
/// 4) bounded prior compensation (`<= 11.5` weighted nats) with a right-boundary closure
///    sanity check (`zai2.neural_closure >= zai.neural_closure - 0.5` when closure is active) so
///    Stage-2 `<eos>` vetoes against spurious `'再'` sentences are never overridden.
pub(crate) fn apply_zai_twin_neural_prior_calibration(
    candidates: &mut [RankedCandidate],
    zai_soft_penalized: &[bool],
    eff_nw: f32,
    han_ctx: bool,
) {
    if han_ctx || eff_nw <= 0.0 || !zai_soft_penalized.iter().any(|&p| p) {
        return;
    }
    let mut boosts = vec![0.0_f32; candidates.len()];
    for (i, zai2) in candidates.iter().enumerate() {
        if zai_soft_penalized.get(i).copied().unwrap_or(false)
            || zai2.chimera_penalized
            || zai2.unknown_chars
            || !zai2.neural_evaluated
            || !(zai2.neural_score < 0.0 && zai2.neural_score.is_finite())
            || !zai2.candidate.term.ends_with('下')
            || !zai2.candidate.term.contains('再')
            || !zai2.candidate.term.starts_with(['他', '她', '它'])
        {
            continue;
        }
        let mut best_gap = 0.0_f32;
        for (j, zai) in candidates.iter().enumerate() {
            if i == j
                || !zai_soft_penalized.get(j).copied().unwrap_or(false)
                || !zai.neural_evaluated
                || !(zai.neural_score < 0.0 && zai.neural_score.is_finite())
                || zai.candidate.pinyin != zai2.candidate.pinyin
                || !contrasts_single_zai_char(&zai2.candidate.term, &zai.candidate.term)
            {
                continue;
            }
            if let (Some(c2), Some(c1)) = (zai2.neural_closure, zai.neural_closure)
                && c2 < c1 - 0.5
            {
                continue;
            }
            let gap = (eff_nw * (zai.neural_score - zai2.neural_score)).clamp(0.0, 11.5);
            if gap > best_gap {
                best_gap = gap;
            }
        }
        boosts[i] = best_gap;
    }
    for (rc, boost) in candidates.iter_mut().zip(boosts) {
        if boost > 0.0 {
            rc.final_score += boost;
        }
    }
}

/// M3 symmetric recall for `<Pron>在 -> <Pron>再 / <Pron>|再`, 3-char `在<V> -> 再<V> / 再|<V>`,
/// bare `"在" -> "再"` before `下`, and clause-final `<V>以下 -> <V>一下 / <V>|一下`.
#[allow(clippy::too_many_arguments)]
fn stage1_prospective_zai_resplit_recall(
    req: &EngineRequest<'_>,
    min_syls: usize,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32, bool)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
    priority_terms: &mut HashSet<String>,
) -> io::Result<()> {
    let mut base_indices: Vec<usize> = (0..pool.len()).collect();
    base_indices.sort_by(|&a, &b| {
        let a_pri = pool[a].2.is_some_and(|r| r < 4);
        let b_pri = pool[b].2.is_some_and(|r| r < 4);
        b_pri
            .cmp(&a_pri)
            .then_with(|| {
                pool[b]
                    .0
                    .lexical_coverage
                    .covered_syllables
                    .cmp(&pool[a].0.lexical_coverage.covered_syllables)
            })
            .then_with(|| pool[b].3.total_cmp(&pool[a].3))
            .then_with(|| a.cmp(&b))
    });
    let bases: Vec<Candidate> = base_indices
        .into_iter()
        .take(6)
        .map(|i| pool[i].0.clone())
        .collect();

    let emit_rebuilt = |terms: &[String],
                        readings: &[String],
                        pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32, bool)>,
                        best_idx_by_term: &mut HashMap<String, usize>,
                        weight_cache: &mut HashMap<(String, String), Option<f32>>,
                        priority_terms: &mut HashSet<String>|
     -> io::Result<()> {
        if let Ok(Some(rebuilt)) = req.lexicon.compose_selectable_path_with_min_syls(
            terms,
            readings,
            min_syls,
            STAGE1_RECALL_ONLY_MIN_WEIGHT,
        ) {
            priority_terms.insert(rebuilt.term.clone());
            insert_pool_cand(
                req.lexicon,
                req.raw_pinyin,
                min_syls,
                pool,
                best_idx_by_term,
                weight_cache,
                rebuilt,
                CandidateSource::Recall,
                None,
            )?;
        }
        Ok(())
    };

    let mut stem_cache = HashMap::<(String, String, bool), bool>::new();
    for base in &bases {
        if base.terms.len() != base.term_pinyin.len() || base.terms.is_empty() {
            continue;
        }
        // Skip `<Pron>在 -> <Pron>再` recall when a bare-`'下'` tail (`<Pron>在 | <X>下` or
        // `<Pron>在 | <X> | 下`) has a non-delimitative stem (`私下/楼下/拍下/坐下/前面/后面/下站/...`,
        // excluding dangling M2-C2 `[该/某/各/每]下`), preventing spurious `'再'` recall & neural slots.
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
                    !is_delimitative_verb_stem(
                        req.lexicon,
                        req.hybrid_lm,
                        stem,
                        stem_py,
                        true,
                        &mut stem_cache,
                        weight_cache,
                    )?
                }
                3 if base.terms[2] == "下"
                    && base.term_pinyin[2] == "xia"
                    && (1..=2).contains(&base.terms[1].chars().count()) =>
                {
                    !is_delimitative_verb_stem(
                        req.lexicon,
                        req.hybrid_lm,
                        &base.terms[1],
                        &base.term_pinyin[1],
                        true,
                        &mut stem_cache,
                        weight_cache,
                    )?
                }
                _ => false,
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
                    emit_rebuilt(
                        &nt,
                        &base.term_pinyin,
                        pool,
                        best_idx_by_term,
                        weight_cache,
                        priority_terms,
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
                    emit_rebuilt(
                        &nt,
                        &nr,
                        pool,
                        best_idx_by_term,
                        weight_cache,
                        priority_terms,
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
                    emit_rebuilt(
                        &nt,
                        &base.term_pinyin,
                        pool,
                        best_idx_by_term,
                        weight_cache,
                        priority_terms,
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
                    emit_rebuilt(
                        &nt,
                        &nr,
                        pool,
                        best_idx_by_term,
                        weight_cache,
                        priority_terms,
                    )?;
                }
            }
            // If `base` already starts with `<Pron>再` or `<Pron>们再`, keep prioritized for Stage 2 neural.
            let mut cs2 = t0.chars();
            if (matches!(
                (cs2.next(), cs2.next(), cs2.next()),
                (Some('我' | '你' | '您' | '他' | '她' | '它' | '咱' | '谁'), Some('再'), None)
            ) || t0
                .strip_suffix('再')
                .is_some_and(|p| matches!(p, "我们" | "你们" | "他们" | "她们" | "它们" | "咱们")))
                && r0.ends_with(" zai")
            {
                priority_terms.insert(base.term.clone());
            }
        }

        // 2. Arbitrary slot 3-char glued `在<V>` -> `再<V>` (if in lexicon) and `1+2` `再 | <V>`,
        //    plus bare `"在" -> "再"` at slot 0 or after singular/plural personal pronouns.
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
                        if cached_term_weight(req.lexicon, &zai2_v, rk, weight_cache)?
                            .is_some_and(|w| w >= STAGE1_RECALL_ONLY_MIN_WEIGHT)
                        {
                            let mut nt = base.terms.clone();
                            nt[k] = zai2_v;
                            emit_rebuilt(
                                &nt,
                                &base.term_pinyin,
                                pool,
                                best_idx_by_term,
                                weight_cache,
                                priority_terms,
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
                        emit_rebuilt(
                            &nt,
                            &nr,
                            pool,
                            best_idx_by_term,
                            weight_cache,
                            priority_terms,
                        )?;
                    }
                }
            } else if tk == "在"
                && rk == "zai"
                && base.term.ends_with('下')
                && (k == 0 || is_singular_or_plural_personal_pronoun_term(&base.terms[k - 1]))
            {
                let skip_step2_non_delim_2c_xia = k + 2 == base.terms.len()
                    && base.terms[k + 1].chars().count() == 2
                    && base.terms[k + 1].ends_with('下')
                    && base.term_pinyin[k + 1].ends_with(" xia")
                    && !base.terms[k + 1].starts_with(['该', '某', '各', '每'])
                    && {
                        let stem = base.terms[k + 1].strip_suffix('下').unwrap_or("");
                        let stem_py = base.term_pinyin[k + 1].strip_suffix(" xia").unwrap_or("");
                        !is_delimitative_verb_stem(
                            req.lexicon,
                            req.hybrid_lm,
                            stem,
                            stem_py,
                            true,
                            &mut stem_cache,
                            weight_cache,
                        )?
                    };
                if !skip_step2_non_delim_2c_xia {
                    let mut nt = base.terms.clone();
                    nt[k] = "再".to_owned();
                    emit_rebuilt(
                        &nt,
                        &base.term_pinyin,
                        pool,
                        best_idx_by_term,
                        weight_cache,
                        priority_terms,
                    )?;
                }
            }
        }

        // 3. Clause-final (`>= 5` syl) `<V>以下` / `以下` -> symmetric `<V>一下` / `<V> | 一下` recall,
        //    cascading leading `在 -> 再` (`在提供|以下` -> `再提供|一下` & `再|提供|一下`,
        //    `在|提供以下` -> `再|提供一下` & `再|提供|一下`, `<Pron>在|确认以下` -> `<Pron>再|确认一下`).
        let base_syls = base.pinyin.split_ascii_whitespace().count();
        if base_syls >= 5
            && let (Some(last_t), Some(last_r)) = (base.terms.last(), base.term_pinyin.last())
            && last_t.ends_with("以下")
            && last_r.ends_with(" yi xia")
            && let Some(prefix) = last_t.strip_suffix("以下")
        {
            let prefix_len = prefix.chars().count();
            let last_syls: Vec<&str> = last_r.split_ascii_whitespace().collect();
            let mut yixia_variants: Vec<(Vec<String>, Vec<String>)> = Vec::new();
            if prefix_len == 0 && last_syls.len() == 2 {
                let mut nt = base.terms.clone();
                *nt.last_mut().unwrap() = "一下".to_owned();
                yixia_variants.push((nt, base.term_pinyin.clone()));
            } else if (1..=2).contains(&prefix_len) && last_syls.len() == prefix_len + 2 {
                let good_glued = format!("{prefix}一下");
                if cached_term_weight(req.lexicon, &good_glued, last_r, weight_cache)?
                    .is_some_and(|w| w >= STAGE1_RECALL_ONLY_MIN_WEIGHT)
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
                emit_rebuilt(
                    &vt,
                    &vr,
                    pool,
                    best_idx_by_term,
                    weight_cache,
                    priority_terms,
                )?;
                // Cascade leading `在 -> 再` on the repaired `一下` path.
                if vt.is_empty() {
                    continue;
                }
                let t0 = &vt[0];
                let r0 = &vr[0];
                let r0_syls: Vec<&str> = r0.split_ascii_whitespace().collect();
                if t0 == "在" && r0 == "zai" {
                    let mut ct = vt.clone();
                    ct[0] = "再".to_owned();
                    emit_rebuilt(&ct, &vr, pool, best_idx_by_term, weight_cache, priority_terms)?;
                    // Also check glued `再<V>` (e.g. `再|提供|一下` -> `再提供|一下`).
                    if vt.len() >= 3 && vt[1].chars().count() == 2 {
                        let glued = format!("再{}", vt[1]);
                        let glued_py = format!("zai {}", vr[1]);
                        if cached_term_weight(req.lexicon, &glued, &glued_py, weight_cache)?
                            .is_some_and(|w| w >= STAGE1_RECALL_ONLY_MIN_WEIGHT)
                        {
                            let mut gt = Vec::with_capacity(vt.len() - 1);
                            let mut gr = Vec::with_capacity(vr.len() - 1);
                            gt.push(glued);
                            gr.push(glued_py);
                            gt.extend_from_slice(&vt[2..]);
                            gr.extend_from_slice(&vr[2..]);
                            emit_rebuilt(
                                &gt,
                                &gr,
                                pool,
                                best_idx_by_term,
                                weight_cache,
                                priority_terms,
                            )?;
                        }
                    }
                } else if t0.chars().count() == 3
                    && let Some(v_stem) = t0.strip_prefix('在')
                    && r0_syls.len() == 3
                    && r0_syls[0] == "zai"
                {
                    let zai2_v = format!("再{v_stem}");
                    if cached_term_weight(req.lexicon, &zai2_v, r0, weight_cache)?
                        .is_some_and(|w| w >= STAGE1_RECALL_ONLY_MIN_WEIGHT)
                    {
                        let mut ct = vt.clone();
                        ct[0] = zai2_v;
                        emit_rebuilt(
                            &ct,
                            &vr,
                            pool,
                            best_idx_by_term,
                            weight_cache,
                            priority_terms,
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
                    emit_rebuilt(&st, &sr, pool, best_idx_by_term, weight_cache, priority_terms)?;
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
                        emit_rebuilt(
                            &ct,
                            &vr,
                            pool,
                            best_idx_by_term,
                            weight_cache,
                            priority_terms,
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
                        emit_rebuilt(
                            &ct,
                            &cr,
                            pool,
                            best_idx_by_term,
                            weight_cache,
                            priority_terms,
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
                        emit_rebuilt(
                            &ct,
                            &vr,
                            pool,
                            best_idx_by_term,
                            weight_cache,
                            priority_terms,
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
                        emit_rebuilt(
                            &ct,
                            &cr,
                            pool,
                            best_idx_by_term,
                            weight_cache,
                            priority_terms,
                        )?;
                    }
                } else if vt.len() >= 2
                    && is_singular_or_plural_personal_pronoun_term(t0)
                    && vt[1] == "在"
                    && vr[1] == "zai"
                {
                    let mut ct = vt.clone();
                    ct[1] = "再".to_owned();
                    emit_rebuilt(&ct, &vr, pool, best_idx_by_term, weight_cache, priority_terms)?;
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stage1_negation_vshang_recall(
    req: &EngineRequest<'_>,
    primary_syls: &[String],
    min_syls: usize,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32, bool)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
    priority_terms: &mut HashSet<String>,
) -> io::Result<()> {
    let bases: Vec<Candidate> = pool.iter().take(4).map(|p| p.0.clone()).collect();
    if bases.is_empty() || primary_syls.len() < 3 {
        return Ok(());
    }
    let mut single_char_cache = HashMap::<String, Vec<String>>::new();
    for p in 0..=(primary_syls.len() - 3) {
        if primary_syls[p] != "mei" || primary_syls[p + 2] != "shang" {
            continue;
        }
        let mid_syl = &primary_syls[p + 1];
        let mut mid_replacements: Vec<(Vec<String>, Vec<String>)> = Vec::new();
        let tri_key = format!("mei {mid_syl} shang");
        if req.lexicon.peek_top_weight(&tri_key)?.is_some() {
            for e in req.lexicon.query_dictionary_key(&tri_key, 4)? {
                let mut cs = e.term.chars();
                if let (Some('没'), Some(c1), Some('上'), None) =
                    (cs.next(), cs.next(), cs.next(), cs.next())
                    && !is_locative_shang_head(c1)
                    && e.weight >= 1_500.0
                {
                    mid_replacements.push((vec![e.term], vec![tri_key.clone()]));
                }
            }
        }
        let pair_key = format!("{mid_syl} shang");
        if req.lexicon.peek_top_weight(&pair_key)?.is_some() {
            for e in req.lexicon.query_dictionary_key(&pair_key, 6)? {
                let mut cs = e.term.chars();
                if let (Some(c0), Some('上'), None) = (cs.next(), cs.next(), cs.next())
                    && e.source_role.is_trusted()
                    && !is_locative_shang_head(c0)
                    && e.weight >= 5_000.0
                {
                    mid_replacements.push((
                        vec!["没".to_owned(), e.term],
                        vec!["mei".to_owned(), pair_key.clone()],
                    ));
                }
            }
        }
        if mid_replacements.is_empty() {
            continue;
        }
        mid_replacements.truncate(4);
        for base in &bases {
            for (mid_t, mid_r) in &mid_replacements {
                for rebuilt in try_compose_spliced_span_candidates(
                    req.lexicon,
                    base,
                    p,
                    p + 3,
                    mid_t,
                    mid_r,
                    min_syls,
                    &mut single_char_cache,
                )? {
                    priority_terms.insert(rebuilt.term.clone());
                    insert_pool_cand(
                        req.lexicon,
                        req.raw_pinyin,
                        min_syls,
                        pool,
                        best_idx_by_term,
                        weight_cache,
                        rebuilt,
                        CandidateSource::Recall,
                        None,
                    )?;
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stage1_completive_wan_recall(
    req: &EngineRequest<'_>,
    primary_syls: &[String],
    min_syls: usize,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32, bool)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
    wan_cache: &mut HashMap<String, Option<(String, f32)>>,
    priority_terms: &mut HashSet<String>,
) -> io::Result<()> {
    let bases: Vec<Candidate> = pool.iter().take(4).map(|p| p.0.clone()).collect();
    if bases.is_empty() || primary_syls.len() < 4 {
        return Ok(());
    }
    let mut single_char_cache = HashMap::<String, Vec<String>>::new();
    for p in 0..=(primary_syls.len() - 2) {
        if primary_syls[p + 1] != "wan" {
            continue;
        }
        let Some((wan_term, _)) =
            attested_completive_wan_max_weight_cached(req.lexicon, &primary_syls[p], wan_cache)?
        else {
            continue;
        };
        let mid_t = vec![wan_term.clone()];
        let mid_r = vec![format!("{} wan", primary_syls[p])];
        for base in &bases {
            if base.term.contains(&wan_term) {
                priority_terms.insert(base.term.clone());
                continue;
            }
            for rebuilt in try_compose_spliced_span_candidates(
                req.lexicon,
                base,
                p,
                p + 2,
                &mid_t,
                &mid_r,
                min_syls,
                &mut single_char_cache,
            )? {
                priority_terms.insert(rebuilt.term.clone());
                insert_pool_cand(
                    req.lexicon,
                    req.raw_pinyin,
                    min_syls,
                    pool,
                    best_idx_by_term,
                    weight_cache,
                    rebuilt,
                    CandidateSource::Recall,
                    None,
                )?;
            }
        }
    }
    Ok(())
}

/// Resplits a leading 2-char pronoun-glued fragment (`你该|万|...` -> `你|改完|...`) when
/// `terms[0]` begins with a personal pronoun (`我/你/他/她/它/咱`), `terms[1]` is a 1-syllable
/// char, and `syl1 + syl2` forms a strong `Trusted` 2-char word (`>= 15_000.0`).
#[allow(clippy::too_many_arguments)]
fn stage1_pronoun_glue_resplit_recall(
    req: &EngineRequest<'_>,
    min_syls: usize,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32, bool)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
    priority_terms: &mut HashSet<String>,
) -> io::Result<()> {
    let bases: Vec<Candidate> = pool.iter().take(4).map(|p| p.0.clone()).collect();
    for base in &bases {
        if base.terms.len() < 3 || base.terms.len() != base.term_pinyin.len() {
            continue;
        }
        let t0 = &base.terms[0];
        let r0 = &base.term_pinyin[0];
        let r1 = &base.term_pinyin[1];
        if t0.chars().count() != 2
            || r0.split_ascii_whitespace().count() != 2
            || base.terms[1].chars().count() != 1
            || r1.contains(' ')
        {
            continue;
        }
        let Some(pron_ch) = t0.chars().next() else {
            continue;
        };
        if !matches!(pron_ch, '我' | '你' | '您' | '他' | '她' | '它' | '咱') {
            continue;
        }
        let mut r0_it = r0.split_ascii_whitespace();
        let (Some(syl0), Some(syl1)) = (r0_it.next(), r0_it.next()) else {
            continue;
        };
        let pair_key = format!("{syl1} {r1}");
        if !req
            .lexicon
            .peek_top_weight(&pair_key)?
            .is_some_and(|(w, trusted)| trusted && w >= 15_000.0)
        {
            continue;
        }
        let mut inserted = 0_usize;
        for entry in req.lexicon.query_dictionary_key(&pair_key, 4)? {
            if !entry.source_role.is_trusted()
                || entry.weight < 15_000.0
                || entry.term.chars().count() != 2
                || !entry.term.chars().all(han)
            {
                continue;
            }
            let mut new_terms = Vec::with_capacity(base.terms.len());
            let mut new_readings = Vec::with_capacity(base.term_pinyin.len());
            new_terms.push(pron_ch.to_string());
            new_readings.push(syl0.to_owned());
            new_terms.push(entry.term);
            new_readings.push(pair_key.clone());
            new_terms.extend_from_slice(&base.terms[2..]);
            new_readings.extend_from_slice(&base.term_pinyin[2..]);
            if let Ok(Some(rebuilt)) = req.lexicon.compose_selectable_path_with_min_syls(
                &new_terms,
                &new_readings,
                min_syls,
                STAGE1_RECALL_ONLY_MIN_WEIGHT,
            ) {
                priority_terms.insert(rebuilt.term.clone());
                insert_pool_cand(
                    req.lexicon,
                    req.raw_pinyin,
                    min_syls,
                    pool,
                    best_idx_by_term,
                    weight_cache,
                    rebuilt,
                    CandidateSource::Recall,
                    None,
                )?;
                inserted += 1;
                if inserted >= 2 {
                    break;
                }
            }
        }
    }
    Ok(())
}

fn is_locative_tail_term(t: &str) -> bool {
    if t == "马上" || t.ends_with("一下") || t.ends_with("以下") {
        return false;
    }
    t.chars().next_back().is_some_and(|c| {
        matches!(c, '上' | '里' | '下' | '边' | '头' | '中' | '内' | '外' | '旁')
    })
}

fn has_locative_tail_after(terms: &[String], start: usize) -> bool {
    terms
        .get(start..)
        .is_some_and(|slice| slice.iter().any(|t| is_locative_tail_term(t)))
}

fn locative_prefix_after_zai(terms: &[String], start: usize) -> Option<String> {
    let slice = terms.get(start..)?;
    let mut out = String::new();
    for t in slice {
        out.push_str(t);
        if is_locative_tail_term(t) {
            return Some(out);
        }
    }
    None
}

fn is_non_spatial_zai_head_char(c0: char) -> bool {
    matches!(
        c0,
        // Pronouns / demonstratives / interrogatives
        '我' | '你' | '您' | '他' | '她' | '它' | '咱' | '俺' | '谁' | '这' | '那' | '哪' | '何'
            | '此' | '彼' | '其'
            // Modals / auxiliaries / causatives
            | '将' | '要' | '会' | '能' | '可' | '请' | '应' | '想' | '得' | '须' | '当' | '该'
            | '拟' | '必' | '宜' | '敢' | '让' | '肯' | '宁' | '愿'
            // Adverbs / conjunctions / copulas / prepositions / quantifiers
            | '正' | '现' | '前' | '后' | '先' | '不' | '还' | '都' | '也' | '就' | '只' | '总'
            | '常' | '老' | '全' | '已' | '曾' | '又' | '再' | '别' | '没' | '仅' | '多' | '少'
            | '均' | '皆' | '俱' | '尚' | '仍' | '尤' | '犹' | '并' | '但' | '而' | '是' | '早'
            | '晚' | '却' | '如' | '若' | '则' | '即' | '尽' | '近' | '远' | '另' | '凡' | '便'
            | '未' | '才' | '比' | '更' | '因' | '虽' | '刚' | '把' | '被' | '像' | '亦' | '竟'
            | '一' | '原' | '光' | '偶' | '去' | '来' | '真' | '既' | '永' | '恰' | '特' | '共'
            | '单' | '或' | '偏' | '有' | '同' | '在'
            // Common subject nouns & kinship terms (`NP + 在`)
            | '人' | '年' | '心' | '身' | '路' | '爱' | '神' | '车' | '家' | '气' | '爸' | '妈'
            | '爹' | '娘' | '哥' | '姐' | '弟' | '妹'
    )
}

fn is_non_spatial_verb_zai_word(term: &str) -> bool {
    let mut cs = term.chars();
    let (Some(c0), Some('在'), None) = (cs.next(), cs.next(), cs.next()) else {
        return false;
    };
    is_non_spatial_zai_head_char(c0)
        || matches!(
            term,
            "存在" | "潜在" | "实在" | "自在" | "所在" | "内在" | "外在" | "健在"
                | "意在" | "志在" | "旨在" | "乐在" | "胜在" | "败在" | "难在" | "妙在"
                | "贵在" | "重在" | "好在" | "美在" | "错在" | "差在" | "功在" | "利在"
                | "病在" | "伤在"
        )
}

fn trusted_verb_zai_words_cached<'a>(
    lexicon: &Lexicon,
    syl0: &str,
    cache: &'a mut HashMap<String, Vec<(String, f32)>>,
) -> io::Result<&'a [(String, f32)]> {
    if !cache.contains_key(syl0) {
        let key = format!("{syl0} zai");
        let entries = if lexicon.peek_top_weight(&key)?.is_some() {
            lexicon
                .query_dictionary_key(&key, 8)?
                .into_iter()
                .filter(|e| {
                    e.source_role.is_trusted()
                        && e.term.chars().count() == 2
                        && e.term.ends_with('在')
                        && e.term.chars().all(han)
                        && !is_non_spatial_verb_zai_word(&e.term)
                })
                .map(|e| (e.term, e.weight))
                .collect()
        } else {
            Vec::new()
        };
        cache.insert(syl0.to_owned(), entries);
    }
    Ok(cache.get(syl0).map_or(&[], Vec::as_slice))
}

fn suppressed_standalone_verb_bonus(
    lexicon: &Lexicon,
    terms: &[String],
    term_pinyin: &[String],
    two_syl_word_starts: &HashSet<usize>,
    syllables: usize,
) -> io::Result<f32> {
    if syllables < 3 || terms.len() < 2 || terms.len() != term_pinyin.len() {
        return Ok(0.0);
    }
    let mut total = 0.0_f32;
    let mut syl_offset = 0_usize;
    for i in 0..terms.len() {
        let term = &terms[i];
        let reading = &term_pinyin[i];
        let cur_syls = reading.split_ascii_whitespace().count();
        if cur_syls == 1 {
            let mut chars = term.chars();
            if let (Some(ch), None) = (chars.next(), chars.next())
                && SPOKEN_LIGHT_VERBS_AND_PREPS.contains(ch)
                && !(i + 1 == terms.len() && is_sentence_final_blocked_prep(ch))
            {
                // Never subsidize a 1+1 split that directly breaks an attested 2-syllable word
                // in the candidate pool (prevents `别|去` breaking `憋屈` or `门|起` breaking `闷气`).
                let next_is_one = i + 1 < terms.len() && !term_pinyin[i + 1].contains(' ');
                let prev_is_one = i > 0 && !term_pinyin[i - 1].contains(' ');
                let breaks_two_syl_word =
                    (next_is_one && two_syl_word_starts.contains(&syl_offset))
                        || (prev_is_one
                            && syl_offset > 0
                            && two_syl_word_starts.contains(&(syl_offset - 1)));
                let na_before_classifier = ch == '拿'
                    && terms
                        .get(i + 1)
                        .is_some_and(|next_t| starts_with_demonstrative_classifier(next_t));
                let na_before_unpivoted_pronoun = ch == '拿'
                    && terms
                        .get(i + 1)
                        .is_some_and(|next_t| is_personal_pronoun_term(next_t))
                    && !has_na_disposal_pivot(terms, i, false);
                if !breaks_two_syl_word
                    && !na_before_classifier
                    && !na_before_unpivoted_pronoun
                    && let Some((entry_weight, top1_weight)) =
                        lexicon.single_char_entry_weight(ch, reading)?
                    && entry_weight < 0.85 * top1_weight
                {
                    let entry_ln = entry_weight.max(0.0001).ln();
                    if let Some(measured) = lookup_measured_standalone(ch)
                        && measured.change > 0.0
                        && (entry_ln - measured.weight_ln).abs() <= 0.75
                    {
                        total += (measured.change + 0.55).clamp(0.65, 1.35);
                    } else {
                        total += 0.95;
                    }
                }
            }
        }
        syl_offset += cur_syls;
    }
    Ok(total.min(2.4))
}

fn verb_pivot_pmi_calibration(
    lexicon: &Lexicon,
    lm: &HybridLanguageModel,
    terms: &[String],
    term_pinyin: &[String],
    zai_word_cache: &mut HashMap<String, Vec<(String, f32)>>,
) -> io::Result<f32> {
    if terms.len() < 2 || terms.len() != term_pinyin.len() {
        return Ok(0.0);
    }
    let mut bonus = 0.0_f32;
    for i in 0..(terms.len() - 1) {
        let u = &terms[i];
        let v = &terms[i + 1];
        if u.chars().count() == 2
            && u.ends_with('在')
            && term_pinyin[i].ends_with(" zai")
            && term_pinyin[i].split_ascii_whitespace().count() == 2
            && !is_non_spatial_verb_zai_word(u)
            && has_locative_tail_after(terms, i + 1)
        {
            bonus += 2.5;
            continue;
        }
        if u.chars().count() == 1 && !term_pinyin[i].contains(' ') {
            let pivot_key = if matches!(v.as_str(), "在" | "得" | "着" | "到" | "哪儿" | "这儿" | "那儿") {
                Some(v.as_str())
            } else if v.starts_with('在') {
                Some("在")
            } else if v.starts_with('得') {
                Some("得")
            } else if v.starts_with('着') {
                Some("着")
            } else if v.starts_with('到') {
                Some("到")
            } else {
                None
            };
            if let Some(pivot) = pivot_key
                && let Some(pmi) = lm.pair_empirical_pmi(u, pivot)
                && pmi >= 1.0
            {
                bonus += (0.85 * (pmi - 0.5)).clamp(0.0, 2.8);
            }
            if (v == "在" || v.starts_with('在'))
                && has_locative_tail_after(terms, i + 1)
                && let Some(c0) = u.chars().next()
                && !matches!(
                    c0,
                    '都' | '也'
                        | '就'
                        | '还'
                        | '只'
                        | '全'
                        | '正'
                        | '现'
                        | '没'
                        | '不'
                        | '别'
                        | '再'
                        | '又'
                        | '已'
                        | '曾'
                        | '总'
                        | '常'
                        | '老'
                        // Closed-class pronouns / demonstratives / interrogatives
                        // (intentionally excludes classical `'其'` so `其|在|老实人|头上` keeps -2.9)
                        | '我' | '你' | '您' | '他' | '她' | '它' | '咱' | '俺' | '谁' | '这'
                        | '那' | '哪' | '何' | '此' | '彼'
                        // Closed-class modals / auxiliaries / causatives
                        | '将' | '要' | '会' | '能' | '可' | '请' | '应' | '想' | '得' | '须'
                        | '当' | '该' | '拟' | '必' | '宜' | '敢' | '让' | '肯' | '宁' | '愿'
                )
            {
                let zai_words =
                    trusted_verb_zai_words_cached(lexicon, &term_pinyin[i], zai_word_cache)?;
                let has_own_word = zai_words.iter().any(|(w, _)| w.starts_with(c0));
                let strongest_other = zai_words
                    .iter()
                    .filter(|(w, _)| !w.starts_with(c0))
                    .map(|(_, wt)| *wt)
                    .fold(0.0_f32, f32::max);
                if !has_own_word && strongest_other >= 5_000.0 {
                    bonus -= if strongest_other >= 10_000.0 { 2.9 } else { 1.6 };
                }
            }
        }
    }
    Ok(bonus)
}

fn empirical_erhua_adhesion_bonus(
    lexicon: &Lexicon,
    terms: &[String],
    term_pinyin: &[String],
    erhua_cache: &mut HashMap<(String, char), bool>,
    er_compound_cache: &mut HashMap<String, bool>,
) -> io::Result<f32> {
    if terms.len() < 2 || terms.len() != term_pinyin.len() {
        return Ok(0.0);
    }
    for i in 1..terms.len() {
        if terms[i] == "儿" && term_pinyin[i] == "er" {
            let prev = &terms[i - 1];
            let Some(prev_ch) = prev.chars().next_back() else {
                continue;
            };
            if matches!(
                prev_ch,
                '子' | '然'
                    | '因'
                    | '从'
                    | '进'
                    | '转'
                    | '继'
                    | '反'
                    | '甚'
                    | '幸'
                    | '故'
                    | '第'
                    | '而'
            ) || is_clause_final_modal_clitic(prev_ch)
            {
                continue;
            }
            let prev_len = prev.chars().count();
            let valid_stem_for_cross_word_erhua = prev_len == 1
                || (prev_len == 2
                    && (prev_ch != '会'
                        || prev.chars().next().is_some_and(|c| {
                            matches!(
                                c,
                                '一' | '这' | '那' | '哪' | '多' | '半' | '几' | '待' | '等' | '歇'
                            )
                        })));
            let Some(prev_syl) = term_pinyin[i - 1].split_ascii_whitespace().next_back() else {
                continue;
            };
            if valid_stem_for_cross_word_erhua
                && has_trusted_erhua_pair_cached(lexicon, prev_syl, prev_ch, erhua_cache)?
            {
                return Ok(4.2);
            }
            // Cancel blind in-beam F3 (+1.2) ONLY when F3 actually awarded +1.2
            // (`valid_stem_for_cross_word_erhua && !aa_redup`) and `er + next_syl` is a
            // high-weight non-erhua word (`而已/而且/而是/儿童/二十`) with no trusted erhua pair.
            let prev_is_aa = {
                let mut chs = prev.chars();
                matches!((chs.next(), chs.next(), chs.next()), (Some(a), Some(b), None) if a == b)
            };
            if valid_stem_for_cross_word_erhua
                && !prev_is_aa
                && let Some(next_r) = term_pinyin.get(i + 1)
                && !next_r.contains(' ')
                && is_high_weight_non_erhua_er_compound(lexicon, next_r, er_compound_cache)?
            {
                return Ok(-1.2);
            }
        }
    }
    Ok(0.0)
}

fn slice_terms_from_syllable(
    base: &Candidate,
    start_syl: usize,
) -> Option<(Vec<String>, Vec<String>)> {
    let mut offset = 0_usize;
    let mut out_terms = Vec::new();
    let mut out_readings = Vec::new();
    for (term, reading) in base.terms.iter().zip(&base.term_pinyin) {
        let syls: Vec<&str> = reading.split_ascii_whitespace().collect();
        let end = offset + syls.len();
        if end <= start_syl {
            offset = end;
            continue;
        }
        if offset >= start_syl {
            out_terms.push(term.clone());
            out_readings.push(reading.clone());
        } else {
            let skip = start_syl - offset;
            let chars: Vec<char> = term.chars().collect();
            if chars.len() != syls.len() || skip >= chars.len() {
                return None;
            }
            if chars.len() - skip == 1 {
                out_terms.push(chars[skip].to_string());
                out_readings.push(syls[skip].to_owned());
            } else {
                for idx in skip..chars.len() {
                    out_terms.push(chars[idx].to_string());
                    out_readings.push(syls[idx].to_owned());
                }
            }
        }
        offset = end;
    }
    Some((out_terms, out_readings))
}

fn slice_terms_before_syllable(
    base: &Candidate,
    end_syl: usize,
) -> Option<(Vec<String>, Vec<String>)> {
    let mut offset = 0_usize;
    let mut out_terms = Vec::new();
    let mut out_readings = Vec::new();
    for (term, reading) in base.terms.iter().zip(&base.term_pinyin) {
        if offset >= end_syl {
            break;
        }
        let syls: Vec<&str> = reading.split_ascii_whitespace().collect();
        let end = offset + syls.len();
        if end <= end_syl {
            out_terms.push(term.clone());
            out_readings.push(reading.clone());
        } else {
            let keep = end_syl - offset;
            let chars: Vec<char> = term.chars().collect();
            if chars.len() != syls.len() || keep == 0 || keep >= chars.len() {
                return None;
            }
            let prefix_term: String = chars[..keep].iter().collect();
            let prefix_reading = syls[..keep].join(" ");
            out_terms.push(prefix_term);
            out_readings.push(prefix_reading);
        }
        offset = end;
    }
    Some((out_terms, out_readings))
}

#[allow(clippy::too_many_arguments)]
fn stage1_modal_merge_recall(
    req: &EngineRequest<'_>,
    min_syls: usize,
    syllables: usize,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32, bool)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
    two_syl_cache: &mut HashMap<String, Option<f32>>,
) -> io::Result<()> {
    // S1.2: Select up to 6 Primary bases deduplicated by first character so diverse prefixes
    // (e.g. `Primary #5 赶|模版吧|是|回家`) are repaired before 1-word substitution runs.
    let mut bases = Vec::<Candidate>::with_capacity(6);
    let mut seen_first = HashSet::<char>::new();
    let mut picked_indices = HashSet::<usize>::new();
    for (idx, (cand, source, _, _, _)) in pool.iter().enumerate() {
        if *source != CandidateSource::Primary {
            continue;
        }
        if let Some(first_ch) = cand.term.chars().next()
            && seen_first.insert(first_ch)
        {
            bases.push(cand.clone());
            picked_indices.insert(idx);
            if bases.len() >= 6 {
                break;
            }
        }
    }
    if bases.len() < 6 {
        for (idx, (cand, _, _, _, _)) in pool.iter().enumerate() {
            if picked_indices.insert(idx) {
                bases.push(cand.clone());
                if bases.len() >= 6 {
                    break;
                }
            }
        }
    }
    let mut inserted = 0_usize;
    'outer: for base in &bases {
        if base.terms.len() < 2 || base.terms.len() != base.term_pinyin.len() {
            continue;
        }
        // Pattern C (A1.2): sentence-tail 2-char dangling prep+pronoun word (e.g. `把我` -> `把握`)
        if syllables >= 4 {
            let last_idx = base.terms.len() - 1;
            let last_term = &base.terms[last_idx];
            let last_reading = &base.term_pinyin[last_idx];
            if is_dangling_prep_pronoun_word(last_term, last_reading)
                && trusted_two_syl_top_weight_cached(
                    req.lexicon,
                    last_reading,
                    2_500.0,
                    two_syl_cache,
                )?
                .is_some()
            {
                for entry in req.lexicon.query_dictionary_key(last_reading, 6)? {
                    if !entry.source_role.is_trusted()
                        || entry.weight < 2_500.0
                        || entry.term == *last_term
                        || entry.term.chars().count() != 2
                        || !entry.term.chars().all(han)
                        || is_dangling_prep_pronoun_word(&entry.term, last_reading)
                    {
                        continue;
                    }
                    let mut preview = String::with_capacity(base.term.len());
                    for t in &base.terms[..last_idx] {
                        preview.push_str(t);
                    }
                    preview.push_str(&entry.term);
                    if let Some(&existing_idx) = best_idx_by_term.get(&preview)
                        && pool[existing_idx].0.term_pinyin == base.term_pinyin
                    {
                        continue;
                    }
                    let mut new_terms = base.terms.clone();
                    new_terms[last_idx] = entry.term;
                    if let Ok(Some(rebuilt)) = req.lexicon.compose_selectable_path_with_min_syls(
                        &new_terms,
                        &base.term_pinyin,
                        min_syls,
                        STAGE1_RECALL_ONLY_MIN_WEIGHT,
                    ) {
                        insert_pool_cand(
                            req.lexicon,
                            req.raw_pinyin,
                            min_syls,
                            pool,
                            best_idx_by_term,
                            weight_cache,
                            rebuilt,
                            CandidateSource::Recall,
                            None,
                        )?;
                        inserted += 1;
                        if inserted >= 8 {
                            break 'outer;
                        }
                    }
                }
            }
        }
        for i in 0..(base.terms.len() - 1) {
            let is_last_pair = i + 1 == base.terms.len() - 1;
            let u = &base.terms[i];
            let v = &base.terms[i + 1];
            let u_syls: Vec<&str> = base.term_pinyin[i].split_ascii_whitespace().collect();
            let v_syls: Vec<&str> = base.term_pinyin[i + 1].split_ascii_whitespace().collect();

            // Pattern A: modal_clitic(1) + non_modal(1), OR sentence-tail dangling prep (`把/被/替/冲/拿`) + pronoun(1)
            if u_syls.len() == 1
                && v_syls.len() == 1
                && u.chars().count() == 1
                && v.chars().count() == 1
                && let (Some(u_ch), Some(v_ch)) = (u.chars().next(), v.chars().next())
                && ((is_clause_final_modal_clitic(u_ch) && !is_clause_final_modal_clitic(v_ch))
                    || (is_last_pair
                        && matches!(u_ch, '把' | '被' | '替' | '冲' | '拿')
                        && matches!(v_ch, '我' | '你' | '他' | '她' | '它')))
            {
                let is_dangling_prep_pair = is_last_pair
                    && !is_clause_final_modal_clitic(u_ch)
                    && matches!(u_ch, '把' | '被' | '替' | '冲' | '拿');
                let pair_reading = format!("{} {}", u_syls[0], v_syls[0]);
                let min_w = if is_last_pair && is_clause_final_modal_clitic(u_ch) {
                    400.0
                } else {
                    2_500.0
                };
                if trusted_two_syl_top_weight_cached(req.lexicon, &pair_reading, min_w, two_syl_cache)?
                    .is_some()
                {
                    for entry in req.lexicon.query_dictionary_key(&pair_reading, 6)? {
                        if !entry.source_role.is_trusted()
                            || entry.weight < min_w
                            || entry.term.chars().count() != 2
                            || !entry.term.chars().all(han)
                            || (is_dangling_prep_pair
                                && is_dangling_prep_pronoun_word(&entry.term, &pair_reading))
                        {
                            continue;
                        }
                        let mut preview = String::with_capacity(base.term.len());
                        for t in &base.terms[..i] {
                            preview.push_str(t);
                        }
                        preview.push_str(&entry.term);
                        for t in &base.terms[i + 2..] {
                            preview.push_str(t);
                        }
                        if best_idx_by_term.contains_key(&preview) {
                            continue;
                        }
                        let mut new_terms = Vec::with_capacity(base.terms.len() - 1);
                        let mut new_readings = Vec::with_capacity(base.term_pinyin.len() - 1);
                        new_terms.extend_from_slice(&base.terms[..i]);
                        new_readings.extend_from_slice(&base.term_pinyin[..i]);
                        new_terms.push(entry.term);
                        new_readings.push(pair_reading.clone());
                        new_terms.extend_from_slice(&base.terms[i + 2..]);
                        new_readings.extend_from_slice(&base.term_pinyin[i + 2..]);
                        if let Ok(Some(rebuilt)) = req.lexicon.compose_selectable_path_with_min_syls(
                            &new_terms,
                            &new_readings,
                            min_syls,
                            STAGE1_RECALL_ONLY_MIN_WEIGHT,
                        ) {
                            insert_pool_cand(
                                req.lexicon,
                                req.raw_pinyin,
                                min_syls,
                                pool,
                                best_idx_by_term,
                                weight_cache,
                                rebuilt,
                                CandidateSource::Recall,
                                None,
                            )?;
                            inserted += 1;
                            if inserted >= 8 {
                                break 'outer;
                            }
                        }
                    }
                }
            }
            // Pattern B: multi-char word ending in modal clitic (`啥吧|我`) at sentence tail, OR
            // >=3-char word swallowing the first syllable of a following 2-char word leaving residual `是/时/事`
            else if u_syls.len() >= 2
                && u.chars().count() == u_syls.len()
                && v_syls.len() == 1
                && v.chars().count() == 1
                && ((is_last_pair
                    && u.chars().next_back().is_some_and(is_clause_final_modal_clitic)
                    && v.chars().next().is_some_and(|c| !is_clause_final_modal_clitic(c)))
                    || (u_syls.len() >= 3 && matches!(v.as_str(), "是" | "时" | "事")))
            {
                let k = u_syls.len();
                let u_chars: Vec<char> = u.chars().collect();
                let head_term: String = u_chars[..k - 1].iter().collect();
                let head_reading = u_syls[..k - 1].join(" ");
                let pair_reading = format!("{} {}", u_syls[k - 1], v_syls[0]);
                let min_w = if is_last_pair { 400.0 } else { 2_500.0 };
                if trusted_two_syl_top_weight_cached(req.lexicon, &pair_reading, min_w, two_syl_cache)?
                    .is_some()
                {
                    for entry in req.lexicon.query_dictionary_key(&pair_reading, 4)? {
                        if !entry.source_role.is_trusted()
                            || entry.weight < min_w
                            || entry.term.chars().count() != 2
                            || !entry.term.chars().all(han)
                        {
                            continue;
                        }
                        let mut preview = String::with_capacity(base.term.len());
                        for t in &base.terms[..i] {
                            preview.push_str(t);
                        }
                        preview.push_str(&head_term);
                        preview.push_str(&entry.term);
                        for t in &base.terms[i + 2..] {
                            preview.push_str(t);
                        }
                        if best_idx_by_term.contains_key(&preview) {
                            continue;
                        }
                        let mut new_terms = Vec::with_capacity(base.terms.len());
                        let mut new_readings = Vec::with_capacity(base.term_pinyin.len());
                        new_terms.extend_from_slice(&base.terms[..i]);
                        new_readings.extend_from_slice(&base.term_pinyin[..i]);
                        new_terms.push(head_term.clone());
                        new_readings.push(head_reading.clone());
                        new_terms.push(entry.term);
                        new_readings.push(pair_reading.clone());
                        new_terms.extend_from_slice(&base.terms[i + 2..]);
                        new_readings.extend_from_slice(&base.term_pinyin[i + 2..]);
                        if let Ok(Some(rebuilt)) = req.lexicon.compose_selectable_path_with_min_syls(
                            &new_terms,
                            &new_readings,
                            min_syls,
                            STAGE1_RECALL_ONLY_MIN_WEIGHT,
                        ) {
                            insert_pool_cand(
                                req.lexicon,
                                req.raw_pinyin,
                                min_syls,
                                pool,
                                best_idx_by_term,
                                weight_cache,
                                rebuilt,
                                CandidateSource::Recall,
                                None,
                            )?;
                            inserted += 1;
                            if inserted >= 8 {
                                break 'outer;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stage1_verb_zai_locative_recall(
    req: &EngineRequest<'_>,
    min_syls: usize,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32, bool)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
    zai_word_cache: &mut HashMap<String, Vec<(String, f32)>>,
) -> io::Result<()> {
    let mut bases: Vec<Candidate> = pool.iter().take(4).map(|p| p.0.clone()).collect();
    let mut extra_indices: Vec<usize> = (4..pool.len())
        .filter(|&idx| {
            let (cand, src, _, _, _) = &pool[idx];
            matches!(
                *src,
                CandidateSource::Primary | CandidateSource::Guided | CandidateSource::Recall
            ) && !bases.iter().any(|b| b.term == cand.term)
        })
        .collect();
    extra_indices.sort_by(|&a, &b| {
        pool[b]
            .0
            .lexical_coverage
            .covered_syllables
            .cmp(&pool[a].0.lexical_coverage.covered_syllables)
            .then_with(|| pool[b].3.total_cmp(&pool[a].3))
            .then_with(|| a.cmp(&b))
    });
    for idx in extra_indices.into_iter().take(6) {
        bases.push(pool[idx].0.clone());
    }
    // Pass 1: Whole-word `<V>在` 2-char splice recall across ALL bases (including `Guided` bases)
    // first, so single-char substitutions on fragmented `pool[0]` cannot exhaust the recall budget
    // before clean high-coverage bases (`起|在|骏马|背上|...`) receive their `<V>在` splice.
    let mut vz_inserted = 0_usize;
    'vz_outer: for base in &bases {
        if base.terms.len() < 3 || base.terms.len() != base.term_pinyin.len() {
            continue;
        }
        let mut syl_offset = 0_usize;
        for i in 0..(base.terms.len() - 1) {
            let cur_syls = base.term_pinyin[i].split_ascii_whitespace().count();
            if cur_syls == 1
                && base.terms[i].chars().count() == 1
                && (base.terms[i + 1] == "在" || base.terms[i + 1].starts_with('在'))
                && base.term_pinyin[i + 1]
                    .split_ascii_whitespace()
                    .next()
                    == Some("zai")
                && has_locative_tail_after(&base.terms, i + 1)
            {
                let vz_words: Vec<String> =
                    trusted_verb_zai_words_cached(req.lexicon, &base.term_pinyin[i], zai_word_cache)?
                        .iter()
                        .take(6)
                        .map(|(w, _)| w.clone())
                        .collect();
                if !vz_words.is_empty()
                    && let (Some((pre_t_base, pre_r_base)), Some((suf_t_base, suf_r_base))) = (
                        slice_terms_before_syllable(base, syl_offset),
                        slice_terms_from_syllable(base, syl_offset + 2),
                    )
                {
                    let vz_reading = format!("{} zai", base.term_pinyin[i]);
                    for vz_word in vz_words {
                        let mut preview = String::with_capacity(base.term.len());
                        for t in &pre_t_base {
                            preview.push_str(t);
                        }
                        preview.push_str(&vz_word);
                        for t in &suf_t_base {
                            preview.push_str(t);
                        }
                        if best_idx_by_term.contains_key(&preview) {
                            continue;
                        }
                        let mut new_terms =
                            Vec::with_capacity(pre_t_base.len() + 1 + suf_t_base.len());
                        let mut new_readings =
                            Vec::with_capacity(pre_r_base.len() + 1 + suf_r_base.len());
                        new_terms.extend(pre_t_base.iter().cloned());
                        new_readings.extend(pre_r_base.iter().cloned());
                        new_terms.push(vz_word);
                        new_readings.push(vz_reading.clone());
                        new_terms.extend(suf_t_base.iter().cloned());
                        new_readings.extend(suf_r_base.iter().cloned());
                        if let Ok(Some(rebuilt)) =
                            req.lexicon.compose_selectable_path_with_min_syls(
                                &new_terms,
                                &new_readings,
                                min_syls,
                                STAGE1_RECALL_ONLY_MIN_WEIGHT,
                            )
                        {
                            insert_pool_cand(
                                req.lexicon,
                                req.raw_pinyin,
                                min_syls,
                                pool,
                                best_idx_by_term,
                                weight_cache,
                                rebuilt,
                                CandidateSource::Recall,
                                None,
                            )?;
                            vz_inserted += 1;
                            if vz_inserted >= 10 {
                                break 'vz_outer;
                            }
                        }
                    }
                }
            }
            syl_offset += cur_syls;
        }
    }

    // Pass 2: Single-char verb substitution recall before `在` (separate budget).
    let mut single_inserted = 0_usize;
    'single_outer: for base in bases.iter().take(4) {
        if base.terms.len() < 3 || base.terms.len() != base.term_pinyin.len() {
            continue;
        }
        for i in 0..(base.terms.len() - 1) {
            let cur_syls = base.term_pinyin[i].split_ascii_whitespace().count();
            if cur_syls == 1
                && base.terms[i].chars().count() == 1
                && (base.terms[i + 1] == "在" || base.terms[i + 1].starts_with('在'))
                && base.term_pinyin[i + 1]
                    .split_ascii_whitespace()
                    .next()
                    == Some("zai")
                && has_locative_tail_after(&base.terms, i + 1)
            {
                let alts = req.lexicon.query_dictionary_key(&base.term_pinyin[i], 12)?;
                let mut tried = 0_usize;
                for alt in alts {
                    if !alt.source_role.is_trusted()
                        || alt.term == base.terms[i]
                        || alt.term.chars().count() != 1
                        || !alt.term.chars().all(han)
                    {
                        continue;
                    }
                    tried += 1;
                    let mut preview = String::with_capacity(base.term.len());
                    for (slot, t) in base.terms.iter().enumerate() {
                        if slot == i {
                            preview.push_str(&alt.term);
                        } else {
                            preview.push_str(t);
                        }
                    }
                    if best_idx_by_term.contains_key(&preview) {
                        if tried >= 6 {
                            break;
                        }
                        continue;
                    }
                    let mut new_terms = base.terms.clone();
                    new_terms[i] = alt.term;
                    if let Ok(Some(rebuilt)) = req.lexicon.compose_selectable_path_with_min_syls(
                        &new_terms,
                        &base.term_pinyin,
                        min_syls,
                        STAGE1_RECALL_ONLY_MIN_WEIGHT,
                    ) {
                        insert_pool_cand(
                            req.lexicon,
                            req.raw_pinyin,
                            min_syls,
                            pool,
                            best_idx_by_term,
                            weight_cache,
                            rebuilt,
                            CandidateSource::Substitution,
                            None,
                        )?;
                        single_inserted += 1;
                        if single_inserted >= 6 {
                            break 'single_outer;
                        }
                    }
                    if tried >= 6 {
                        break;
                    }
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stage1_erhua_bridge_recall(
    req: &EngineRequest<'_>,
    min_syls: usize,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32, bool)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
    er_compound_cache: &mut HashMap<String, bool>,
) -> io::Result<()> {
    let bases: Vec<Candidate> = pool.iter().take(4).map(|p| p.0.clone()).collect();
    let mut inserted = 0_usize;
    'outer: for base in &bases {
        if base.terms.len() != base.term_pinyin.len() || base.terms.is_empty() {
            continue;
        }
        let flat_syls: Vec<&str> = base.pinyin.split_ascii_whitespace().collect();
        let flat_chars: Vec<char> = base.term.chars().collect();
        if flat_syls.len() != flat_chars.len() || flat_syls.len() < 3 {
            continue;
        }
        for k in 1..flat_syls.len() {
            if flat_syls[k] != "er" || !matches!(flat_chars[k], '而' | '二') {
                continue;
            }
            let prev_syl = flat_syls[k - 1];
            let prev_ch = flat_chars[k - 1];
            // Morphology guard: `*X子儿` is ungrammatical in standard Mandarin (`几把椅子而已`).
            if prev_ch == '子' {
                continue;
            }
            let is_aa_prev = k >= 2 && flat_chars[k - 2] == flat_chars[k - 1];
            let er_key = format!("{prev_syl} er");
            let trusted_er_entries: Vec<Candidate> = if req.lexicon.peek_top_weight(&er_key)?.is_some()
            {
                req.lexicon
                    .query_dictionary_key(&er_key, 8)?
                    .into_iter()
                    .filter(|e| {
                        e.source_role.is_trusted()
                            && e.term.chars().count() == 2
                            && e.term.ends_with('儿')
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let has_matching_er = trusted_er_entries.iter().any(|e| e.term.starts_with(prev_ch));
            if !is_aa_prev && trusted_er_entries.is_empty() {
                continue;
            }
            // Do not break high-weight `而/二` 2-char words (`而已/而且/而是/儿童/二十`) unless
            // the preceding syllable actually forms an attested erhua word or AA reduplication.
            if !is_aa_prev
                && !has_matching_er
                && k + 1 < flat_syls.len()
                && is_high_weight_non_erhua_er_compound(
                    req.lexicon,
                    flat_syls[k + 1],
                    er_compound_cache,
                )?
            {
                continue;
            }

            // Variant 1: [..., prefix(0..k), "儿", suffix(k+1..)]
            if let (Some((mut pre_t, mut pre_r)), Some((suf_t, suf_r))) = (
                slice_terms_before_syllable(base, k),
                slice_terms_from_syllable(base, k + 1),
            ) {
                pre_t.push("儿".to_owned());
                pre_r.push("er".to_owned());
                pre_t.extend(suf_t);
                pre_r.extend(suf_r);
                let preview = pre_t.concat();
                if !best_idx_by_term.contains_key(&preview)
                    && let Ok(Some(rebuilt)) =
                        req.lexicon.compose_selectable_path_with_min_syls(
                            &pre_t,
                            &pre_r,
                            min_syls,
                            STAGE1_RECALL_ONLY_MIN_WEIGHT,
                        )
                {
                    insert_pool_cand(
                        req.lexicon,
                        req.raw_pinyin,
                        min_syls,
                        pool,
                        best_idx_by_term,
                        weight_cache,
                        rebuilt,
                        CandidateSource::Recall,
                        None,
                    )?;
                    inserted += 1;
                    if inserted >= 4 {
                        break 'outer;
                    }
                }
            }

            // Variant 2: [..., prefix(0..k-1), "X儿", suffix(k+1..)]
            let matching_er = trusted_er_entries
                .iter()
                .find(|e| e.term.starts_with(prev_ch))
                .or_else(|| trusted_er_entries.first());
            if let Some(er_entry) = matching_er
                && let (Some((mut pre_t, mut pre_r)), Some((suf_t, suf_r))) = (
                    slice_terms_before_syllable(base, k - 1),
                    slice_terms_from_syllable(base, k + 1),
                )
            {
                pre_t.push(er_entry.term.clone());
                pre_r.push(er_key.clone());
                pre_t.extend(suf_t);
                pre_r.extend(suf_r);
                let preview = pre_t.concat();
                if !best_idx_by_term.contains_key(&preview)
                    && let Ok(Some(rebuilt)) =
                        req.lexicon.compose_selectable_path_with_min_syls(
                            &pre_t,
                            &pre_r,
                            min_syls,
                            STAGE1_RECALL_ONLY_MIN_WEIGHT,
                        )
                {
                    insert_pool_cand(
                        req.lexicon,
                        req.raw_pinyin,
                        min_syls,
                        pool,
                        best_idx_by_term,
                        weight_cache,
                        rebuilt,
                        CandidateSource::Recall,
                        None,
                    )?;
                    inserted += 1;
                    if inserted >= 4 {
                        break 'outer;
                    }
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stage1_cross_commit_prefix_bridge(
    req: &EngineRequest<'_>,
    combined_ctx: &str,
    primary_syls: &[String],
    min_syls: usize,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32, bool)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
) -> io::Result<Vec<(String, f32)>> {
    let mut rev_han = combined_ctx.chars().rev().take_while(|&c| han(c));
    let Some(c_last) = rev_han.next() else {
        return Ok(Vec::new());
    };
    if is_clause_final_modal_clitic(c_last) {
        return Ok(Vec::new());
    }
    let c_prev = rev_han.next();
    let allow_m1 = c_prev.is_none_or(|cp| !req.hybrid_lm.is_locked_char_pair(cp, c_last));

    let (last_readings, last_cnt) = req.lexicon.top_trusted_readings_for_char(c_last)?;
    let last_lim = last_cnt.min(2);
    if last_lim == 0 {
        return Ok(Vec::new());
    }
    let prev_readings_opt = if let Some(cp) = c_prev {
        let (r, cnt) = req.lexicon.top_trusted_readings_for_char(cp)?;
        let lim = cnt.min(2);
        (lim > 0).then_some((cp, r, lim))
    } else {
        None
    };

    let head_p2 = (primary_syls.len() >= 2).then(|| primary_syls[..2].join(" "));
    let head_p3 = (primary_syls.len() >= 3).then(|| primary_syls[..3].join(" "));

    let mut matched_heads = HashMap::<String, (usize, f32)>::new();
    let mut probe = |ctx_suffix: &str, ctx_py: &str, head_py: &str, m: usize, p: usize| -> io::Result<()> {
        let min_w = if m + p == 3 { 1_200.0 } else { 400.0 };
        let bridge_key = format!("{ctx_py} {head_py}");
        let Some((top_w, _)) = req.lexicon.peek_top_weight(&bridge_key)? else {
            return Ok(());
        };
        if top_w < min_w {
            return Ok(());
        }
        for entry in req.lexicon.query_dictionary_key(&bridge_key, 8)? {
            if !entry.source_role.is_trusted()
                || entry.weight < min_w
                || entry.term.chars().count() != m + p
            {
                continue;
            }
            if let Some(rest) = entry.term.strip_prefix(ctx_suffix)
                && rest.chars().count() == p
                && rest.chars().all(han)
            {
                matched_heads
                    .entry(rest.to_owned())
                    .and_modify(|(_, w)| *w = w.max(entry.weight))
                    .or_insert((p, entry.weight));
            }
        }
        Ok(())
    };

    if allow_m1 {
        let mut suffix_buf = [0_u8; 4];
        let ctx_suffix: &str = c_last.encode_utf8(&mut suffix_buf);
        for &(r_last, _) in &last_readings[..last_lim] {
            if let Some(hp2) = head_p2.as_deref() {
                probe(ctx_suffix, r_last, hp2, 1, 2)?;
            }
            if let Some(hp3) = head_p3.as_deref() {
                probe(ctx_suffix, r_last, hp3, 1, 3)?;
            }
        }
    }
    if let Some((cp, prev_readings, prev_lim)) = prev_readings_opt
        && let Some(hp2) = head_p2.as_deref()
    {
        let mut ctx_suffix = String::with_capacity(8);
        ctx_suffix.push(cp);
        ctx_suffix.push(c_last);
        for &(r_prev, _) in &prev_readings[..prev_lim] {
            for &(r_last, _) in &last_readings[..last_lim] {
                let ctx_py = format!("{r_prev} {r_last}");
                probe(&ctx_suffix, &ctx_py, hp2, 2, 2)?;
            }
        }
    }

    if matched_heads.is_empty() {
        return Ok(Vec::new());
    }

    let mut ordered_heads: Vec<(String, usize, f32)> = matched_heads
        .into_iter()
        .map(|(head, (p, w))| (head, p, w))
        .collect();
    ordered_heads.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

    let bases: Vec<Candidate> = pool.iter().take(3).map(|p| p.0.clone()).collect();
    let mut inserted = 0_usize;
    'bridge_outer: for (head, p, _) in &ordered_heads {
        let p = *p;
        let head_reading = primary_syls[..p].join(" ");
        let head_chars: Vec<String> = head.chars().map(|c| c.to_string()).collect();
        let head_char_readings: Vec<String> = primary_syls[..p].to_vec();

        if p == primary_syls.len() {
            if best_idx_by_term.contains_key(head) {
                continue;
            }
            let built = req
                .lexicon
                .compose_selectable_path_with_min_syls(
                    std::slice::from_ref(head),
                    std::slice::from_ref(&head_reading),
                    min_syls,
                    STAGE1_RECALL_ONLY_MIN_WEIGHT,
                )?
                .or(req.lexicon.compose_selectable_path_with_min_syls(
                    &head_chars,
                    &head_char_readings,
                    min_syls,
                    STAGE1_RECALL_ONLY_MIN_WEIGHT,
                )?);
            if let Some(rebuilt) = built {
                insert_pool_cand(
                    req.lexicon,
                    req.raw_pinyin,
                    min_syls,
                    pool,
                    best_idx_by_term,
                    weight_cache,
                    rebuilt,
                    CandidateSource::Recall,
                    None,
                )?;
                inserted += 1;
                if inserted >= 4 {
                    break 'bridge_outer;
                }
            }
            continue;
        }

        for base in &bases {
            let base_syls: Vec<&str> = base.pinyin.split_ascii_whitespace().collect();
            if base_syls.len() < p
                || !base_syls[..p]
                    .iter()
                    .zip(&primary_syls[..p])
                    .all(|(a, b)| *a == b.as_str())
            {
                continue;
            }
            let Some((tail_terms, tail_readings)) = slice_terms_from_syllable(base, p) else {
                continue;
            };
            let mut preview = String::with_capacity(base.term.len());
            preview.push_str(head);
            for t in &tail_terms {
                preview.push_str(t);
            }
            if best_idx_by_term.contains_key(&preview) {
                continue;
            }
            let mut whole_t = Vec::with_capacity(1 + tail_terms.len());
            let mut whole_r = Vec::with_capacity(1 + tail_readings.len());
            whole_t.push(head.clone());
            whole_r.push(head_reading.clone());
            whole_t.extend(tail_terms.iter().cloned());
            whole_r.extend(tail_readings.iter().cloned());
            let mut built = req.lexicon.compose_selectable_path_with_min_syls(
                &whole_t,
                &whole_r,
                min_syls,
                STAGE1_RECALL_ONLY_MIN_WEIGHT,
            )?;
            if built.is_none() {
                let mut split_t = Vec::with_capacity(head_chars.len() + tail_terms.len());
                let mut split_r = Vec::with_capacity(head_char_readings.len() + tail_readings.len());
                split_t.extend(head_chars.iter().cloned());
                split_r.extend(head_char_readings.iter().cloned());
                split_t.extend(tail_terms);
                split_r.extend(tail_readings);
                built = req.lexicon.compose_selectable_path_with_min_syls(
                    &split_t,
                    &split_r,
                    min_syls,
                    STAGE1_RECALL_ONLY_MIN_WEIGHT,
                )?;
            }
            if let Some(rebuilt) = built {
                insert_pool_cand(
                    req.lexicon,
                    req.raw_pinyin,
                    min_syls,
                    pool,
                    best_idx_by_term,
                    weight_cache,
                    rebuilt,
                    CandidateSource::Recall,
                    None,
                )?;
                inserted += 1;
                if inserted >= 4 {
                    break 'bridge_outer;
                }
            }
        }
    }

    Ok(ordered_heads.into_iter().map(|(h, _, w)| (h, w)).collect())
}

fn rank0_has_function_glue_word(cand: &Candidate) -> bool {
    cand.terms.iter().zip(&cand.term_pinyin).any(|(term, reading)| {
        if term.chars().count() != 2 || reading.split_ascii_whitespace().count() != 2 {
            return false;
        }
        let mut chars = term.chars();
        let (Some(c0), Some(c1)) = (chars.next(), chars.next()) else {
            return false;
        };
        if matches!(c0, '那' | '哪') && matches!(c1, '我' | '你' | '他' | '她' | '它' | '咱' | '谁') {
            return true;
        }
        is_clause_final_modal_clitic(c0)
            || is_clause_final_modal_clitic(c1)
            || matches!(
                c0,
                '把' | '拿' | '给' | '替' | '跟' | '冲' | '往' | '朝' | '连' | '非' | '越'
            )
            || matches!(
                c1,
                '我' | '你' | '他' | '她' | '它' | '的' | '了' | '着' | '过' | '都' | '也' | '就' | '而'
            )
    })
}

fn has_cross_commit_disposal_np(combined_ctx: &str) -> bool {
    let mut tail_rev = Vec::with_capacity(16);
    for ch in combined_ctx.chars().rev() {
        if !han(ch) {
            break;
        }
        tail_rev.push(ch);
        if tail_rev.len() >= 16 {
            break;
        }
    }
    if tail_rev.len() < 2 {
        return false;
    }
    // `tail_rev` is reversed: index `0` is the last char before the cursor.
    // Find the nearest `'把'` or `'将'`; the characters before it in `tail_rev` are the patient NP.
    let Some(ba_dist) = tail_rev.iter().position(|&ch| matches!(ch, '把' | '将')) else {
        return false;
    };
    if !(1..=6).contains(&ba_dist) {
        return false;
    }
    !tail_rev[..ba_dist]
        .iter()
        .any(|&ch| matches!(ch, '好' | '完' | '了' | '过' | '掉'))
}

/// SA-07b cross-commit `F2b` disposal-resultative prior (`+1.80` nats):
/// complements in-pinyin `monotonic_construction_bonus` when `"把/将 + NP(1..=6)"` was already
/// committed in `combined_ctx` and the user now types a 2-syllable `V好` predicate.
fn cross_commit_disposal_resultative_bonus(term: &str) -> f32 {
    let mut chars = term.chars();
    let (Some(c0), Some(c1), None) = (chars.next(), chars.next(), chars.next()) else {
        return 0.0;
    };
    if c1 != '好' || !han(c0) {
        return 0.0;
    }
    if matches!(
        c0,
        '正' | '恰'
            | '只'
            | '幸'
            | '还'
            | '最'
            | '刚'
            | '挺'
            | '蛮'
            | '太'
            | '真'
            | '很'
            | '更'
            | '不'
            | '没'
            | '多'
            | '友'
            | '美'
            | '良'
            | '完'
            | '利'
            | '爱'
            | '偏'
            | '嗜'
            | '三'
            | '上'
            | '大'
            | '绝'
            | '极'
    ) {
        return 0.0;
    }
    1.80
}

fn soft_exact_yield_margin(base_margin: f32, soft_weight: f32) -> f32 {
    let s = soft_weight.clamp(0.35, 1.0);
    base_margin + 2.5 * (1.0 - s)
}

fn soft_exact_lexicon_margin(soft_weight: f32) -> f32 {
    let s = soft_weight.clamp(0.35, 1.0);
    2.0 + 1.5 * ((1.0 - s) / 0.65)
}

fn is_non_content_function_char(ch: char) -> bool {
    matches!(
        ch,
        '的' | '了'
            | '在'
            | '是'
            | '我'
            | '你'
            | '他'
            | '她'
            | '它'
            | '不'
            | '没'
            | '就'
            | '也'
            | '都'
            | '把'
            | '被'
            | '给'
            | '到'
            | '向'
            | '从'
            | '和'
            | '与'
            | '或'
            | '而'
            | '但'
            | '着'
            | '过'
            | '呢'
            | '吧'
            | '吗'
            | '啊'
            | '呀'
            | '啦'
            | '哦'
            | '这'
            | '那'
            | '哪'
            | '一'
    )
}

/// Returns `true` when `(term, reading)` is a 2-character, 2-syllable Han content word
/// eligible for bounded subword personalization (excluding pronouns, modal/structural particles,
/// demonstratives, and closed-class function words).
#[must_use]
pub fn is_subword_personalizable_2c(term: &str, reading: &str) -> bool {
    let mut chars = term.chars();
    let (Some(c0), Some(c1), None) = (chars.next(), chars.next(), chars.next()) else {
        return false;
    };
    if !han(c0) || !han(c1) || reading.split_ascii_whitespace().count() != 2 {
        return false;
    }
    let is_pronoun_or_particle = |c: char| {
        matches!(
            c,
            '的' | '地'
                | '得'
                | '了'
                | '着'
                | '过'
                | '呢'
                | '吧'
                | '吗'
                | '啊'
                | '呀'
                | '啦'
                | '哦'
                | '嘛'
                | '哈'
                | '哇'
                | '哟'
                | '我'
                | '你'
                | '您'
                | '他'
                | '她'
                | '它'
                | '咱'
                | '谁'
                | '们'
        )
    };
    if is_pronoun_or_particle(c0) || is_pronoun_or_particle(c1) {
        return false;
    }
    if is_non_content_function_char(c0) && is_non_content_function_char(c1) {
        return false;
    }
    if matches!(c0, '这' | '那' | '哪') {
        return false;
    }
    if c0 == '一'
        && matches!(
            c1,
            '个' | '些'
                | '下'
                | '点'
                | '种'
                | '次'
                | '直'
                | '样'
                | '定'
                | '起'
                | '般'
                | '会'
                | '共'
                | '切'
        )
    {
        return false;
    }
    !matches!(
        term,
        "因为"
            | "所以"
            | "但是"
            | "如果"
            | "虽然"
            | "还是"
            | "已经"
            | "怎么"
            | "什么"
            | "可以"
            | "能够"
            | "应该"
            | "需要"
            | "可能"
            | "然后"
            | "而且"
            | "或者"
            | "以及"
            | "关于"
            | "对于"
            | "通过"
            | "根据"
            | "按照"
            | "为了"
            | "除了"
            | "只要"
            | "只有"
            | "不过"
            | "其实"
            | "只是"
            | "甚至"
            | "于是"
            | "因此"
            | "否则"
            | "另外"
            | "此外"
            | "比如"
            | "例如"
            | "还有"
            | "并且"
            | "自己"
            | "大家"
            | "别人"
            | "人家"
    )
}

fn merges_bound_singletons_into_trusted_2c(
    merged: &Candidate,
    split: &Candidate,
    lexicon: &Lexicon,
) -> io::Result<bool> {
    if merged.term != split.term
        || merged.pinyin != split.pinyin
        || merged.terms.len() >= split.terms.len()
        || merged.terms.len() != merged.term_pinyin.len()
        || split.terms.len() != split.term_pinyin.len()
        || merged.lexical_coverage.covered_syllables
            < split.lexical_coverage.covered_syllables + 2
    {
        return Ok(false);
    }
    let mut split_idx = 0_usize;
    let mut merged_pair_count = 0_usize;
    for (m_term, m_py) in merged.terms.iter().zip(&merged.term_pinyin) {
        if split_idx >= split.terms.len() {
            return Ok(false);
        }
        if split.terms[split_idx] == *m_term && split.term_pinyin[split_idx] == *m_py {
            split_idx += 1;
            continue;
        }
        if split_idx + 1 >= split.terms.len() {
            return Ok(false);
        }
        let mut chars = m_term.chars();
        let (Some(c0), Some(c1), None) = (chars.next(), chars.next(), chars.next()) else {
            return Ok(false);
        };
        if split.terms[split_idx].chars().count() != 1
            || split.terms[split_idx + 1].chars().count() != 1
            || split.term_pinyin[split_idx].split_ascii_whitespace().count() != 1
            || split.term_pinyin[split_idx + 1]
                .split_ascii_whitespace()
                .count()
                != 1
        {
            return Ok(false);
        }
        let mut joined_term =
            String::with_capacity(split.terms[split_idx].len() + split.terms[split_idx + 1].len());
        joined_term.push_str(&split.terms[split_idx]);
        joined_term.push_str(&split.terms[split_idx + 1]);
        if joined_term != *m_term {
            return Ok(false);
        }
        let mut joined_py = String::with_capacity(
            split.term_pinyin[split_idx].len() + 1 + split.term_pinyin[split_idx + 1].len(),
        );
        joined_py.push_str(&split.term_pinyin[split_idx]);
        joined_py.push(' ');
        joined_py.push_str(&split.term_pinyin[split_idx + 1]);
        if joined_py != *m_py {
            return Ok(false);
        }
        if is_non_content_function_char(c0) || is_non_content_function_char(c1) {
            return Ok(false);
        }
        if !is_bound_han(c0) && !is_bound_han(c1) {
            return Ok(false);
        }
        if !lexicon
            .trusted_term_weight(m_term, m_py)?
            .is_some_and(|w| w >= 5_000.0)
        {
            return Ok(false);
        }
        merged_pair_count += 1;
        split_idx += 2;
    }
    Ok(split_idx == split.terms.len() && merged_pair_count > 0)
}

/// When `a` and `b` have identical segmentation length and differ in strictly one `>= 2`-syllable
/// slot, returns that differing slot's syllable count; otherwise `None`.
fn single_differing_multi_syllable_slot_syls(a: &Candidate, b: &Candidate) -> Option<usize> {
    if a.terms.len() != b.terms.len()
        || a.terms.len() != a.term_pinyin.len()
        || b.terms.len() != b.term_pinyin.len()
    {
        return None;
    }
    let mut diff_slot = None;
    for (idx, (ta, tb)) in a.terms.iter().zip(&b.terms).enumerate() {
        if ta != tb {
            if diff_slot.is_some() {
                return None;
            }
            diff_slot = Some(idx);
        }
    }
    let idx = diff_slot?;
    let syls = a.term_pinyin[idx].split_ascii_whitespace().count();
    (syls >= 2).then_some(syls)
}

#[allow(clippy::too_many_arguments)]
fn insert_pool_cand(
    lexicon: &Lexicon,
    raw_pinyin: &str,
    min_syls: usize,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32, bool)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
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
    let lex_score = match representation_score_cached(lexicon, &cand, min_syls, weight_cache)? {
        Some(score) => score,
        None if source == CandidateSource::Primary && primary_rank.is_some() => {
            (cand.base_log_score() as f32).clamp(-50.0, 50.0)
        }
        None => return Ok(()),
    };
    if let Some(&existing_idx) = best_idx_by_term.get(&cand.term) {
        let keep_rank = pool[existing_idx].2.or(primary_rank);
        let keep_source = if pool[existing_idx].1 == CandidateSource::Primary
            || source == CandidateSource::Primary
        {
            CandidateSource::Primary
        } else {
            pool[existing_idx].1
        };
        // SA-07 Canonical Trusted Whole-Word Representation Invariant:
        // 1. A fragmented `1+1` composition must never overwrite a `Trusted` whole-word entry's
        //    true lexical score and segmentation (`terms`).
        // 2. A later-arriving `Trusted` whole-word entry reclaims the canonical slot from any
        //    earlier non-trusted or fragmented representation.
        // 3. When replacing a representation (e.g. a `RecallOnly` whole entry overtaken by a
        //    higher-scoring split), `has_whole_entry` and `lexical_coverage` stay strictly paired
        //    with the winning representation — never OR'd across segmentations.
        let existing_is_trusted_whole =
            pool[existing_idx].4 && pool[existing_idx].0.source_role.is_trusted();
        let cand_is_trusted_whole = cand_is_whole && cand.source_role.is_trusted();
        let existing_syls = pool[existing_idx]
            .0
            .pinyin
            .split_ascii_whitespace()
            .count();
        let cand_all_singles = cand.terms.iter().all(|t| t.chars().count() == 1);
        let protect_existing_whole = existing_is_trusted_whole
            && !cand_is_trusted_whole
            && (existing_syls <= 2 || cand_all_singles || pool[existing_idx].3 >= lex_score);
        let cand_reclaims_whole = cand_is_trusted_whole
            && !existing_is_trusted_whole
            && (cand.pinyin.split_ascii_whitespace().count() <= 2
                || pool[existing_idx].0.terms.iter().all(|t| t.chars().count() == 1)
                || lex_score >= pool[existing_idx].3);
        let cand_merges_bound = !pool[existing_idx].4
            && !cand_is_whole
            && (pool[existing_idx].3 - lex_score).abs() <= 2.5
            && merges_bound_singletons_into_trusted_2c(&cand, &pool[existing_idx].0, lexicon)?;
        let existing_merges_bound = !pool[existing_idx].4
            && !cand_is_whole
            && !cand_merges_bound
            && (lex_score - pool[existing_idx].3).abs() <= 2.5
            && merges_bound_singletons_into_trusted_2c(&pool[existing_idx].0, &cand, lexicon)?;
        let same_py_full_cov = !pool[existing_idx].4
            && !cand_is_whole
            && existing_syls >= 4
            && cand.pinyin == pool[existing_idx].0.pinyin;
        let cand_full_cov_upgrade = same_py_full_cov
            && cand.source_role.is_trusted()
            && cand.lexical_coverage.covered_syllables == existing_syls
            && pool[existing_idx].0.lexical_coverage.covered_syllables == 0
            && cand.terms.len() < pool[existing_idx].0.terms.len()
            && pool[existing_idx].3 - lex_score <= 3.0;
        let existing_full_cov_protect = same_py_full_cov
            && pool[existing_idx].0.source_role.is_trusted()
            && pool[existing_idx].0.lexical_coverage.covered_syllables == existing_syls
            && cand.lexical_coverage.covered_syllables == 0
            && pool[existing_idx].0.terms.len() < cand.terms.len()
            && lex_score - pool[existing_idx].3 <= 3.0;
        let same_py_multi = !pool[existing_idx].4
            && !cand_is_whole
            && existing_syls >= 7
            && cand.pinyin == pool[existing_idx].0.pinyin;
        let cand_higher_cov = same_py_multi
            && cand.lexical_coverage.covered_syllables
                >= pool[existing_idx].0.lexical_coverage.covered_syllables + 3
            && cand.terms.len() + 2 <= pool[existing_idx].0.terms.len()
            && pool[existing_idx].3 - lex_score <= 4.5;
        let existing_higher_cov = same_py_multi
            && pool[existing_idx].0.lexical_coverage.covered_syllables
                >= cand.lexical_coverage.covered_syllables + 3
            && pool[existing_idx].0.terms.len() + 2 <= cand.terms.len()
            && lex_score - pool[existing_idx].3 <= 4.5;
        let allow_replace_repr = if protect_existing_whole {
            false
        } else if cand_reclaims_whole
            || cand_merges_bound
            || cand_full_cov_upgrade
            || cand_higher_cov
        {
            true
        } else if existing_merges_bound || existing_full_cov_protect || existing_higher_cov {
            false
        } else {
            lex_score > pool[existing_idx].3
        };
        if allow_replace_repr {
            let merged_lex = if cand_merges_bound || cand_full_cov_upgrade {
                lex_score
            } else if cand_higher_cov {
                lex_score.max(pool[existing_idx].3)
            } else {
                lex_score
            };
            pool[existing_idx] = (cand, keep_source, keep_rank, merged_lex, cand_is_whole);
        } else {
            if existing_higher_cov && !existing_merges_bound {
                pool[existing_idx].3 = pool[existing_idx].3.max(lex_score);
            }
            pool[existing_idx].1 = keep_source;
            pool[existing_idx].2 = keep_rank;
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

const SPOKEN_RECALL_MAX_PER_SPAN: usize = 2;
const SPOKEN_RECALL_MAX_TOTAL: usize = 8;
const SPOKEN_VO_RECALL_MAX_TOTAL: usize = 6;
const SPOKEN_PHRASE_SPAN_MAX_BONUS: f32 = 2.2;
const SPOKEN_PHRASE_LONG_SPAN_MAX_BONUS: f32 = 3.2;
const SPOKEN_PHRASE_FRAG_LONG_SPAN_MAX_BONUS: f32 = 5.5;
const SPOKEN_PHRASE_TOTAL_MAX_BONUS: f32 = 6.0;
const SPOKEN_PHRASE_COLD_FORMAL_WEIGHT: f32 = 35_000.0;
const SPOKEN_PARITY_MIN_LLR: f32 = 0.8;
const SPOKEN_PARITY_FORMAL_WEIGHT: f32 = 15_000.0;
const SPOKEN_PARITY_CTX_FORMAL_WEIGHT: f32 = 25_000.0;
const SPOKEN_PARITY_MAX_BONUS: f32 = 3.5;
const SPOKEN_PARITY_FRAG_LONG_MAX_BONUS: f32 = 4.5;
const SPOKEN_VO_SPLIT_PARITY_MAX_BONUS: f32 = 6.0;
const SPOKEN_LOW_WEIGHT_WHOLE_THRESHOLD: f32 = 5_000.0;
const SPOKEN_LOW_WEIGHT_FRAG_LONG_THRESHOLD: f32 = 35_000.0;
const SPOKEN_LOW_WEIGHT_TOP_CAP: f32 = 30_000.0;
const SPOKEN_LOW_WEIGHT_PARITY_MAX: f32 = 2.4;
const SPOKEN_LOW_WEIGHT_FRAG_LONG_PARITY_MAX: f32 = 3.8;
const SPOKEN_PHRASE_VO_COMBINED_CAP: f32 = 7.0;
const SPOKEN_TOTAL_MAX_BONUS: f32 = 11.0;
const SPOKEN_PRIORITY_NEURAL_MAX: usize = 1;

#[derive(Clone, Debug)]
struct SpokenPinyinScan {
    /// Active `(start, span_len, span_reading)` ordered longest-span-first `(2..=6.min(len)).rev()`
    /// where `scorer.has_reading(&span_reading)` returned `true`.
    active_phrase_spans: Vec<(usize, usize, String)>,
    /// Precomputed non-slang separable `(i, j, SeparableVoHit)` pairs for this unique pinyin
    /// segmentation (eliminating all per-candidate binary searches on the 50-candidate loop).
    active_vo_pairs: Vec<(usize, usize, spoken_collocations::SeparableVoHit)>,
}

fn scan_spoken_pinyin(
    scorer: &dyn spoken_collocations::SpokenCollocationScorer,
    pinyin: &str,
) -> SpokenPinyinScan {
    let syls: Vec<&str> = pinyin.split_ascii_whitespace().collect();
    let len = syls.len();
    let mut active_phrase_spans = Vec::new();
    if len >= 2 {
        let mut reading_buf = String::with_capacity(48);
        for span_len in (2..=len.min(6)).rev() {
            for start in 0..=len - span_len {
                reading_buf.clear();
                for (idx, s) in syls[start..start + span_len].iter().enumerate() {
                    if idx > 0 {
                        reading_buf.push(' ');
                    }
                    reading_buf.push_str(s);
                }
                if scorer.has_reading(&reading_buf) {
                    active_phrase_spans.push((start, span_len, reading_buf.clone()));
                }
            }
        }
    }
    let mut active_vo_pairs = Vec::new();
    if len >= 3 {
        scorer.collect_vo_pairs_for_syls(&syls, &mut active_vo_pairs);
    }
    SpokenPinyinScan {
        active_phrase_spans,
        active_vo_pairs,
    }
}

fn get_or_scan_spoken_pinyin<'a>(
    scorer: &dyn spoken_collocations::SpokenCollocationScorer,
    pinyin: &str,
    cache: &'a mut HashMap<String, SpokenPinyinScan>,
) -> &'a SpokenPinyinScan {
    if !cache.contains_key(pinyin) {
        let scan = scan_spoken_pinyin(scorer, pinyin);
        cache.insert(pinyin.to_owned(), scan);
    }
    &cache[pinyin]
}

fn fill_candidate_char_map(
    cand: &Candidate,
    flat_chars: &mut Vec<char>,
    flat_term_ids: &mut Vec<usize>,
    term_syl_counts: &mut Vec<usize>,
) -> bool {
    flat_chars.clear();
    flat_term_ids.clear();
    term_syl_counts.clear();
    if cand.terms.len() != cand.term_pinyin.len() || cand.terms.is_empty() {
        return false;
    }
    for (term_idx, (term, reading)) in cand.terms.iter().zip(&cand.term_pinyin).enumerate() {
        let char_start = flat_chars.len();
        flat_chars.extend(term.chars());
        let char_cnt = flat_chars.len() - char_start;
        let syl_cnt = reading.split_ascii_whitespace().count();
        if char_cnt != syl_cnt || char_cnt == 0 {
            return false;
        }
        term_syl_counts.push(syl_cnt);
        for _ in 0..char_cnt {
            flat_term_ids.push(term_idx);
        }
    }
    true
}

fn flatten_candidate_chars_and_syls(cand: &Candidate) -> Option<(Vec<char>, Vec<String>, Vec<usize>)> {
    if cand.terms.len() != cand.term_pinyin.len() || cand.terms.is_empty() {
        return None;
    }
    let mut flat_chars = Vec::new();
    let mut flat_syls = Vec::new();
    let mut term_ids = Vec::new();
    for (term_idx, (term, reading)) in cand.terms.iter().zip(&cand.term_pinyin).enumerate() {
        let chars: Vec<char> = term.chars().collect();
        let syls: Vec<&str> = reading.split_ascii_whitespace().collect();
        if chars.len() != syls.len() || chars.is_empty() {
            return None;
        }
        flat_chars.extend(chars);
        for s in syls {
            flat_syls.push(s.to_owned());
            term_ids.push(term_idx);
        }
    }
    Some((flat_chars, flat_syls, term_ids))
}

fn slice_terms_before_syllable_single_safe(
    base: &Candidate,
    end_syl: usize,
) -> Option<(Vec<String>, Vec<String>)> {
    let mut offset = 0_usize;
    let mut out_terms = Vec::new();
    let mut out_readings = Vec::new();
    for (term, reading) in base.terms.iter().zip(&base.term_pinyin) {
        if offset >= end_syl {
            break;
        }
        let syls: Vec<&str> = reading.split_ascii_whitespace().collect();
        let end = offset + syls.len();
        if end <= end_syl {
            out_terms.push(term.clone());
            out_readings.push(reading.clone());
        } else {
            let keep = end_syl - offset;
            let chars: Vec<char> = term.chars().collect();
            if chars.len() != syls.len() || keep == 0 || keep >= chars.len() {
                return None;
            }
            for idx in 0..keep {
                out_terms.push(chars[idx].to_string());
                out_readings.push(syls[idx].to_owned());
            }
        }
        offset = end;
    }
    Some((out_terms, out_readings))
}

fn select_spoken_recall_bases(
    pool: &[(Candidate, CandidateSource, Option<usize>, f32, bool)],
) -> Vec<Candidate> {
    let mut bases = Vec::<Candidate>::with_capacity(2);
    let Some((first, _, _, _, _)) = pool.first() else {
        return bases;
    };
    bases.push(first.clone());
    let first_py = first.pinyin.as_str();
    // Up to 1 base with a distinct syllable segmentation (prefer Guided).
    if let Some((second, _, _, _, _)) = pool
        .iter()
        .skip(1)
        .find(|(c, src, _, _, _)| *src == CandidateSource::Guided && c.pinyin != first_py)
        .or_else(|| pool.iter().skip(1).find(|(c, _, _, _, _)| c.pinyin != first_py))
    {
        bases.push(second.clone());
        return bases;
    }
    // Otherwise up to 1 same-pinyin base with a distinct surface term (highest primary/lexical rank).
    let best_same_py = pool
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, (c, _, _, _, _))| {
            c.pinyin == first_py && !bases.iter().any(|b| b.term == c.term)
        })
        .min_by(|&(ia, a), &(ib, b)| {
            let pa = a.2.unwrap_or(usize::MAX);
            let pb = b.2.unwrap_or(usize::MAX);
            pa.cmp(&pb)
                .then_with(|| b.3.total_cmp(&a.3))
                .then_with(|| ia.cmp(&ib))
        });
    if let Some((_, (cand, _, _, _, _))) = best_same_py
        && bases.len() < 2
    {
        bases.push(cand.clone());
    }
    bases
}

fn cached_span_peek_top_weight(
    lexicon: &Lexicon,
    reading: &str,
    cache: &mut HashMap<String, Option<f32>>,
) -> io::Result<Option<f32>> {
    if let Some(&cached) = cache.get(reading) {
        return Ok(cached);
    }
    let fetched = lexicon.peek_top_weight(reading)?.map(|(w, _)| w);
    cache.insert(reading.to_owned(), fetched);
    Ok(fetched)
}

fn cached_span_top_entries<'a>(
    lexicon: &Lexicon,
    reading: &str,
    cache: &'a mut HashMap<String, Vec<(f32, String)>>,
) -> io::Result<&'a [(f32, String)]> {
    if !cache.contains_key(reading) {
        let entries = lexicon
            .query_dictionary_key(reading, 2)?
            .into_iter()
            .map(|c| (c.weight, c.term))
            .collect();
        cache.insert(reading.to_owned(), entries);
    }
    Ok(cache[reading].as_slice())
}

fn cached_term_weight(
    lexicon: &Lexicon,
    term: &str,
    reading: &str,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
) -> io::Result<Option<f32>> {
    let key = (term.to_owned(), reading.to_owned());
    if let Some(&cached) = weight_cache.get(&key) {
        return Ok(cached);
    }
    let fetched = lexicon.term_weight(term, reading)?;
    weight_cache.insert(key, fetched);
    Ok(fetched)
}

/// Returns true iff `a` and `b` are identical or differ only by a standard Mandarin
/// near-homophone fuzzy contrast (front/back nasal `-n <-> -ng`, flat/retroflex
/// `z/c/s <-> zh/ch/sh`, or `n <-> l` / `f <-> h` initial with identical final).
/// Colloquial fuzzy-pinyin input (e.g. `dui cheng` vs `dui chen` for `对称`) must not be
/// hard-vetoed as a phonetically disjoint cross-reading chimera (`dan/shi`, `hang/xing`).
fn is_near_fuzzy_syllable_pair(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let nasal_pair = |x: &str, y: &str| -> bool {
        y.strip_suffix('g')
            .is_some_and(|stem| stem == x && stem.ends_with('n'))
    };
    if nasal_pair(a, b) || nasal_pair(b, a) {
        return true;
    }
    let flat_retroflex_pair = |x: &str, y: &str| -> bool {
        let (xb, yb) = (x.as_bytes(), y.as_bytes());
        xb.len() + 1 == yb.len()
            && !xb.is_empty()
            && matches!(xb[0], b'z' | b'c' | b's')
            && yb[0] == xb[0]
            && yb[1] == b'h'
            && xb[1..] == yb[2..]
    };
    if flat_retroflex_pair(a, b) || flat_retroflex_pair(b, a) {
        return true;
    }
    let initial_swap = |x: &str, y: &str, i1: u8, i2: u8| -> bool {
        let (xb, yb) = (x.as_bytes(), y.as_bytes());
        xb.len() == yb.len()
            && xb.len() >= 2
            && ((xb[0] == i1 && yb[0] == i2) || (xb[0] == i2 && yb[0] == i1))
            && xb[1..] == yb[1..]
    };
    initial_swap(a, b, b'n', b'l') || initial_swap(a, b, b'f', b'h')
}

/// Evaluates the Bayesian pronunciation-consistency penalty for a 2..=3-char Han span `(W, R)`:
/// compensates for pinyin-blind LM probability stolen from a dominant alternative reading `R'`.
/// Uses O(1) `top_trusted_readings_for_char` pre-filtering so >90% of monophonic spans exit with
/// zero heap allocation and zero dictionary lookups.
fn pronunciation_consistency_penalty_for_window(
    lexicon: &Lexicon,
    surface: &str,
    reading: &str,
    is_composed: bool,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
    span_peek_weight_cache: &mut HashMap<String, Option<f32>>,
    pron_cache: &mut HashMap<(String, String, bool), (f32, bool)>,
) -> io::Result<(f32, bool)> {
    let mut chars = ['\0'; 3];
    let mut m = 0_usize;
    for ch in surface.chars() {
        if m >= 3 || !han(ch) {
            return Ok((0.0, false));
        }
        chars[m] = ch;
        m += 1;
    }
    if m < 2 {
        return Ok((0.0, false));
    }
    let mut syls = [""; 3];
    let mut s_count = 0_usize;
    for s in reading.split_ascii_whitespace() {
        if s_count >= m {
            return Ok((0.0, false));
        }
        syls[s_count] = s;
        s_count += 1;
    }
    if s_count != m {
        return Ok((0.0, false));
    }

    let mut per_char_readings: [[(&str, f32); 5]; 3] = [[("", 0.0); 5]; 3];
    let mut per_char_lens: [usize; 3] = [0; 3];
    let mut cur_char_weights: [f32; 3] = [0.0; 3];
    let mut all_monophonic_matching = true;
    for idx in 0..m {
        let (top, count) = lexicon.top_trusted_readings_for_char(chars[idx])?;
        let rk = syls[idx];
        if !(count <= 1 && (count == 0 || top[0].0 == rk)) {
            all_monophonic_matching = false;
        }
        let mut cur_w = 0.0_f32;
        let mut len = 0_usize;
        for &(py, w) in &top[..count] {
            if py == rk && w > cur_w {
                cur_w = w;
            }
            if !per_char_readings[idx][..len].iter().any(|&(p, _)| p == py) {
                per_char_readings[idx][len] = (py, w);
                len += 1;
            }
        }
        cur_char_weights[idx] = cur_w;
        if !per_char_readings[idx][..len].iter().any(|&(p, _)| p == rk) {
            per_char_readings[idx][len] = (rk, cur_w);
            len += 1;
        }
        per_char_lens[idx] = len;
    }
    if all_monophonic_matching {
        return Ok((0.0, false));
    }

    let cache_key = (surface.to_owned(), reading.to_owned(), is_composed);
    if let Some(&cached) = pron_cache.get(&cache_key) {
        return Ok(cached);
    }

    let w_cur = cached_term_weight(lexicon, surface, reading, weight_cache)?.unwrap_or(0.0);
    if is_composed && w_cur >= 1_500.0 {
        pron_cache.insert(cache_key, (0.0, false));
        return Ok((0.0, false));
    }

    // Keep the §4.4.1 `2_500.0` threshold for primary-reading windows; only admit `[150.0, 2_500.0)`
    // `RecallOnly` alternative entries (such as `shi hao -> 石昊 240.8`) when at least one
    // mismatched character in the current window actually uses a low-weight minor reading
    // (`cur_char_w < 0.25 * alt_char_w`), avoiding false positives on primary readings like `的|行`.
    let mut w_alt_strong_max = 0.0_f32;
    let mut w_alt_minor_max = 0.0_f32;
    let mut w_alt_any_max = 0.0_f32;
    let mut alt_reading = String::with_capacity(reading.len() + 4);
    if m == 2 {
        for &(r0, w0) in &per_char_readings[0][..per_char_lens[0]] {
            for &(r1, w1) in &per_char_readings[1][..per_char_lens[1]] {
                if r0 == syls[0] && r1 == syls[1] {
                    continue;
                }
                if is_composed
                    && is_near_fuzzy_syllable_pair(r0, syls[0])
                    && is_near_fuzzy_syllable_pair(r1, syls[1])
                {
                    continue;
                }
                let alt_has_minor_mismatch = (r0 != syls[0] && cur_char_weights[0] < 0.25 * w0)
                    || (r1 != syls[1] && cur_char_weights[1] < 0.25 * w1);
                let peek_floor = if is_composed && alt_has_minor_mismatch {
                    150.0
                } else {
                    2_500.0
                };
                alt_reading.clear();
                alt_reading.push_str(r0);
                alt_reading.push(' ');
                alt_reading.push_str(r1);
                if cached_span_peek_top_weight(lexicon, &alt_reading, span_peek_weight_cache)?
                    .is_some_and(|w| w >= peek_floor)
                {
                    let w_alt = cached_term_weight(lexicon, surface, &alt_reading, weight_cache)?
                        .unwrap_or(0.0);
                    w_alt_any_max = w_alt_any_max.max(w_alt);
                    if w_alt >= 2_500.0 {
                        w_alt_strong_max = w_alt_strong_max.max(w_alt);
                    }
                    if alt_has_minor_mismatch && w_alt >= 150.0 {
                        w_alt_minor_max = w_alt_minor_max.max(w_alt);
                    }
                }
            }
        }
    } else {
        for &(r0, w0) in &per_char_readings[0][..per_char_lens[0]] {
            for &(r1, w1) in &per_char_readings[1][..per_char_lens[1]] {
                for &(r2, w2) in &per_char_readings[2][..per_char_lens[2]] {
                    if r0 == syls[0] && r1 == syls[1] && r2 == syls[2] {
                        continue;
                    }
                    if is_composed
                        && is_near_fuzzy_syllable_pair(r0, syls[0])
                        && is_near_fuzzy_syllable_pair(r1, syls[1])
                        && is_near_fuzzy_syllable_pair(r2, syls[2])
                    {
                        continue;
                    }
                    let alt_has_minor_mismatch = (r0 != syls[0] && cur_char_weights[0] < 0.25 * w0)
                        || (r1 != syls[1] && cur_char_weights[1] < 0.25 * w1)
                        || (r2 != syls[2] && cur_char_weights[2] < 0.25 * w2);
                    let peek_floor = if is_composed && alt_has_minor_mismatch {
                        150.0
                    } else {
                        2_500.0
                    };
                    alt_reading.clear();
                    alt_reading.push_str(r0);
                    alt_reading.push(' ');
                    alt_reading.push_str(r1);
                    alt_reading.push(' ');
                    alt_reading.push_str(r2);
                    if cached_span_peek_top_weight(lexicon, &alt_reading, span_peek_weight_cache)?
                        .is_some_and(|w| w >= peek_floor)
                    {
                        let w_alt =
                            cached_term_weight(lexicon, surface, &alt_reading, weight_cache)?
                                .unwrap_or(0.0);
                        w_alt_any_max = w_alt_any_max.max(w_alt);
                        if w_alt >= 2_500.0 {
                            w_alt_strong_max = w_alt_strong_max.max(w_alt);
                        }
                        if alt_has_minor_mismatch && w_alt >= 150.0 {
                            w_alt_minor_max = w_alt_minor_max.max(w_alt);
                        }
                    }
                }
            }
        }
    }

    let result = if is_composed {
        let absent_under_current =
            w_cur == 0.0 && (w_alt_strong_max >= 2_500.0 || w_alt_minor_max >= 150.0);
        let dwarfed_under_current =
            w_cur > 0.0 && w_cur < 1_500.0 && w_alt_strong_max >= (2_500.0_f32).max(8.0 * w_cur);
        if absent_under_current || dwarfed_under_current {
            let effective_w_alt = w_alt_strong_max.max(w_alt_minor_max);
            let pen = (0.80 * (effective_w_alt / w_cur.max(50.0)).ln()).clamp(5.0, 9.5);
            (pen, true)
        } else {
            (0.0, false)
        }
    } else if w_cur > 0.0 && w_alt_any_max >= 10.0 * w_cur {
        let pen = (0.95 * (w_alt_any_max / w_cur).ln()).clamp(0.0, 5.5);
        (pen, false)
    } else {
        (0.0, false)
    };
    pron_cache.insert(cache_key, result);
    Ok(result)
}

fn candidate_pronunciation_consistency_penalty(
    lexicon: &Lexicon,
    cand: &Candidate,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
    span_peek_weight_cache: &mut HashMap<String, Option<f32>>,
    pron_cache: &mut HashMap<(String, String, bool), (f32, bool)>,
) -> io::Result<(f32, bool)> {
    let mut total_pen = 0.0_f32;
    let mut marks_chimera = false;
    if cand.terms.is_empty() {
        let (pen, chim) = pronunciation_consistency_penalty_for_window(
            lexicon,
            &cand.term,
            &cand.pinyin,
            false,
            weight_cache,
            span_peek_weight_cache,
            pron_cache,
        )?;
        return Ok((pen, chim));
    }
    if cand.terms.len() != cand.term_pinyin.len() {
        return Ok((0.0, false));
    }
    let n = cand.terms.len();
    let mut single_han = vec![false; n];
    for (idx, (t, r)) in cand.terms.iter().zip(&cand.term_pinyin).enumerate() {
        let char_count = t.chars().count();
        if char_count == 1
            && t.chars().next().is_some_and(han)
            && r.split_ascii_whitespace().count() == 1
        {
            single_han[idx] = true;
        } else if (2..=3).contains(&char_count) {
            let (pen, chim) = pronunciation_consistency_penalty_for_window(
                lexicon,
                t,
                r,
                false,
                weight_cache,
                span_peek_weight_cache,
                pron_cache,
            )?;
            total_pen += pen;
            marks_chimera |= chim;
        }
    }
    let mut covered_composed = vec![false; n];
    if n >= 3 {
        for i in 0..=(n - 3) {
            if single_han[i] && single_han[i + 1] && single_han[i + 2] {
                let surface = format!("{}{}{}", cand.terms[i], cand.terms[i + 1], cand.terms[i + 2]);
                let reading = format!(
                    "{} {} {}",
                    cand.term_pinyin[i], cand.term_pinyin[i + 1], cand.term_pinyin[i + 2]
                );
                let (pen, chim) = pronunciation_consistency_penalty_for_window(
                    lexicon,
                    &surface,
                    &reading,
                    true,
                    weight_cache,
                    span_peek_weight_cache,
                    pron_cache,
                )?;
                if pen > 0.0 {
                    total_pen += pen;
                    marks_chimera |= chim;
                    covered_composed[i] = true;
                    covered_composed[i + 1] = true;
                    covered_composed[i + 2] = true;
                }
            }
        }
    }
    if n >= 2 {
        for i in 0..=(n - 2) {
            if !covered_composed[i]
                && !covered_composed[i + 1]
                && single_han[i]
                && single_han[i + 1]
            {
                let surface = format!("{}{}", cand.terms[i], cand.terms[i + 1]);
                let reading = format!("{} {}", cand.term_pinyin[i], cand.term_pinyin[i + 1]);
                let (pen, chim) = pronunciation_consistency_penalty_for_window(
                    lexicon,
                    &surface,
                    &reading,
                    true,
                    weight_cache,
                    span_peek_weight_cache,
                    pron_cache,
                )?;
                if pen > 0.0 {
                    total_pen += pen;
                    marks_chimera |= chim;
                    covered_composed[i] = true;
                    covered_composed[i + 1] = true;
                }
            }
        }
    }
    Ok((total_pen, marks_chimera))
}

fn cached_top2_single_chars(
    lexicon: &Lexicon,
    syl: &str,
    single_char_cache: &mut HashMap<String, Vec<String>>,
) -> io::Result<Vec<String>> {
    if let Some(cached) = single_char_cache.get(syl) {
        return Ok(cached.clone());
    }
    let mut singles = Vec::<String>::with_capacity(2);
    for entry in lexicon.query_dictionary_key(syl, 6)? {
        if entry.term.chars().count() == 1
            && entry.term.chars().all(han)
            && !singles.iter().any(|s| s == &entry.term)
        {
            singles.push(entry.term);
            if singles.len() >= 2 {
                break;
            }
        }
    }
    single_char_cache.insert(syl.to_owned(), singles.clone());
    Ok(singles)
}

fn term_straddles_syllable_boundary(base: &Candidate, boundary: usize) -> bool {
    if boundary == 0 {
        return false;
    }
    let mut offset = 0_usize;
    for reading in &base.term_pinyin {
        let end = offset + reading.split_ascii_whitespace().count();
        if offset < boundary && boundary < end {
            return true;
        }
        offset = end;
        if offset >= boundary {
            break;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn try_compose_spliced_span_candidates(
    lexicon: &Lexicon,
    base: &Candidate,
    start: usize,
    end: usize,
    mid_terms: &[String],
    mid_readings: &[String],
    min_syls: usize,
    single_char_cache: &mut HashMap<String, Vec<String>>,
) -> io::Result<Vec<Candidate>> {
    let mut out = Vec::with_capacity(3);
    let Some((suf_terms, suf_readings)) = slice_terms_from_syllable(base, end) else {
        return Ok(out);
    };
    let straddled = term_straddles_syllable_boundary(base, start);
    let mut chosen_pre: Option<(Vec<String>, Vec<String>)> = None;
    if let Some((pre_terms, pre_readings)) = slice_terms_before_syllable(base, start) {
        let mut terms = pre_terms.clone();
        let mut readings = pre_readings.clone();
        terms.extend(mid_terms.iter().cloned());
        readings.extend(mid_readings.iter().cloned());
        terms.extend(suf_terms.iter().cloned());
        readings.extend(suf_readings.iter().cloned());
        if let Some(rebuilt) = lexicon.compose_selectable_path_with_min_syls(
            &terms,
            &readings,
            min_syls,
            STAGE1_RECALL_ONLY_MIN_WEIGHT,
        )? {
            out.push(rebuilt);
            chosen_pre = Some((pre_terms, pre_readings));
        }
    }
    if chosen_pre.is_none()
        && let Some((pre_terms, pre_readings)) =
            slice_terms_before_syllable_single_safe(base, start)
    {
        let mut terms = pre_terms.clone();
        let mut readings = pre_readings.clone();
        terms.extend(mid_terms.iter().cloned());
        readings.extend(mid_readings.iter().cloned());
        terms.extend(suf_terms.iter().cloned());
        readings.extend(suf_readings.iter().cloned());
        if let Some(rebuilt) = lexicon.compose_selectable_path_with_min_syls(
            &terms,
            &readings,
            min_syls,
            STAGE1_RECALL_ONLY_MIN_WEIGHT,
        )? {
            out.push(rebuilt);
        }
        chosen_pre = Some((pre_terms, pre_readings));
    }
    // Cross-boundary orphan ghost-char repair: when a multi-char word in `base` straddled
    // `start` (e.g. `折磨` torn into orphan single char `折` at `start - 1`), also try the
    // top-2 single-char readings for `syls[start - 1]` (e.g. `zhe -> 这/着`).
    if straddled
        && let Some((pre_terms, pre_readings)) = chosen_pre
        && let (Some(orphan_term), Some(orphan_syl)) = (pre_terms.last(), pre_readings.last())
        && orphan_term.chars().count() == 1
    {
        let top2 = cached_top2_single_chars(lexicon, orphan_syl, single_char_cache)?;
        let last_idx = pre_terms.len() - 1;
        for alt_ch in top2 {
            if alt_ch == *orphan_term {
                continue;
            }
            let mut terms = pre_terms.clone();
            let mut readings = pre_readings.clone();
            terms[last_idx] = alt_ch;
            terms.extend(mid_terms.iter().cloned());
            readings.extend(mid_readings.iter().cloned());
            terms.extend(suf_terms.iter().cloned());
            readings.extend(suf_readings.iter().cloned());
            if let Some(rebuilt) = lexicon.compose_selectable_path_with_min_syls(
                &terms,
                &readings,
                min_syls,
                STAGE1_RECALL_ONLY_MIN_WEIGHT,
            )? {
                out.push(rebuilt);
            }
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn stage1_spoken_collocation_recall(
    req: &EngineRequest<'_>,
    held_by_dictionary: bool,
    syllables: usize,
    min_syls: usize,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32, bool)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
    spoken_scan_cache: &mut HashMap<String, SpokenPinyinScan>,
) -> io::Result<()> {
    let Some(scorer) = req.spoken_collocations else {
        return Ok(());
    };
    if !scorer.allows_stage1_recall()
        || held_by_dictionary
        || req.locks_first
        || req.locks_homepage
        || req.explicit_literal_in_context
        || !(2..=24).contains(&syllables)
    {
        return Ok(());
    }
    let bases = select_spoken_recall_bases(pool);
    if bases.is_empty() {
        return Ok(());
    }
    let mut distinct_pinyins = Vec::<String>::with_capacity(2);
    for base in &bases {
        if !distinct_pinyins.iter().any(|py| py == &base.pinyin) {
            distinct_pinyins.push(base.pinyin.clone());
        }
        let _ = get_or_scan_spoken_pinyin(scorer, &base.pinyin, spoken_scan_cache);
    }

    let mut inserted = 0_usize;
    let mut hits = Vec::new();
    let mut single_char_cache = HashMap::<String, Vec<String>>::new();
    for py in &distinct_pinyins {
        let Some(scan) = spoken_scan_cache.get(py) else {
            continue;
        };
        if scan.active_phrase_spans.is_empty() {
            continue;
        }
        let group_bases: Vec<(&Candidate, Vec<char>, Vec<String>)> = bases
            .iter()
            .filter(|b| b.pinyin == *py)
            .filter_map(|b| {
                let (fc, fs, _) = flatten_candidate_chars_and_syls(b)?;
                Some((b, fc, fs))
            })
            .collect();
        if group_bases.is_empty() {
            continue;
        }
        // `active_phrase_spans` is already ordered longest-span-first `(2..=6.min(len)).rev()`.
        for &(start, span_len, ref span_reading) in &scan.active_phrase_spans {
            if span_len > 5 {
                continue;
            }
            if inserted >= SPOKEN_RECALL_MAX_TOTAL {
                return Ok(());
            }
            scorer.lookup_recall_phrases(span_reading, &mut hits);
            if hits.is_empty() {
                continue;
            }
            for hit in hits.iter().take(SPOKEN_RECALL_MAX_PER_SPAN) {
                if inserted >= SPOKEN_RECALL_MAX_TOTAL {
                    return Ok(());
                }
                let mid_chars: Vec<char> = hit.surface.chars().collect();
                if mid_chars.len() != span_len {
                    continue;
                }
                for &(base, ref flat_chars, ref flat_syls) in &group_bases {
                    if inserted >= SPOKEN_RECALL_MAX_TOTAL {
                        return Ok(());
                    }
                    if start + span_len > flat_chars.len()
                        || mid_chars == flat_chars[start..start + span_len]
                    {
                        continue;
                    }
                    let mid_syls = &flat_syls[start..start + span_len];

                    // Level 1: whole lexicon term (`[hit.surface]`).
                    let mut rebuilt_list = try_compose_spliced_span_candidates(
                        req.lexicon,
                        base,
                        start,
                        start + span_len,
                        &[hit.surface.to_owned()],
                        std::slice::from_ref(span_reading),
                        min_syls,
                        &mut single_char_cache,
                    )?;

                    // Level 2: optimal 2-segment lexicon split (e.g. `2+1`, `1+2`, `2+2`).
                    if rebuilt_list.is_empty() && span_len >= 3 {
                        let mut best_split: Option<(f32, [String; 2], [String; 2])> = None;
                        for split in 1..span_len {
                            let left_t: String = mid_chars[..split].iter().collect();
                            let right_t: String = mid_chars[split..].iter().collect();
                            let left_r = mid_syls[..split].join(" ");
                            let right_r = mid_syls[split..].join(" ");
                            let lw =
                                cached_term_weight(req.lexicon, &left_t, &left_r, weight_cache)?;
                            let rw =
                                cached_term_weight(req.lexicon, &right_t, &right_r, weight_cache)?;
                            if let (Some(lw), Some(rw)) = (lw, rw)
                                && lw > 0.0
                                && rw > 0.0
                            {
                                let score = lw.ln() + rw.ln();
                                if best_split.as_ref().is_none_or(|(best, _, _)| score > *best) {
                                    best_split =
                                        Some((score, [left_t, right_t], [left_r, right_r]));
                                }
                            }
                        }
                        if let Some((_, pair_t, pair_r)) = best_split {
                            rebuilt_list = try_compose_spliced_span_candidates(
                                req.lexicon,
                                base,
                                start,
                                start + span_len,
                                &pair_t,
                                &pair_r,
                                min_syls,
                                &mut single_char_cache,
                            )?;
                        }
                    }

                    // Level 3: fallback single-char splice.
                    if rebuilt_list.is_empty() {
                        let single_t: Vec<String> =
                            mid_chars.iter().map(char::to_string).collect();
                        rebuilt_list = try_compose_spliced_span_candidates(
                            req.lexicon,
                            base,
                            start,
                            start + span_len,
                            &single_t,
                            mid_syls,
                            min_syls,
                            &mut single_char_cache,
                        )?;
                    }

                    for rebuilt in rebuilt_list {
                        if inserted >= SPOKEN_RECALL_MAX_TOTAL {
                            return Ok(());
                        }
                        if scorer.is_blunt_emotional_slang_blocked(&rebuilt.term) {
                            continue;
                        }
                        let is_new = !best_idx_by_term.contains_key(&rebuilt.term);
                        insert_pool_cand(
                            req.lexicon,
                            req.raw_pinyin,
                            min_syls,
                            pool,
                            best_idx_by_term,
                            weight_cache,
                            rebuilt,
                            CandidateSource::Recall,
                            None,
                        )?;
                        if is_new {
                            inserted += 1;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn splice_two_single_chars(
    lexicon: &Lexicon,
    base: &Candidate,
    i: usize,
    v_ch: char,
    j: usize,
    o_ch: char,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
) -> io::Result<Option<(Vec<String>, Vec<String>)>> {
    let mut out_terms = Vec::with_capacity(base.terms.len() + 2);
    let mut out_readings = Vec::with_capacity(base.term_pinyin.len() + 2);
    let mut offset = 0_usize;
    for (term, reading) in base.terms.iter().zip(&base.term_pinyin) {
        let chars: Vec<char> = term.chars().collect();
        let syls: Vec<&str> = reading.split_ascii_whitespace().collect();
        if chars.len() != syls.len() || chars.is_empty() {
            return Ok(None);
        }
        let end = offset + chars.len();
        let changed_i = i >= offset && i < end && chars[i - offset] != v_ch;
        let changed_j = j >= offset && j < end && chars[j - offset] != o_ch;
        // Preserve already-matched multi-char V or O words intact instead of shattering them.
        if !changed_i && !changed_j {
            out_terms.push(term.clone());
            out_readings.push(reading.clone());
        } else {
            let replaced_chars: Vec<char> = (0..chars.len())
                .map(|k| {
                    let pos = offset + k;
                    if pos == i {
                        v_ch
                    } else if pos == j {
                        o_ch
                    } else {
                        chars[k]
                    }
                })
                .collect();
            let mut emitted = false;
            let len = chars.len();
            if len >= 2 {
                let replaced_term: String = replaced_chars.iter().collect();
                if cached_term_weight(lexicon, &replaced_term, reading, weight_cache)?
                    .is_some_and(|w| w >= STAGE1_RECALL_ONLY_MIN_WEIGHT)
                {
                    out_terms.push(replaced_term);
                    out_readings.push(reading.clone());
                    emitted = true;
                }
            }
            // For 3–4 char words where ONLY the first char (`k == 0`) or ONLY the last char
            // (`k == len - 1`) changed (e.g. `叫什么 -> 较|什么`, `请不下来 -> 请|不下来`),
            // preserve the unchanged multi-char subword as a lexicon word instead of shattering it.
            if !emitted && len >= 3 {
                let only_first_changed =
                    replaced_chars[0] != chars[0] && replaced_chars[1..] == chars[1..];
                let only_last_changed = replaced_chars[len - 1] != chars[len - 1]
                    && replaced_chars[..len - 1] == chars[..len - 1];
                if only_first_changed {
                    let tail_term: String = chars[1..].iter().collect();
                    let tail_reading = syls[1..].join(" ");
                    if cached_term_weight(lexicon, &tail_term, &tail_reading, weight_cache)?
                        .is_some_and(|w| w >= STAGE1_RECALL_ONLY_MIN_WEIGHT)
                    {
                        out_terms.push(replaced_chars[0].to_string());
                        out_readings.push(syls[0].to_owned());
                        out_terms.push(tail_term);
                        out_readings.push(tail_reading);
                        emitted = true;
                    } else if len == 4 {
                        let tail2_term: String = chars[2..4].iter().collect();
                        let tail2_reading = syls[2..4].join(" ");
                        let mid2_term: String = chars[1..3].iter().collect();
                        let mid2_reading = syls[1..3].join(" ");
                        if cached_term_weight(lexicon, &tail2_term, &tail2_reading, weight_cache)?
                            .is_some_and(|w| w >= STAGE1_RECALL_ONLY_MIN_WEIGHT)
                        {
                            out_terms.push(replaced_chars[0].to_string());
                            out_readings.push(syls[0].to_owned());
                            out_terms.push(chars[1].to_string());
                            out_readings.push(syls[1].to_owned());
                            out_terms.push(tail2_term);
                            out_readings.push(tail2_reading);
                            emitted = true;
                        } else if cached_term_weight(
                            lexicon,
                            &mid2_term,
                            &mid2_reading,
                            weight_cache,
                        )?
                        .is_some_and(|w| w >= STAGE1_RECALL_ONLY_MIN_WEIGHT)
                        {
                            out_terms.push(replaced_chars[0].to_string());
                            out_readings.push(syls[0].to_owned());
                            out_terms.push(mid2_term);
                            out_readings.push(mid2_reading);
                            out_terms.push(chars[3].to_string());
                            out_readings.push(syls[3].to_owned());
                            emitted = true;
                        }
                    }
                } else if only_last_changed {
                    let head_term: String = chars[..len - 1].iter().collect();
                    let head_reading = syls[..len - 1].join(" ");
                    if cached_term_weight(lexicon, &head_term, &head_reading, weight_cache)?
                        .is_some_and(|w| w >= STAGE1_RECALL_ONLY_MIN_WEIGHT)
                    {
                        out_terms.push(head_term);
                        out_readings.push(head_reading);
                        out_terms.push(replaced_chars[len - 1].to_string());
                        out_readings.push(syls[len - 1].to_owned());
                        emitted = true;
                    } else if len == 4 {
                        let head2_term: String = chars[0..2].iter().collect();
                        let head2_reading = syls[0..2].join(" ");
                        let mid2_term: String = chars[1..3].iter().collect();
                        let mid2_reading = syls[1..3].join(" ");
                        if cached_term_weight(lexicon, &head2_term, &head2_reading, weight_cache)?
                            .is_some_and(|w| w >= STAGE1_RECALL_ONLY_MIN_WEIGHT)
                        {
                            out_terms.push(head2_term);
                            out_readings.push(head2_reading);
                            out_terms.push(chars[2].to_string());
                            out_readings.push(syls[2].to_owned());
                            out_terms.push(replaced_chars[3].to_string());
                            out_readings.push(syls[3].to_owned());
                            emitted = true;
                        } else if cached_term_weight(
                            lexicon,
                            &mid2_term,
                            &mid2_reading,
                            weight_cache,
                        )?
                        .is_some_and(|w| w >= STAGE1_RECALL_ONLY_MIN_WEIGHT)
                        {
                            out_terms.push(chars[0].to_string());
                            out_readings.push(syls[0].to_owned());
                            out_terms.push(mid2_term);
                            out_readings.push(mid2_reading);
                            out_terms.push(replaced_chars[3].to_string());
                            out_readings.push(syls[3].to_owned());
                            emitted = true;
                        }
                    }
                }
            }
            if !emitted {
                for k in 0..replaced_chars.len() {
                    out_terms.push(replaced_chars[k].to_string());
                    out_readings.push(syls[k].to_owned());
                }
            }
        }
        offset = end;
    }
    Ok(Some((out_terms, out_readings)))
}

#[allow(clippy::too_many_arguments)]
fn stage1_separable_vo_recall(
    req: &EngineRequest<'_>,
    held_by_dictionary: bool,
    syllables: usize,
    min_syls: usize,
    pool: &mut Vec<(Candidate, CandidateSource, Option<usize>, f32, bool)>,
    best_idx_by_term: &mut HashMap<String, usize>,
    weight_cache: &mut HashMap<(String, String), Option<f32>>,
    spoken_scan_cache: &mut HashMap<String, SpokenPinyinScan>,
) -> io::Result<()> {
    let Some(scorer) = req.spoken_collocations else {
        return Ok(());
    };
    if !scorer.allows_stage1_recall()
        || held_by_dictionary
        || req.locks_first
        || req.locks_homepage
        || req.explicit_literal_in_context
        || !(3..=24).contains(&syllables)
    {
        return Ok(());
    }
    let bases = select_spoken_recall_bases(pool);
    if bases.is_empty() {
        return Ok(());
    }
    let mut distinct_pinyins = Vec::<String>::with_capacity(2);
    for base in &bases {
        if !distinct_pinyins.iter().any(|py| py == &base.pinyin) {
            distinct_pinyins.push(base.pinyin.clone());
        }
        let _ = get_or_scan_spoken_pinyin(scorer, &base.pinyin, spoken_scan_cache);
    }

    let mut inserted = 0_usize;
    for py in &distinct_pinyins {
        let Some(scan) = spoken_scan_cache.get(py) else {
            continue;
        };
        if scan.active_vo_pairs.is_empty() {
            continue;
        }
        let group_bases: Vec<(&Candidate, Vec<char>)> = bases
            .iter()
            .filter(|b| b.pinyin == *py)
            .take(2)
            .filter_map(|b| {
                let (fc, _, _) = flatten_candidate_chars_and_syls(b)?;
                Some((b, fc))
            })
            .collect();
        if group_bases.is_empty() {
            continue;
        }
        // Single-side anchored VO recall only (`v_matches != o_matches`): reuses precomputed
        // `scan.active_vo_pairs` (zero redundant binary lookups) and avoids unanchored blind splices.
        for &(i, j, hit) in &scan.active_vo_pairs {
            if inserted >= SPOKEN_VO_RECALL_MAX_TOTAL {
                return Ok(());
            }
            for &(base, ref flat_chars) in &group_bases {
                if inserted >= SPOKEN_VO_RECALL_MAX_TOTAL {
                    return Ok(());
                }
                if j >= flat_chars.len() {
                    continue;
                }
                let v_matches = flat_chars[i] == hit.v_char;
                let o_matches = flat_chars[j] == hit.o_char;
                if v_matches == o_matches {
                    continue;
                }
                let Some((new_terms, new_readings)) = splice_two_single_chars(
                    req.lexicon,
                    base,
                    i,
                    hit.v_char,
                    j,
                    hit.o_char,
                    weight_cache,
                )?
                else {
                    continue;
                };
                if let Some(rebuilt) = req.lexicon.compose_selectable_path_with_min_syls(
                    &new_terms,
                    &new_readings,
                    min_syls,
                    STAGE1_RECALL_ONLY_MIN_WEIGHT,
                )? {
                    if scorer.is_blunt_emotional_slang_blocked(&rebuilt.term) {
                        continue;
                    }
                    let is_new = !best_idx_by_term.contains_key(&rebuilt.term);
                    insert_pool_cand(
                        req.lexicon,
                        req.raw_pinyin,
                        min_syls,
                        pool,
                        best_idx_by_term,
                        weight_cache,
                        rebuilt,
                        CandidateSource::Recall,
                        None,
                    )?;
                    if is_new {
                        inserted += 1;
                    }
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stage1_collect_and_score(
    req: &EngineRequest<'_>,
    complete_rows: &[(usize, &Candidate)],
    combined_ctx: &str,
    soft_clause: &str,
    soft_weight: f32,
    han_ctx: bool,
    soft_active: bool,
    syllables: usize,
    structured_slots: &StructuredContextSlots,
) -> io::Result<(Vec<RankedCandidate>, HashMap<String, bool>, Stage1Hints)> {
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
    let mut weight_cache = HashMap::<(String, String), Option<f32>>::with_capacity(64);
    let mut two_syl_cache = HashMap::<String, Option<f32>>::new();
    let mut non_dangling_two_syl_cache = HashMap::<String, Option<f32>>::new();
    let mut ba_headed_two_syl_cache = HashMap::<String, Option<f32>>::new();
    let mut erhua_cache = HashMap::<(String, char), bool>::new();
    let mut er_compound_cache = HashMap::<String, bool>::new();
    let mut zai_word_cache = HashMap::<String, Vec<(String, f32)>>::new();
    let mut stage1_hints = Stage1Hints::default();

    for &(rank, cand) in complete_rows {
        if cand.terms.len() == cand.term_pinyin.len()
            && !stage1_hints.low_weight_long_terms.contains_key(&cand.term)
        {
            let mut low_longs = Vec::<(String, f32)>::new();
            for (t, r) in cand.terms.iter().zip(&cand.term_pinyin) {
                if r.split_ascii_whitespace().count() >= 3 {
                    let w = if let Some(&cached) = weight_cache.get(&(t.clone(), r.clone())) {
                        cached
                    } else {
                        let fetched = req.lexicon.term_weight(t, r)?;
                        weight_cache.insert((t.clone(), r.clone()), fetched);
                        fetched
                    };
                    if let Some(val) = w
                        && val < 8_000.0
                    {
                        let is_regular_aspect_suffix = t
                            .chars()
                            .next_back()
                            .is_some_and(|c| matches!(c, '了' | '着' | '过' | '们'))
                            && {
                                let chars: Vec<char> = t.chars().collect();
                                let syls_vec: Vec<&str> = r.split_ascii_whitespace().collect();
                                if chars.len() == syls_vec.len() && chars.len() >= 3 {
                                    let stem: String = chars[..chars.len() - 1].iter().collect();
                                    let stem_r = syls_vec[..syls_vec.len() - 1].join(" ");
                                    let stem_w = if let Some(&cached) =
                                        weight_cache.get(&(stem.clone(), stem_r.clone()))
                                    {
                                        cached
                                    } else {
                                        let fetched = req.lexicon.term_weight(&stem, &stem_r)?;
                                        weight_cache.insert((stem, stem_r), fetched);
                                        fetched
                                    };
                                    stem_w.is_some_and(|sw| sw >= 2_500.0)
                                } else {
                                    false
                                }
                            };
                        if !is_regular_aspect_suffix {
                            low_longs.push((t.clone(), val));
                        }
                    }
                }
            }
            if !low_longs.is_empty() {
                stage1_hints
                    .low_weight_long_terms
                    .insert(cand.term.clone(), low_longs);
            }
        }
        insert_pool_cand(
            req.lexicon,
            req.raw_pinyin,
            min_syls,
            &mut pool,
            &mut best_idx_by_term,
            &mut weight_cache,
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
                &mut weight_cache,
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
                    &mut weight_cache,
                    entry,
                    CandidateSource::Recall,
                    None,
                )?;
                inserted_dict += 1;
            }
        }
    }

    let decayed_pre_clause: Option<(&str, f32, f32, f32)> = if !held_by_dictionary
        && !han_ctx
        && !req.locks_first
        && !req.locks_homepage
        && !req.explicit_literal_in_context
    {
        if let Some(pre_han) = extract_intra_sentence_pre_comma_han(combined_ctx) {
            Some((pre_han, COMMA_CHAR_ALPHA, COMMA_WORD_ALPHA, f32::INFINITY))
        } else if combined_ctx.is_empty() && !soft_clause.is_empty() && soft_weight > 0.0 {
            let soft_han = trailing_han_tail_slice(soft_clause, 12);
            if soft_han.chars().count() >= 2 {
                let s = soft_weight.clamp(0.35, 1.0);
                Some((soft_han, 0.22 * s, 0.30 * s, 0.8))
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let primary_syls: Vec<String> = complete_rows[0]
        .1
        .pinyin
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect();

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
        let mut guided_paths = vec![primary_syls.clone()];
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
            let options = LanguageGuidedOptions {
                beam_width: if path_syls >= 10 { 12 } else { 16 },
                edge_limit: 12,
                language_weight: req.weights.guided_language_weight,
                top_k: 8,
            };
            let guided_res = if let Some((pre_han, char_alpha, _, _)) = decayed_pre_clause {
                let scorer = ClauseAwareContinuationScorer::new(
                    req.hybrid_lm,
                    Some(pre_han),
                    char_alpha,
                );
                req.lexicon
                    .decode_language_guided(syl_vec, "", &scorer, options)
            } else {
                req.lexicon
                    .decode_language_guided(syl_vec, combined_ctx, req.hybrid_lm, options)
            };
            if let Ok(guided) = guided_res {
                for res in guided {
                    let py = res.pinyin.clone();
                    let cand = decode_result_to_candidate(res, py);
                    insert_pool_cand(
                        req.lexicon,
                        req.raw_pinyin,
                        min_syls,
                        &mut pool,
                        &mut best_idx_by_term,
                        &mut weight_cache,
                        cand,
                        CandidateSource::Guided,
                        None,
                    )?;
                }
            }
        }
        // A5.1 / S1.3 / C6: Narrow high-language-weight guided pass for incomplete 5..=8 syllable
        // primary decodes (on 7..=8 syllables, runs only with active context and >= 2 uncovered syllables).
        let need_strong_guided = if syllables <= 6 {
            complete_rows[0].1.lexical_coverage.covered_syllables < syllables
        } else {
            (effective_ctx || soft_active)
                && complete_rows[0].1.lexical_coverage.covered_syllables + 2 <= syllables
        };
        if use_pools && (5..=8).contains(&syllables) && need_strong_guided {
            let strong_options = LanguageGuidedOptions {
                beam_width: 4,
                edge_limit: 6,
                language_weight: 1.75,
                top_k: 2,
            };
            let strong_res = if let Some((pre_han, char_alpha, _, _)) = decayed_pre_clause {
                let scorer = ClauseAwareContinuationScorer::new(
                    req.hybrid_lm,
                    Some(pre_han),
                    char_alpha,
                );
                req.lexicon
                    .decode_language_guided(&primary_syls, "", &scorer, strong_options)
            } else {
                req.lexicon.decode_language_guided(
                    &primary_syls,
                    combined_ctx,
                    req.hybrid_lm,
                    strong_options,
                )
            };
            if let Ok(guided) = strong_res {
                for (idx, res) in guided.into_iter().enumerate() {
                    if idx == 0 {
                        stage1_hints.priority_neural_terms.insert(res.text.clone());
                    }
                    let py = res.pinyin.clone();
                    let cand = decode_result_to_candidate(res, py);
                    insert_pool_cand(
                        req.lexicon,
                        req.raw_pinyin,
                        min_syls,
                        &mut pool,
                        &mut best_idx_by_term,
                        &mut weight_cache,
                        cand,
                        CandidateSource::Guided,
                        None,
                    )?;
                }
            }
        }
    } else if exact_res
        && !held_by_dictionary
        && !req.locks_homepage
        && effective_ctx
        && syllables == 2
        && primary_syls.len() == 2
    {
        // Contextual 2-syllable `Exact` queries bypass lattice DP in the base decoder, so
        // run a lightweight guided pass to recall composed 1+1 phrases (e.g. `的|值`, `时|也`)
        // alongside dictionary entries while keeping empty-context dictionary holds untouched.
        let options = LanguageGuidedOptions {
            beam_width: 8,
            edge_limit: 8,
            language_weight: req.weights.guided_language_weight,
            top_k: 4,
        };
        let guided_res = if let Some((pre_han, char_alpha, _, _)) = decayed_pre_clause {
            let scorer = ClauseAwareContinuationScorer::new(
                req.hybrid_lm,
                Some(pre_han),
                char_alpha,
            );
            req.lexicon
                .decode_language_guided(&primary_syls, "", &scorer, options)
        } else {
            req.lexicon
                .decode_language_guided(&primary_syls, combined_ctx, req.hybrid_lm, options)
        };
        if let Ok(guided) = guided_res {
            for res in guided {
                let py = res.pinyin.clone();
                let cand = decode_result_to_candidate(res, py);
                insert_pool_cand(
                    req.lexicon,
                    req.raw_pinyin,
                    min_syls,
                    &mut pool,
                    &mut best_idx_by_term,
                    &mut weight_cache,
                    cand,
                    CandidateSource::Guided,
                    None,
                )?;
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
                if let Ok(Some(rebuilt)) = req.lexicon.compose_exact_path_with_min_syls(
                    &sub_terms,
                    &readings,
                    min_syls,
                ) {
                    let prev_len = pool.len();
                    insert_pool_cand(
                        req.lexicon,
                        req.raw_pinyin,
                        min_syls,
                        &mut pool,
                        &mut best_idx_by_term,
                        &mut weight_cache,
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

    // S1.2 (L1.2): Targeted 2-char whole-word merge recall runs BEFORE 1-word substitution so
    // repaired segmentations (e.g. `赶|模版吧|是|回家` -> `赶|模版|巴士|回家`) feed into 1-word substitution.
    let modal_merge_start = pool.len();
    if !held_by_dictionary && !req.locks_homepage && syllables >= 3 {
        stage1_modal_merge_recall(
            req,
            min_syls,
            syllables,
            &mut pool,
            &mut best_idx_by_term,
            &mut weight_cache,
            &mut two_syl_cache,
        )?;
    }

    // S1.1 & S1.3 & C6: Bounded 1-word homophone substitution over at most 3 bases (`rank0` +
    // 1 distinct-segmentation Guided + 1 distinct-segmentation Recall). When `pool.len() >= 32`
    // or `syllables >= 7`, only multi-syllable slots (`expected_syls >= 2`) are substituted.
    if use_pools && !pool.is_empty() {
        let dense_pool = pool.len() >= 32 || syllables >= 7;
        let sub_cap = if dense_pool { 6_usize } else { 12_usize };
        let mut bases = Vec::<Candidate>::with_capacity(3);
        bases.push(pool[0].0.clone());
        if let Some((guided_cand, _, _, _, _)) = pool
            .iter()
            .skip(1)
            .filter(|(cand, source, _, _, _)| {
                *source == CandidateSource::Guided
                    && cand.terms.len() >= 2
                    && cand.terms.len() == cand.term_pinyin.len()
                    && !bases.iter().any(|b| b.term_pinyin == cand.term_pinyin)
            })
            .max_by(|a, b| a.3.total_cmp(&b.3))
        {
            bases.push(guided_cand.clone());
        }
        let modal_recall_base = pool
            .get(modal_merge_start..)
            .unwrap_or(&[])
            .iter()
            .find(|(cand, source, _, _, _)| {
                *source == CandidateSource::Recall
                    && cand.terms.len() >= 2
                    && cand.terms.len() == cand.term_pinyin.len()
                    && !bases.iter().any(|b| b.term_pinyin == cand.term_pinyin)
            })
            .or_else(|| {
                pool.get(1..modal_merge_start)
                    .unwrap_or(&[])
                    .iter()
                    .find(|(cand, source, _, _, _)| {
                        *source == CandidateSource::Recall
                            && cand.terms.len() >= 2
                            && cand.terms.len() == cand.term_pinyin.len()
                            && !bases.iter().any(|b| b.term_pinyin == cand.term_pinyin)
                    })
            });
        if let Some((recall_cand, _, _, _, _)) = modal_recall_base {
            bases.push(recall_cand.clone());
        }
        if bases.len() < 3 {
            for (cand, _, _, _, _) in pool.iter().skip(1).take(12) {
                if cand.terms.len() >= 2
                    && cand.terms.len() == cand.term_pinyin.len()
                    && !bases.iter().any(|b| b.term_pinyin == cand.term_pinyin)
                {
                    bases.push(cand.clone());
                    if bases.len() >= 3 {
                        break;
                    }
                }
            }
        }

        let mut sub_inserted = 0_usize;
        let mut sub_key_cache = HashMap::<(String, usize), Vec<Candidate>>::new();
        'sub_outer: for base in &bases {
            if base.terms.len() <= 1 || base.terms.len() != base.term_pinyin.len() {
                continue;
            }
            for (slot, reading) in base.term_pinyin.iter().enumerate() {
                let expected_syls = reading.split_ascii_whitespace().count();
                if dense_pool && expected_syls < 2 {
                    continue;
                }
                let alt_limit = if dense_pool {
                    if slot == 0 && expected_syls == 2 { 8 } else { 6 }
                } else if expected_syls >= 2 {
                    8
                } else {
                    6
                };
                let cache_key = (reading.clone(), alt_limit);
                if !sub_key_cache.contains_key(&cache_key) {
                    let fetched = req
                        .lexicon
                        .query_dictionary_key(reading, alt_limit)
                        .unwrap_or_default();
                    sub_key_cache.insert(cache_key.clone(), fetched);
                }
                let alts: Vec<Candidate> = sub_key_cache
                    .get(&cache_key)
                    .cloned()
                    .unwrap_or_default();
                for alt in alts {
                    if alt.term == base.terms[slot]
                        || alt.term.chars().count() != expected_syls
                        || !alt.term.chars().all(han)
                        || (!alt.source_role.is_trusted()
                            && (expected_syls < 2
                                || alt.weight < STAGE1_RECALL_ONLY_MIN_WEIGHT))
                    {
                        continue;
                    }
                    let mut preview = String::with_capacity(base.term.len());
                    for (idx, t) in base.terms.iter().enumerate() {
                        if idx == slot {
                            preview.push_str(&alt.term);
                        } else {
                            preview.push_str(t);
                        }
                    }
                    if let Some(&existing_idx) = best_idx_by_term.get(&preview)
                        && pool[existing_idx].0.term_pinyin == base.term_pinyin
                    {
                        continue;
                    }
                    let mut new_terms = base.terms.clone();
                    new_terms[slot] = alt.term;
                    if let Ok(Some(rebuilt)) = req.lexicon.compose_selectable_path_with_min_syls(
                        &new_terms,
                        &base.term_pinyin,
                        min_syls,
                        STAGE1_RECALL_ONLY_MIN_WEIGHT,
                    ) {
                        insert_pool_cand(
                            req.lexicon,
                            req.raw_pinyin,
                            min_syls,
                            &mut pool,
                            &mut best_idx_by_term,
                            &mut weight_cache,
                            rebuilt,
                            CandidateSource::Substitution,
                            None,
                        )?;
                        sub_inserted += 1;
                        if sub_inserted >= sub_cap {
                            break 'sub_outer;
                        }
                    }
                }
            }
        }

        // Dedicated final single-char slot substitution on `rank0` so single-char sentence tails
        // are always recalled even on `syllables >= 7` (`dense_pool`) or when earlier
        // multi-syllable slots exhausted `sub_cap`.
        let rank0_base = &bases[0];
        if rank0_base.terms.len() >= 2
            && rank0_base.terms.len() == rank0_base.term_pinyin.len()
        {
            let tail_slot = rank0_base.terms.len() - 1;
            let tail_reading = &rank0_base.term_pinyin[tail_slot];
            if !tail_reading.contains(' ') {
                let tail_key = (tail_reading.clone(), 10_usize);
                if !sub_key_cache.contains_key(&tail_key) {
                    let fetched = req
                        .lexicon
                        .query_dictionary_key(tail_reading, 10)
                        .unwrap_or_default();
                    sub_key_cache.insert(tail_key.clone(), fetched);
                }
                let tail_alts: Vec<Candidate> = sub_key_cache
                    .get(&tail_key)
                    .cloned()
                    .unwrap_or_default();
                let mut tail_inserted = 0_usize;
                for alt in tail_alts {
                    if tail_inserted >= 6 {
                        break;
                    }
                    if alt.term == rank0_base.terms[tail_slot]
                        || alt.term.chars().count() != 1
                        || !alt.term.chars().all(han)
                        || !alt.source_role.is_trusted()
                    {
                        continue;
                    }
                    let mut preview = String::with_capacity(rank0_base.term.len());
                    for (idx, t) in rank0_base.terms.iter().enumerate() {
                        if idx == tail_slot {
                            preview.push_str(&alt.term);
                        } else {
                            preview.push_str(t);
                        }
                    }
                    if let Some(&existing_idx) = best_idx_by_term.get(&preview)
                        && pool[existing_idx].0.term_pinyin == rank0_base.term_pinyin
                    {
                        continue;
                    }
                    let mut new_terms = rank0_base.terms.clone();
                    new_terms[tail_slot] = alt.term;
                    if let Ok(Some(rebuilt)) = req.lexicon.compose_selectable_path_with_min_syls(
                        &new_terms,
                        &rank0_base.term_pinyin,
                        min_syls,
                        STAGE1_RECALL_ONLY_MIN_WEIGHT,
                    ) {
                        insert_pool_cand(
                            req.lexicon,
                            req.raw_pinyin,
                            min_syls,
                            &mut pool,
                            &mut best_idx_by_term,
                            &mut weight_cache,
                            rebuilt,
                            CandidateSource::Substitution,
                            None,
                        )?;
                        tail_inserted += 1;
                    }
                }
            }
        }

        // Mid-sentence (`NeuralClosureMode::None`) 1+1 non-modal tail recall: when the cursor sits
        // directly before a continuation (`问题解决`, `API改一下`, `《规范》改一下`, ...), Stage-0's
        // context-blind `+2.0` clause-final modal frame bonus can saturate the beam with `*吧/*吗`
        // endings and crowd out `1+1` non-modal tails (e.g. `该 + 把`). Recall bounded non-modal
        // final-char and `1+1` tail alternatives cleanly and prioritize the top 2 for Stage-2 neural.
        if !exact_res
            && !held_by_dictionary
            && neural_closure_mode(req.document_right_context) == NeuralClosureMode::None
        {
            let modal_bases: Vec<Candidate> = pool
                .iter()
                .take(8)
                .filter(|(c, _, _, _, _)| {
                    c.terms.len() >= 2
                        && c.terms.len() == c.term_pinyin.len()
                        && c.term_pinyin.last().is_some_and(|r| !r.contains(' '))
                        && c.terms.last().is_some_and(|t| {
                            t.chars().count() == 1
                                && t.chars().next().is_some_and(is_clause_final_modal_clitic)
                        })
                })
                .take(4)
                .map(|(c, _, _, _, _)| c.clone())
                .collect();
            let mut mid_priority = Vec::<(f32, String)>::new();
            for mb in &modal_bases {
                let tail_slot = mb.terms.len() - 1;
                let tail_reading = &mb.term_pinyin[tail_slot];
                let tail_key = (tail_reading.clone(), 8_usize);
                if !sub_key_cache.contains_key(&tail_key) {
                    let fetched = req
                        .lexicon
                        .query_dictionary_key(tail_reading, 8)
                        .unwrap_or_default();
                    sub_key_cache.insert(tail_key.clone(), fetched);
                }
                let tail_alts: Vec<Candidate> =
                    sub_key_cache.get(&tail_key).cloned().unwrap_or_default();
                let mut inserted_for_base = 0_usize;
                for alt in tail_alts {
                    if inserted_for_base >= 4 {
                        break;
                    }
                    if alt.term == mb.terms[tail_slot]
                        || alt.term.chars().count() != 1
                        || !alt.term.chars().all(han)
                        || !alt.source_role.is_trusted()
                        || alt
                            .term
                            .chars()
                            .next()
                            .is_some_and(is_clause_final_modal_clitic)
                    {
                        continue;
                    }
                    let mut new_terms = mb.terms.clone();
                    new_terms[tail_slot] = alt.term;
                    if let Ok(Some(rebuilt)) = req.lexicon.compose_selectable_path_with_min_syls(
                        &new_terms,
                        &mb.term_pinyin,
                        min_syls,
                        STAGE1_RECALL_ONLY_MIN_WEIGHT,
                    ) {
                        let score_hint = rebuilt.weight;
                        let term_name = rebuilt.term.clone();
                        insert_pool_cand(
                            req.lexicon,
                            req.raw_pinyin,
                            min_syls,
                            &mut pool,
                            &mut best_idx_by_term,
                            &mut weight_cache,
                            rebuilt,
                            CandidateSource::Substitution,
                            None,
                        )?;
                        mid_priority.push((score_hint, term_name));
                        inserted_for_base += 1;
                    }
                }
            }
            if rank0_base.terms.len() >= 3
                && rank0_base.terms.len() == rank0_base.term_pinyin.len()
            {
                let pen_slot = rank0_base.terms.len() - 2;
                let tail_slot = rank0_base.terms.len() - 1;
                if !rank0_base.term_pinyin[pen_slot].contains(' ')
                    && !rank0_base.term_pinyin[tail_slot].contains(' ')
                    && rank0_base.terms[tail_slot]
                        .chars()
                        .next()
                        .is_some_and(is_clause_final_modal_clitic)
                {
                    let pen_key = (rank0_base.term_pinyin[pen_slot].clone(), 4_usize);
                    if !sub_key_cache.contains_key(&pen_key) {
                        let fetched = req
                            .lexicon
                            .query_dictionary_key(&rank0_base.term_pinyin[pen_slot], 4)
                            .unwrap_or_default();
                        sub_key_cache.insert(pen_key.clone(), fetched);
                    }
                    let tail_key = (rank0_base.term_pinyin[tail_slot].clone(), 6_usize);
                    if !sub_key_cache.contains_key(&tail_key) {
                        let fetched = req
                            .lexicon
                            .query_dictionary_key(&rank0_base.term_pinyin[tail_slot], 6)
                            .unwrap_or_default();
                        sub_key_cache.insert(tail_key.clone(), fetched);
                    }
                    let pen_alts: Vec<Candidate> =
                        sub_key_cache.get(&pen_key).cloned().unwrap_or_default();
                    let tail_alts: Vec<Candidate> =
                        sub_key_cache.get(&tail_key).cloned().unwrap_or_default();
                    let mut pair_inserted = 0_usize;
                    'pair_1p1: for pa in pen_alts.iter().take(3) {
                        if pa.term.chars().count() != 1
                            || !pa.term.chars().all(han)
                            || !pa.source_role.is_trusted()
                        {
                            continue;
                        }
                        for ta in tail_alts.iter() {
                            if pair_inserted >= 6 {
                                break 'pair_1p1;
                            }
                            if ta.term.chars().count() != 1
                                || !ta.term.chars().all(han)
                                || !ta.source_role.is_trusted()
                                || ta
                                    .term
                                    .chars()
                                    .next()
                                    .is_some_and(is_clause_final_modal_clitic)
                            {
                                continue;
                            }
                            let mut new_terms = rank0_base.terms.clone();
                            new_terms[pen_slot] = pa.term.clone();
                            new_terms[tail_slot] = ta.term.clone();
                            if let Ok(Some(rebuilt)) =
                                req.lexicon.compose_selectable_path_with_min_syls(
                                    &new_terms,
                                    &rank0_base.term_pinyin,
                                    min_syls,
                                    STAGE1_RECALL_ONLY_MIN_WEIGHT,
                                )
                            {
                                let score_hint = rebuilt.weight;
                                let term_name = rebuilt.term.clone();
                                insert_pool_cand(
                                    req.lexicon,
                                    req.raw_pinyin,
                                    min_syls,
                                    &mut pool,
                                    &mut best_idx_by_term,
                                    &mut weight_cache,
                                    rebuilt,
                                    CandidateSource::Substitution,
                                    None,
                                )?;
                                mid_priority.push((score_hint, term_name));
                                pair_inserted += 1;
                            }
                        }
                    }
                }
            }
            mid_priority.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            mid_priority.dedup_by(|a, b| a.1 == b.1);
            for (_, term_name) in mid_priority.into_iter().take(2) {
                stage1_hints.priority_neural_terms.insert(term_name);
            }
        }
    }

    let has_na_syl = primary_syls.iter().any(|s| s == "na");
    let has_er_after_first = primary_syls.iter().skip(1).any(|s| s == "er");
    let has_zai_after_first = primary_syls.iter().skip(1).any(|s| s == "zai");

    // Three-way `拿 / 那 / 哪` competition recall (O(1) pre-gated on `has_na_syl`)
    if has_na_syl && (use_pools || (!held_by_dictionary && !req.locks_homepage && syllables >= 4)) {
        let base_count = pool.len().min(8);
        let bases: Vec<Candidate> = pool[..base_count].iter().map(|p| p.0.clone()).collect();
        let mut twin_inserted = 0_usize;
        let mut disposal_inserted = 0_usize;
        'twin_outer: for base in &bases {
            if base.terms.len() < 2 || base.terms.len() != base.term_pinyin.len() {
                continue;
            }
            for (slot, reading) in base.term_pinyin.iter().enumerate() {
                let term = &base.terms[slot];
                if reading.starts_with("na ") {
                    if twin_inserted < 4 {
                        let twin_term = if let Some(rest) = term.strip_prefix('那') {
                            Some(format!("哪{rest}"))
                        } else {
                            term.strip_prefix('哪').map(|rest| format!("那{rest}"))
                        };
                        if let Some(twin_term) = twin_term {
                            let mut preview = String::with_capacity(base.term.len());
                            for (idx, t) in base.terms.iter().enumerate() {
                                if idx == slot {
                                    preview.push_str(&twin_term);
                                } else {
                                    preview.push_str(t);
                                }
                            }
                            if !best_idx_by_term.contains_key(&preview) {
                                let mut new_terms = base.terms.clone();
                                new_terms[slot] = twin_term;
                                if let Ok(Some(rebuilt)) =
                                    req.lexicon.compose_selectable_path_with_min_syls(
                                        &new_terms,
                                        &base.term_pinyin,
                                        min_syls,
                                        STAGE1_RECALL_ONLY_MIN_WEIGHT,
                                    )
                                {
                                    insert_pool_cand(
                                        req.lexicon,
                                        req.raw_pinyin,
                                        min_syls,
                                        &mut pool,
                                        &mut best_idx_by_term,
                                        &mut weight_cache,
                                        rebuilt,
                                        CandidateSource::Substitution,
                                        None,
                                    )?;
                                    twin_inserted += 1;
                                }
                            }
                        }
                    }
                    // S5.1 / C1: Demonstrative-pronoun glued 2-char swap (`那他/那我/...` -> 2-char
                    // `拿他/拿我`), strictly gated on a genuine `F2a` disposal/helplessness pivot.
                    if disposal_inserted < 4
                        && syllables >= 4
                        && term.chars().count() == 2
                        && has_na_disposal_pivot(&base.terms, slot, true)
                    {
                        let mut syl_it = reading.split_ascii_whitespace();
                        let (Some("na"), Some(pron_py), None) =
                            (syl_it.next(), syl_it.next(), syl_it.next())
                        else {
                            continue;
                        };
                        let mut ch_it = term.chars();
                        if let (Some(c0), Some(pron), None) =
                            (ch_it.next(), ch_it.next(), ch_it.next())
                            && matches!(c0, '那' | '哪')
                            && matches!(pron, '我' | '你' | '您' | '他' | '她' | '它' | '咱' | '谁')
                        {
                            let mut preview = String::with_capacity(base.term.len());
                            for (idx, t) in base.terms.iter().enumerate() {
                                if idx == slot {
                                    preview.push('拿');
                                    preview.push(pron);
                                } else {
                                    preview.push_str(t);
                                }
                            }
                            if let Some(&existing_idx) = best_idx_by_term.get(&preview)
                                && pool[existing_idx].0.term_pinyin == base.term_pinyin
                            {
                                continue;
                            }
                            let mut whole_terms = base.terms.clone();
                            whole_terms[slot] = format!("拿{pron}");
                            let mut built = req.lexicon.compose_selectable_path_with_min_syls(
                                &whole_terms,
                                &base.term_pinyin,
                                min_syls,
                                STAGE1_RECALL_ONLY_MIN_WEIGHT,
                            )?;
                            if built.is_none() && !best_idx_by_term.contains_key(&preview) {
                                let mut new_terms = Vec::with_capacity(base.terms.len() + 1);
                                let mut new_readings =
                                    Vec::with_capacity(base.term_pinyin.len() + 1);
                                new_terms.extend_from_slice(&base.terms[..slot]);
                                new_readings.extend_from_slice(&base.term_pinyin[..slot]);
                                new_terms.push("拿".to_owned());
                                new_readings.push("na".to_owned());
                                new_terms.push(pron.to_string());
                                new_readings.push(pron_py.to_owned());
                                new_terms.extend_from_slice(&base.terms[slot + 1..]);
                                new_readings.extend_from_slice(&base.term_pinyin[slot + 1..]);
                                built = req.lexicon.compose_selectable_path_with_min_syls(
                                    &new_terms,
                                    &new_readings,
                                    min_syls,
                                    STAGE1_RECALL_ONLY_MIN_WEIGHT,
                                )?;
                            }
                            if let Some(rebuilt) = built {
                                insert_pool_cand(
                                    req.lexicon,
                                    req.raw_pinyin,
                                    min_syls,
                                    &mut pool,
                                    &mut best_idx_by_term,
                                    &mut weight_cache,
                                    rebuilt,
                                    CandidateSource::Substitution,
                                    None,
                                )?;
                                disposal_inserted += 1;
                            }
                        }
                    }
                    if twin_inserted >= 4 && disposal_inserted >= 4 {
                        break 'twin_outer;
                    }
                } else if syllables >= 4
                    && reading == "na"
                    && matches!(term.as_str(), "那" | "哪")
                    && base.terms.get(slot + 1).is_none_or(|next_t| {
                        !starts_with_demonstrative_classifier(next_t)
                            && (!is_personal_pronoun_term(next_t)
                                || has_na_disposal_pivot(&base.terms, slot, false))
                    })
                    && (slot == 0
                        || matches!(
                            base.terms[slot - 1].as_str(),
                            "别" | "不"
                                | "没"
                                | "真"
                                | "真是"
                                | "总"
                                | "总是"
                                | "又"
                                | "还"
                                | "光"
                                | "净"
                                | "老"
                                | "就"
                                | "也"
                                | "再"
                        ))
                {
                    let mut preview = String::with_capacity(base.term.len());
                    for (idx, t) in base.terms.iter().enumerate() {
                        if idx == slot {
                            preview.push('拿');
                        } else {
                            preview.push_str(t);
                        }
                    }
                    // When `那/哪` + 1-char personal pronoun has a genuine disposal pivot, also
                    // compose the merged 2-char `拿<Pron>` path so full lexical coverage & 2-char
                    // F2a score upgrade an existing 1+1 `拿|他` representation in `pool`.
                    if let Some(next_t) = base.terms.get(slot + 1)
                        && is_personal_pronoun_term(next_t)
                        && !base.term_pinyin[slot + 1].contains(' ')
                        && has_na_disposal_pivot(&base.terms, slot, false)
                    {
                        let mut merged_terms = Vec::with_capacity(base.terms.len() - 1);
                        let mut merged_readings = Vec::with_capacity(base.term_pinyin.len() - 1);
                        merged_terms.extend_from_slice(&base.terms[..slot]);
                        merged_readings.extend_from_slice(&base.term_pinyin[..slot]);
                        merged_terms.push(format!("拿{next_t}"));
                        merged_readings.push(format!("na {}", base.term_pinyin[slot + 1]));
                        merged_terms.extend_from_slice(&base.terms[slot + 2..]);
                        merged_readings.extend_from_slice(&base.term_pinyin[slot + 2..]);
                        if let Ok(Some(rebuilt_2)) =
                            req.lexicon.compose_selectable_path_with_min_syls(
                                &merged_terms,
                                &merged_readings,
                                min_syls,
                                STAGE1_RECALL_ONLY_MIN_WEIGHT,
                            )
                        {
                            insert_pool_cand(
                                req.lexicon,
                                req.raw_pinyin,
                                min_syls,
                                &mut pool,
                                &mut best_idx_by_term,
                                &mut weight_cache,
                                rebuilt_2,
                                CandidateSource::Substitution,
                                None,
                            )?;
                            twin_inserted += 1;
                            if twin_inserted >= 6 {
                                break 'twin_outer;
                            }
                            continue;
                        }
                    }
                    if let Some(&existing_idx) = best_idx_by_term.get(&preview)
                        && pool[existing_idx].0.term_pinyin == base.term_pinyin
                    {
                        continue;
                    }
                    let mut new_terms = base.terms.clone();
                    new_terms[slot] = "拿".to_owned();
                    if let Ok(Some(rebuilt)) = req.lexicon.compose_selectable_path_with_min_syls(
                        &new_terms,
                        &base.term_pinyin,
                        min_syls,
                        STAGE1_RECALL_ONLY_MIN_WEIGHT,
                    ) {
                        insert_pool_cand(
                            req.lexicon,
                            req.raw_pinyin,
                            min_syls,
                            &mut pool,
                            &mut best_idx_by_term,
                            &mut weight_cache,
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
    }

    // L1.4(3): Single-char verb slot homophone + `<V>在` splice recall before locative tail (O(1) pre-gated)
    if has_zai_after_first && use_pools && syllables >= 4 {
        let before_zai_len = pool.len();
        stage1_verb_zai_locative_recall(
            req,
            min_syls,
            &mut pool,
            &mut best_idx_by_term,
            &mut weight_cache,
            &mut zai_word_cache,
        )?;
        for (recalled, _, _, _, _) in pool.iter().skip(before_zai_len) {
            stage1_hints.priority_neural_terms.insert(recalled.term.clone());
        }
    }

    // Negation + `V上` resultative recall (O(1) pre-gated on `mei <syl> shang`)
    let has_mei_shang = primary_syls
        .windows(3)
        .any(|w| w[0] == "mei" && w[2] == "shang");
    if has_mei_shang && !held_by_dictionary && !req.locks_homepage && syllables >= 3 {
        stage1_negation_vshang_recall(
            req,
            &primary_syls,
            min_syls,
            &mut pool,
            &mut best_idx_by_term,
            &mut weight_cache,
            &mut stage1_hints.priority_neural_terms,
        )?;
    }

    // Completive `V完` vs competing homophone recall (O(1) pre-gated on `<syl> wan`)
    let mut completive_wan_cache = HashMap::<String, Option<(String, f32)>>::new();
    let has_wan_after_first = primary_syls.iter().skip(1).any(|s| s == "wan");
    if has_wan_after_first && !held_by_dictionary && !req.locks_homepage && syllables >= 4 {
        stage1_completive_wan_recall(
            req,
            &primary_syls,
            min_syls,
            &mut pool,
            &mut best_idx_by_term,
            &mut weight_cache,
            &mut completive_wan_cache,
            &mut stage1_hints.priority_neural_terms,
        )?;
    }

    // Leading pronoun-glued 2-char fragment resplit (`你该|万|...` -> `你|改完|...`)
    if !held_by_dictionary && !req.locks_homepage && syllables >= 4 {
        stage1_pronoun_glue_resplit_recall(
            req,
            min_syls,
            &mut pool,
            &mut best_idx_by_term,
            &mut weight_cache,
            &mut stage1_hints.priority_neural_terms,
        )?;
    }

    // M3: Symmetric `<Pron>再` / `<Pron>|再`, `再|<V>`, and `>=5`-syl `<V>一下` recall (O(1) pre-gated)
    let has_any_zai = primary_syls.iter().any(|s| s == "zai");
    let ends_with_yi_xia = primary_syls.len() >= 5
        && primary_syls[primary_syls.len() - 2] == "yi"
        && primary_syls[primary_syls.len() - 1] == "xia";
    if (has_any_zai || ends_with_yi_xia)
        && !held_by_dictionary
        && !req.locks_homepage
        && syllables >= 4
    {
        stage1_prospective_zai_resplit_recall(
            req,
            min_syls,
            &mut pool,
            &mut best_idx_by_term,
            &mut weight_cache,
            &mut stage1_hints.priority_neural_terms,
        )?;
    }

    // L1.4(3): Erhua cross-word bridge recall (`而/二` -> `儿` / `X儿`, O(1) pre-gated)
    if has_er_after_first && !held_by_dictionary && !req.locks_homepage && syllables >= 3 {
        stage1_erhua_bridge_recall(
            req,
            min_syls,
            &mut pool,
            &mut best_idx_by_term,
            &mut weight_cache,
            &mut er_compound_cache,
        )?;
    }

    // L2.1: Cross-commit 3~4 char trusted prefix dictionary bridge (strictly direct Han tail only)
    let bridge_heads = if han_ctx
        && syllables >= 2
        && !req.locks_first
        && !req.locks_homepage
        && !req.explicit_literal_in_context
    {
        stage1_cross_commit_prefix_bridge(
            req,
            combined_ctx,
            &primary_syls,
            min_syls,
            &mut pool,
            &mut best_idx_by_term,
            &mut weight_cache,
        )?
    } else {
        Vec::new()
    };

    // L3: Phonetic-bound spoken collocation recall & separable V...O skip recall (never writes `whole_trusted`)
    let mut spoken_scan_cache = HashMap::<String, SpokenPinyinScan>::new();
    stage1_spoken_collocation_recall(
        req,
        held_by_dictionary,
        syllables,
        min_syls,
        &mut pool,
        &mut best_idx_by_term,
        &mut weight_cache,
        &mut spoken_scan_cache,
    )?;
    stage1_separable_vo_recall(
        req,
        held_by_dictionary,
        syllables,
        min_syls,
        &mut pool,
        &mut best_idx_by_term,
        &mut weight_cache,
        &mut spoken_scan_cache,
    )?;

    let mut overlap_pivots = HashSet::<(usize, char)>::new();
    let mut two_syl_word_starts = HashSet::<usize>::new();
    let mut tail_multi_words = HashMap::<String, usize>::new();
    for (cand, _, _, _, _) in &pool {
        if cand.terms.len() != cand.term_pinyin.len() {
            continue;
        }
        if cand.terms.len() >= 2
            && let (Some(last_term), Some(last_reading)) =
                (cand.terms.last(), cand.term_pinyin.last())
        {
            let last_syls = last_reading.split_ascii_whitespace().count();
            if last_syls >= 2
                && last_term.chars().count() == last_syls
                && !is_demonstrative_pronoun_glue_word(last_term)
                && !is_dangling_aux_ba_tail(last_term, last_reading)
                && !is_dangling_prep_pronoun_word(last_term, last_reading)
                && req
                    .lexicon
                    .trusted_term_weight(last_term, last_reading)?
                    .is_some()
            {
                let cov = cand.lexical_coverage.covered_syllables;
                tail_multi_words
                    .entry(last_term.clone())
                    .and_modify(|cur| *cur = (*cur).max(cov))
                    .or_insert(cov);
            }
        }
        let mut offset = 0_usize;
        for (term, reading) in cand.terms.iter().zip(&cand.term_pinyin) {
            let syls = reading.split_ascii_whitespace().count();
            if syls == 2
                && term.chars().count() == 2
                && !is_demonstrative_pronoun_glue_word(term)
                && term.chars().nth(1).is_some_and(|c1| {
                    !is_medial_structural_particle(c1)
                        && !is_clause_final_modal_clitic(c1)
                        && !matches!(c1, '在' | '我' | '你' | '您' | '他' | '她' | '它' | '咱' | '谁')
                })
            {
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
    let stage1_closure_mode = neural_closure_mode(req.document_right_context);

    let clause = association_clause(combined_ctx);
    let (c1, c2) = req.hybrid_lm.char_context_state(combined_ctx);
    let (w1, w2) = req.hybrid_lm.word_context_state(combined_ctx);
    let decayed_pre_states = decayed_pre_clause.map(|(pre_han, char_alpha, word_alpha, word_cap)| {
        let (pre_c1, pre_c2) = req.hybrid_lm.char_context_state(pre_han);
        let (pre_w1, pre_w2) = req.hybrid_lm.word_context_state(pre_han);
        (pre_c1, pre_c2, char_alpha, pre_w1, pre_w2, word_alpha, word_cap)
    });
    let mut span_peek_weight_cache = HashMap::<String, Option<f32>>::new();
    let mut span_top_entries_cache = HashMap::<String, Vec<(f32, String)>>::new();
    let mut pron_consistency_cache = HashMap::<(String, String, bool), (f32, bool)>::new();
    let mut vshang_cache = HashMap::<String, f32>::new();
    if let Some(r0_pos) = pool.iter().position(|(_, _, pr, _, _)| *pr == Some(0))
        && r0_pos != 0
    {
        pool.swap(0, r0_pos);
    }
    let (rank0_pinyin, rank0_term_text, rank0_chars, rank0_term_spans) =
        if req.spoken_collocations.is_some() {
            if let Some((r0_cand, _, _, _, _)) = pool.first() {
                let mut spans = Vec::with_capacity(r0_cand.terms.len());
                let mut off = 0_usize;
                for r in &r0_cand.term_pinyin {
                    let s = r.split_ascii_whitespace().count();
                    spans.push((off, off + s));
                    off += s;
                }
                let chars: Vec<char> = r0_cand.term.chars().collect();
                (r0_cand.pinyin.clone(), r0_cand.term.clone(), chars, spans)
            } else {
                (String::new(), String::new(), Vec::new(), Vec::new())
            }
        } else {
            (String::new(), String::new(), Vec::new(), Vec::new())
        };
    let rank0_terms_len = rank0_term_spans.len();
    if let Some(scorer) = req.spoken_collocations
        && !held_by_dictionary
        && !rank0_pinyin.is_empty()
    {
        // Ensure `rank0_pinyin` is always pre-scanned even when Stage-1 recall is disabled or
        // skipped on short inputs; the 50-candidate loop only consults pre-scanned top pinyins.
        let _ = get_or_scan_spoken_pinyin(scorer, &rank0_pinyin, &mut spoken_scan_cache);
    }
    let mut rank0_chimera_penalty = 0.0_f32;
    let mut rank0_per_char_lp_cache: Option<f32> = None;
    let mut spoken_surface_buf = String::with_capacity(32);
    let mut spoken_used_buf = Vec::<bool>::with_capacity(24);
    let mut spoken_flat_chars = Vec::<char>::with_capacity(24);
    let mut spoken_flat_term_ids = Vec::<usize>::with_capacity(24);
    let mut spoken_term_syl_counts = Vec::<usize>::with_capacity(16);
    let mut spoken_priorities = Vec::<(f32, String)>::new();
    let disposal_ctx_active =
        !held_by_dictionary && han_ctx && syllables == 2 && has_cross_commit_disposal_np(combined_ctx);
    let (bos_c1, bos_c2) = req.hybrid_lm.char_context_state("");
    let mut spatial_vzai_bos_lp = HashMap::<(String, String), f32>::new();
    if han_ctx && !held_by_dictionary {
        for (c, _, _, _, _) in &pool {
            if c.terms.len() >= 2
                && c.terms.len() == c.term_pinyin.len()
                && c.terms[0].chars().count() == 2
                && c.terms[0].ends_with('在')
                && c.term_pinyin[0].ends_with(" zai")
                && c.term_pinyin[0].split_ascii_whitespace().count() == 2
                && !is_non_spatial_verb_zai_word(&c.terms[0])
                && let Some(loc_prefix) = locative_prefix_after_zai(&c.terms, 1)
                && cached_term_weight(
                    req.lexicon,
                    &c.terms[0],
                    &c.term_pinyin[0],
                    &mut weight_cache,
                )?
                .is_some_and(|w| w >= 10_000.0)
            {
                let shared_span = format!("{}{}", c.terms[0], loc_prefix);
                let (bos_lp, _) = req
                    .hybrid_lm
                    .score_char_with_state(bos_c1, bos_c2, &shared_span);
                spatial_vzai_bos_lp
                    .entry((c.pinyin.clone(), loc_prefix))
                    .and_modify(|cur| *cur = cur.max(bos_lp))
                    .or_insert(bos_lp);
            }
        }
    }
    let effective_exact_res =
        has_trusted_or_short_exact_anchor(req.baseline, &whole_trusted, syllables);
    let stage1_right_closed = stage1_closure_mode != NeuralClosureMode::None
        && !req.document_right_context.trim_start().starts_with(['：', ':']);
    let decayed_pre_char_state = decayed_pre_states
        .map(|(pre_c1, pre_c2, char_alpha, _, _, _, _)| (pre_c1, pre_c2, char_alpha));
    let mut delim_stem_cache = HashMap::<(String, String, bool), bool>::new();
    let mut precomputed_stage1_base = Vec::<(f32, bool, f32)>::with_capacity(pool.len());
    let needs_xia_pool_scores = pool
        .iter()
        .any(|(cand, _, _, _, _)| cand.term.ends_with('下'));
    let mut pool_scores = if needs_xia_pool_scores {
        HashMap::<(String, String), (f32, f32, f32)>::with_capacity(pool.len())
    } else {
        HashMap::new()
    };
    fn conj_split_xia_tail<'a>(
        terms: &[String],
        term_pinyin: &'a [String],
        i: usize,
        syl_off: usize,
    ) -> Option<(usize, &'a str, &'a str, bool)> {
        let u = &terms[i];
        let u_syls = term_pinyin[i].split_ascii_whitespace().count();
        let v_syls = term_pinyin[i + 1].split_ascii_whitespace().count();
        let (v_first_syl, split_tail) = if i + 1 == terms.len() - 1
            && v_syls == 2
            && term_pinyin[i + 1].split_ascii_whitespace().nth(1) == Some("xia")
        {
            (term_pinyin[i + 1].split_ascii_whitespace().next()?, false)
        } else if i + 2 == terms.len() - 1 && v_syls == 1 && term_pinyin[i + 2] == "xia" {
            (term_pinyin[i + 1].as_str(), true)
        } else {
            return None;
        };
        let is_conj = |ch: char| matches!(ch, '和' | '与' | '及' | '或' | '且' | '并');
        if i > 0
            && u_syls == 1
            && terms[i - 1].ends_with(['在', '再'])
            && u.chars().count() == 1
            && u.chars().next().is_some_and(is_conj)
        {
            Some((syl_off, term_pinyin[i].as_str(), v_first_syl, split_tail))
        } else if u_syls == 2 && u.chars().count() == 2 {
            let mut chars = u.chars();
            if chars.next().is_some_and(|c0| matches!(c0, '在' | '再'))
                && chars.next().is_some_and(is_conj)
                && let Some(conj_syl) = term_pinyin[i].split_ascii_whitespace().nth(1)
            {
                Some((syl_off + 1, conj_syl, v_first_syl, split_tail))
            } else {
                None
            }
        } else {
            None
        }
    }
    for (cand, _, _, lex_score, _) in &pool {
        let (clp, unk) = if let Some((pre_c1, pre_c2, char_alpha)) = decayed_pre_char_state {
            req.hybrid_lm.score_char_with_decayed_pre_clause_state(
                pre_c1,
                pre_c2,
                char_alpha,
                &cand.term,
            )
        } else {
            req.hybrid_lm.score_char_with_state(c1, c2, &cand.term)
        };
        let mut suppress_pos_pmi = Vec::new();
        let mut any_suppressed = false;
        if needs_xia_pool_scores
            && cand.terms.len() >= 2
            && cand.terms.len() == cand.term_pinyin.len()
        {
            let mut pmi_syl_off = 0_usize;
            for i in 0..(cand.terms.len() - 1) {
                let u_syls = cand.term_pinyin[i].split_ascii_whitespace().count();
                // Restrict 26-key split-word positive-PMI suppression strictly to clause-final
                // `<X>[在|再] | [和|与|及|或|且|并] | <...xia>$` (2-syl or split `1+1`) or merged
                // `[在|再][和|与|及|或|且|并] | <...xia>$` competing with a `'下'` candidate
                // (`你在|和|对虾` / `他们|在和|对虾` / `他们|在|和|对|虾` splitting `核对|下`),
                // protecting valid coordination (`和|朝鲜`, `网联|和|电动`) and incremental
                // `<Pron>在和<人物>$`.
                if let Some((conj_syl_off, _, _, split_tail)) =
                    conj_split_xia_tail(&cand.terms, &cand.term_pinyin, i, pmi_syl_off)
                    && two_syl_word_starts.contains(&conj_syl_off)
                {
                    if suppress_pos_pmi.is_empty() {
                        suppress_pos_pmi.resize(cand.terms.len(), false);
                    }
                    suppress_pos_pmi[i + 1] = true;
                    if split_tail {
                        suppress_pos_pmi[i + 2] = true;
                    }
                    any_suppressed = true;
                }
                pmi_syl_off += u_syls;
            }
        }
        let mut w_pmi = if any_suppressed {
            req.hybrid_lm.score_word_pmi_cross_term_with_state(
                w1,
                w2,
                &cand.terms,
                &suppress_pos_pmi,
            )
        } else {
            req.hybrid_lm
                .score_word_pmi_with_state(w1, w2, &cand.terms)
        };
        if let Some((_, _, _, pre_w1, pre_w2, word_alpha, word_cap)) = decayed_pre_states {
            w_pmi += req
                .hybrid_lm
                .score_first_word_cross_clause_pmi_with_state(
                    pre_w1,
                    pre_w2,
                    word_alpha,
                    &cand.terms,
                )
                .min(word_cap);
        }
        precomputed_stage1_base.push((clp, unk, w_pmi));
        if needs_xia_pool_scores && cand.term.ends_with('下') {
            pool_scores.insert(
                (cand.term.clone(), cand.pinyin.clone()),
                (*lex_score, clp, w_pmi),
            );
        }
    }

    let mut ranked = Vec::with_capacity(pool.len());
    for ((cand, source, primary_rank, lex_score, has_whole_entry), (char_lp, unknown_chars, word_pmi)) in
        pool.into_iter().zip(precomputed_stage1_base)
    {
        let assoc = req
            .association_scorer
            .map_or(0.0, |scorer| scorer(&cand.term, &clause));
        let mut chimera_penalty = 0.0_f32;
        let mut ba_lexical_cancel = 0.0_f32;
        if cand.terms.len() >= 2 && cand.terms.len() == cand.term_pinyin.len() {
            let mut syl_offset = 0_usize;
            let mut prev_tail_char = combined_ctx.chars().next_back().filter(|&c| han(c));
            for i in 0..(cand.terms.len() - 1) {
                let is_last_pair = i + 1 == cand.terms.len() - 1;
                let u = &cand.terms[i];
                let v = &cand.terms[i + 1];
                let u_syls = cand.term_pinyin[i].split_ascii_whitespace().count();
                let v_syls = cand.term_pinyin[i + 1].split_ascii_whitespace().count();
                if u_syls >= 2
                    && v_syls == 1
                    && let Some(u_last_ch) = u.chars().next_back()
                    && let Some(v_ch) = v.chars().next()
                    && v.chars().count() == 1
                {
                    if is_last_pair
                        && is_clause_final_modal_clitic(u_last_ch)
                        && !is_clause_final_modal_clitic(v_ch)
                        && let Some(u_last_syl) = cand.term_pinyin[i].split_ascii_whitespace().last()
                    {
                        let pair_reading = format!("{u_last_syl} {}", cand.term_pinyin[i + 1]);
                        if let Some(w2) = trusted_two_syl_top_weight_cached(
                            req.lexicon,
                            &pair_reading,
                            400.0,
                            &mut two_syl_cache,
                        )? {
                            chimera_penalty += (0.65 * (w2.ln() - 3.5)).clamp(3.0, 6.2);
                        }
                    } else if !is_medial_structural_particle(v_ch)
                        && !is_clause_final_modal_clitic(v_ch)
                    {
                        let mut locked_excess = 0.0_f32;
                        if overlap_pivots.contains(&(syl_offset + u_syls - 1, u_last_ch))
                            && let Some((intra_lp, bigram_theft)) =
                                req.hybrid_lm
                                    .unattested_locked_boundary_stats(prev_tail_char, u, v_ch)
                        {
                            locked_excess = (1.80 * (intra_lp - (-4.2))).clamp(0.0, 8.0)
                                + bigram_theft.clamp(0.0, 3.8);
                            chimera_penalty += locked_excess;
                        }
                        // S4.2: Sentence-final `u(>=2) + v(1)$` unattested cross-boundary char-bigram
                        // backoff theft countermeasure (e.g. `能拉|斯` borrowing foreign `拉+斯`).
                        // Check the cheap in-memory LM excess FIRST so lexicon lookup only triggers
                        // on the rare tail pairs with positive unattested backoff excess (< 0.01 ms).
                        if locked_excess == 0.0
                            && is_last_pair
                            && !is_clause_final_modal_clitic(u_last_ch)
                            && !is_medial_structural_particle(u_last_ch)
                            && !matches!(
                                u_last_ch,
                                '个' | '点'
                                    | '些'
                                    | '次'
                                    | '顿'
                                    | '番'
                                    | '阵'
                                    | '场'
                                    | '笔'
                                    | '把'
                                    | '口'
                                    | '句'
                                    | '声'
                                    | '下'
                                    | '不'
                                    | '没'
                            )
                            && !is_clause_final_modal_clitic(v_ch)
                            && !is_medial_structural_particle(v_ch)
                            && v_ch != '儿'
                            && let Some(u_last_syl) =
                                cand.term_pinyin[i].split_ascii_whitespace().last()
                        {
                            let tail_excess = req
                                .hybrid_lm
                                .unattested_tail_char_bigram_backoff_excess(u, v_ch);
                            if tail_excess > 0.0 {
                                let pair_reading =
                                    format!("{u_last_syl} {}", cand.term_pinyin[i + 1]);
                                let has_pair_word = trusted_two_syl_top_weight_cached(
                                    req.lexicon,
                                    &pair_reading,
                                    STAGE1_RECALL_ONLY_MIN_WEIGHT,
                                    &mut two_syl_cache,
                                )?
                                .is_some()
                                    || req
                                        .lexicon
                                        .peek_top_weight(&pair_reading)?
                                        .is_some_and(|(w, _)| w >= STAGE1_RECALL_ONLY_MIN_WEIGHT);
                                if has_pair_word {
                                    let joined_pair = format!("{u_last_ch}{v_ch}");
                                    let joined_w = if let Some(&cached) = weight_cache
                                        .get(&(joined_pair.clone(), pair_reading.clone()))
                                    {
                                        cached
                                    } else {
                                        let fetched =
                                            req.lexicon.term_weight(&joined_pair, &pair_reading)?;
                                        weight_cache.insert((joined_pair, pair_reading), fetched);
                                        fetched
                                    };
                                    if joined_w.unwrap_or(0.0) < STAGE1_RECALL_ONLY_MIN_WEIGHT {
                                        chimera_penalty += tail_excess;
                                    }
                                }
                            }
                        }
                    }
                } else if u_syls >= 2
                    && v_syls >= 2
                    && let Some(u_last_ch) = u.chars().next_back()
                    && let Some(v_first_ch) = v.chars().next()
                    && let Some(u_last_syl) = cand.term_pinyin[i].split_ascii_whitespace().last()
                    && let Some(v_first_syl) = cand.term_pinyin[i + 1].split_ascii_whitespace().next()
                {
                    // Cross-word `2+2` unattested char-bigram theft (`一气|体测` borrowing `气体`):
                    // trigger ONLY when `u_last+v_first` is a strong Trusted dictionary word AND
                    // either `u` or `v` is strongly dominated (>= 3x) by a homophone word.
                    let cross_excess = req
                        .hybrid_lm
                        .unattested_cross_word_char_bigram_excess(u, v);
                    if cross_excess > 0.0 {
                        let cross_pair = format!("{u_last_ch}{v_first_ch}");
                        let cross_py = format!("{u_last_syl} {v_first_syl}");
                        let cross_w = cached_term_weight(
                            req.lexicon,
                            &cross_pair,
                            &cross_py,
                            &mut weight_cache,
                        )?
                        .unwrap_or(0.0);
                        if cross_w >= 10_000.0 {
                            let u_top = cached_span_peek_top_weight(
                                req.lexicon,
                                &cand.term_pinyin[i],
                                &mut span_peek_weight_cache,
                            )?
                            .unwrap_or(0.0);
                            let u_self = cached_term_weight(
                                req.lexicon,
                                u,
                                &cand.term_pinyin[i],
                                &mut weight_cache,
                            )?
                            .unwrap_or(0.0);
                            let v_top = cached_span_peek_top_weight(
                                req.lexicon,
                                &cand.term_pinyin[i + 1],
                                &mut span_peek_weight_cache,
                            )?
                            .unwrap_or(0.0);
                            let v_self = cached_term_weight(
                                req.lexicon,
                                v,
                                &cand.term_pinyin[i + 1],
                                &mut weight_cache,
                            )?
                            .unwrap_or(0.0);
                            if u_top >= 3.0 * u_self.max(1.0) || v_top >= 3.0 * v_self.max(1.0) {
                                chimera_penalty += cross_excess;
                            }
                        }
                    }
                } else if u_syls == 1
                    && v_syls == 1
                    && let Some(u_ch) = u.chars().next()
                    && u.chars().count() == 1
                    && let Some(v_ch) = v.chars().next()
                    && v.chars().count() == 1
                {
                    let u_modal = is_clause_final_modal_clitic(u_ch);
                    let v_modal = is_clause_final_modal_clitic(v_ch);
                    let u_medial_exempt = is_medial_structural_particle(u_ch)
                        && !(u_ch == '过' && prev_tail_char == Some('的'));
                    let v_medial_exempt = is_medial_structural_particle(v_ch);

                    // G3 lexical protection (C2): ONLY when this `把` actually earned in-beam F2b
                    // (+3.2, single source of truth from `ime-lexicon`) AND `pair_reading` has a
                    // high-weight (>= 9_500.0) trusted `把`-headed non-pronoun, non-glued-object
                    // lexical verb (`把握/把控/把关/...`, never `巴士/把式/把门/把我`), cancel F2b.
                    if u_ch == '把'
                        && cand.term_pinyin[i] == "ba"
                        && ba_lexical_cancel == 0.0
                        && has_f2b_ba_disposal_at(&cand.terms, &cand.term_pinyin, i)
                    {
                        let pair_reading =
                            format!("{} {}", cand.term_pinyin[i], cand.term_pinyin[i + 1]);
                        if trusted_ba_headed_two_syl_top_weight_cached(
                            req.lexicon,
                            &pair_reading,
                            9_500.0,
                            &mut ba_headed_two_syl_cache,
                        )?
                        .is_some()
                        {
                            ba_lexical_cancel =
                                3.2_f32.min(monotonic_construction_bonus(&cand.terms, &cand.term_pinyin));
                        }
                    }

                    if u_modal && !v_modal {
                        // Directional pseudo-modal split guard (L1.2 + SA-01)
                        let pair_reading =
                            format!("{} {}", cand.term_pinyin[i], cand.term_pinyin[i + 1]);
                        let min_w = if is_last_pair { 400.0 } else { 2_500.0 };
                        if let Some(w2) = trusted_two_syl_top_weight_cached(
                            req.lexicon,
                            &pair_reading,
                            min_w,
                            &mut two_syl_cache,
                        )? {
                            let base_pen = if is_last_pair {
                                (0.65 * (w2.ln() - 3.5)).clamp(2.8, 6.0)
                            } else {
                                (0.45 * (w2.ln() - 7.5)).clamp(1.8, 4.8)
                            };
                            if is_last_pair {
                                chimera_penalty += base_pen;
                            } else {
                                let next_is_non_modal_pred = cand
                                    .terms
                                    .get(i + 2)
                                    .is_some_and(|next_t| {
                                        !(next_t.chars().count() == 1
                                            && next_t
                                                .chars()
                                                .next()
                                                .is_some_and(is_clause_final_modal_clitic))
                                    });
                                let is_subject_clause_start =
                                    matches!(v_ch, '我' | '你' | '他' | '她' | '咱')
                                        && next_is_non_modal_pred;
                                if !is_subject_clause_start {
                                    chimera_penalty += 0.5 * base_pen;
                                }
                            }
                        }
                    } else if is_last_pair
                        && matches!(u_ch, '把' | '被' | '替' | '冲' | '拿')
                        && matches!(v_ch, '我' | '你' | '他' | '她' | '它')
                    {
                        // Dangling sentence-final preposition + pronoun competing with a non-dangling 2-char word (`把握`)
                        let pair_reading =
                            format!("{} {}", cand.term_pinyin[i], cand.term_pinyin[i + 1]);
                        if let Some(w2) = non_dangling_two_syl_top_weight_cached(
                            req.lexicon,
                            &pair_reading,
                            2_500.0,
                            &mut non_dangling_two_syl_cache,
                        )? {
                            chimera_penalty += (0.45 * (w2.ln() - 6.0)).clamp(1.8, 4.5);
                        }
                    } else if two_syl_word_starts.contains(&syl_offset)
                        && !u_modal
                        && !(is_last_pair && v_modal)
                        && !u_medial_exempt
                        && !v_medial_exempt
                    {
                        chimera_penalty +=
                            req.hybrid_lm.repelling_singleton_pair_deficit(u_ch, v_ch);
                    }
                }
                if stage1_right_closed
                    && needs_xia_pool_scores
                    && let Some((conj_syl_off, conj_syl, v_first_syl, split_tail)) =
                        conj_split_xia_tail(&cand.terms, &cand.term_pinyin, i, syl_offset)
                    && two_syl_word_starts.contains(&conj_syl_off)
                {
                    // Dangling clause-final `<X>[在|再] | [和|与|及|或|且|并] | <...xia>$`
                    // (2-syl or split `1+1`) or merged `[在|再][和|与|及|或|且|并] | <...xia>$`
                    // splitting a dominant Trusted delimitative verb (`他在|和|对虾$` /
                    // `他们|在和|对虾$` / `他们|在|和|对|虾$` splitting `核对|下`): strictly gated
                    // on `needs_xia_pool_scores`, trailing syllable `"xia"`, and a competing
                    // Trusted delimitative verb stem so normal incremental `<Pron>在和<人物>$`
                    // (`我在和室友/他在和同伴/我在和师傅`) is never touched.
                    let pair_reading = format!("{conj_syl} {v_first_syl}");
                    let mut best_verb_w = 0.0_f32;
                    if req.lexicon.peek_top_weight(&pair_reading)?.is_some() {
                        for e in req.lexicon.query_dictionary_key(&pair_reading, 6)? {
                            if e.source_role.is_trusted()
                                && e.weight >= 10_000.0
                                && e.term.chars().count() == 2
                                && is_delimitative_verb_stem(
                                    req.lexicon,
                                    req.hybrid_lm,
                                    &e.term,
                                    &pair_reading,
                                    true,
                                    &mut delim_stem_cache,
                                    &mut weight_cache,
                                )?
                            {
                                best_verb_w = best_verb_w.max(e.weight);
                            }
                        }
                    }
                    if best_verb_w >= 10_000.0 {
                        let w_tail = if split_tail {
                            let tail_term =
                                format!("{}{}", cand.terms[i + 1], cand.terms[i + 2]);
                            let tail_py = format!(
                                "{} {}",
                                cand.term_pinyin[i + 1], cand.term_pinyin[i + 2]
                            );
                            cached_term_weight(
                                req.lexicon,
                                &tail_term,
                                &tail_py,
                                &mut weight_cache,
                            )?
                            .unwrap_or(0.0)
                        } else {
                            cached_term_weight(
                                req.lexicon,
                                v,
                                &cand.term_pinyin[i + 1],
                                &mut weight_cache,
                            )?
                            .unwrap_or(0.0)
                        };
                        if best_verb_w >= 4.0 * w_tail.max(1.0) {
                            chimera_penalty += (0.65
                                * (best_verb_w.ln() - w_tail.max(1.0).ln()))
                                .clamp(2.8, 4.8);
                        }
                    }
                }
                prev_tail_char = u.chars().next_back().filter(|&c| han(c));
                syl_offset += u_syls;
            }
            // A1.1 & A1.2: Dangling sentence-final `把`, `<aux/adv>+把` glue (`该把`),
            // and 2-char dangling prep+pronoun tail (`没啥把我`) — ONLY at a real right boundary
            // (`stage1_closure_mode != None`), never when editing mid-sentence before Han/alphanumeric
            // continuations (`该把|问题解决`, `该把|API改一下`, `把|东西搬过来`).
            if syllables >= 4 && stage1_closure_mode != NeuralClosureMode::None {
                let last_idx = cand.terms.len() - 1;
                let last_term = &cand.terms[last_idx];
                let last_reading = &cand.term_pinyin[last_idx];
                if last_term == "把" && last_reading == "ba" {
                    let prev_last_ch = cand
                        .terms
                        .get(last_idx.saturating_sub(1))
                        .and_then(|t| t.chars().next_back());
                    let is_classifier_ba = prev_last_ch.is_some_and(|c| {
                        matches!(
                            c,
                            '一' | '两'
                                | '三'
                                | '四'
                                | '五'
                                | '六'
                                | '七'
                                | '八'
                                | '九'
                                | '十'
                                | '几'
                                | '每'
                                | '这'
                                | '那'
                                | '哪'
                                | '个'
                        )
                    });
                    if !is_classifier_ba {
                        chimera_penalty += 2.0;
                    }
                } else if is_dangling_aux_ba_tail(last_term, last_reading) {
                    // Syntactically identical to A1.1 dangling sentence-final `把`: a 2-char
                    // auxiliary/adverb + disposal-preposition `把` glue entry (`该把/要把/能把/...`)
                    // cannot close a clause without an object + verb predicate, while noun/classifier
                    // `把` compounds (`火把/拖把/扫把/一把/两把`) remain untouched.
                    chimera_penalty += 2.8;
                } else if is_dangling_prep_pronoun_word(last_term, last_reading)
                    && let Some(w2) = non_dangling_two_syl_top_weight_cached(
                        req.lexicon,
                        last_reading,
                        2_500.0,
                        &mut non_dangling_two_syl_cache,
                    )?
                {
                    chimera_penalty += (0.60 * (w2.ln() - 4.5)).clamp(2.6, 5.5);
                }
            }
        }
        let standalone_comp_bonus = suppressed_standalone_verb_bonus(
            req.lexicon,
            &cand.terms,
            &cand.term_pinyin,
            &two_syl_word_starts,
            syllables,
        )?;
        let verb_pivot_bonus = verb_pivot_pmi_calibration(
            req.lexicon,
            req.hybrid_lm,
            &cand.terms,
            &cand.term_pinyin,
            &mut zai_word_cache,
        )?;
        let erhua_adhesion = empirical_erhua_adhesion_bonus(
            req.lexicon,
            &cand.terms,
            &cand.term_pinyin,
            &mut erhua_cache,
            &mut er_compound_cache,
        )?;
        let bridge_bonus = bridge_heads
            .iter()
            .filter(|(head, _)| cand.term.starts_with(head.as_str()))
            .map(|(_, w)| (0.45 * (w.ln() - 5.5)).clamp(1.6, 3.8))
            .fold(0.0_f32, f32::max);
        if bridge_bonus > 0.0 {
            stage1_hints.priority_neural_terms.insert(cand.term.clone());
        }
        // S3.3: Non-initial low-weight `拿<classifier>...` pullback (-1.25, keeps chimera_penalized=false)
        let mut non_initial_na_pullback = 0.0_f32;
        if cand.terms.len() == cand.term_pinyin.len() {
            for (term_idx, (t, r)) in cand.terms.iter().zip(&cand.term_pinyin).enumerate() {
                if term_idx > 0
                    && t.starts_with('拿')
                    && r.starts_with("na ")
                    && r.split_ascii_whitespace().count() >= 3
                {
                    let tw = if let Some(&cached) = weight_cache.get(&(t.clone(), r.clone())) {
                        cached
                    } else {
                        let fetched = req.lexicon.term_weight(t, r)?;
                        weight_cache.insert((t.clone(), r.clone()), fetched);
                        fetched
                    };
                    if tw.is_some_and(|w| w < 1_500.0) {
                        let rest = &t['拿'.len_utf8()..];
                        if starts_with_demonstrative_classifier(rest)
                            && let (Some(c1), Some(syl1)) =
                                (rest.chars().next(), r.split_ascii_whitespace().nth(1))
                        {
                            let pair_key = format!("na {syl1}");
                            let dem_term = format!("那{c1}");
                            let verb_term = format!("拿{c1}");
                            let dem_w = if let Some(&cached) =
                                weight_cache.get(&(dem_term.clone(), pair_key.clone()))
                            {
                                cached
                            } else {
                                let fetched = req.lexicon.term_weight(&dem_term, &pair_key)?;
                                weight_cache.insert((dem_term, pair_key.clone()), fetched);
                                fetched
                            };
                            let verb_w = if let Some(&cached) =
                                weight_cache.get(&(verb_term.clone(), pair_key.clone()))
                            {
                                cached
                            } else {
                                let fetched = req.lexicon.term_weight(&verb_term, &pair_key)?;
                                weight_cache.insert((verb_term, pair_key), fetched);
                                fetched
                            };
                            if let Some(dw) = dem_w
                                && dw > 0.0
                                && dw >= 2.5 * verb_w.unwrap_or(0.0)
                            {
                                non_initial_na_pullback += 1.25;
                            }
                        }
                    }
                }
            }
        }
        // Cross-context `<prev_han> + <1-char non-V-zai> | 在 + <locative>` chimera cancellation:
        // only triggers when `bridge_bonus == 0` (excluding genuine 3-char cross-commit nouns like
        // `我的零花` + `钱|在|包里`) AND the pool contains a competing `Trusted` spatial `V在` twin
        // with the exact same pinyin & post-`在` tail that is competitive in context-free BOS
        // (`vzai_bos_lp >= cand_bos_lp - 1.5`), proving the `1-char + 在` candidate only surged
        // via cross-context char-LM + neural theft (e.g. `我想` + `起|在|骏马|背上` stealing `想起`).
        if han_ctx
            && bridge_bonus == 0.0
            && !spatial_vzai_bos_lp.is_empty()
            && cand.terms.len() >= 3
            && cand.terms.len() == cand.term_pinyin.len()
            && cand.terms[0].chars().count() == 1
            && !cand.term_pinyin[0].contains(' ')
            && (cand.terms[1] == "在" || cand.terms[1].starts_with('在'))
            && cand.term_pinyin[1]
                .split_ascii_whitespace()
                .next()
                == Some("zai")
            && let Some(c0) = cand.terms[0].chars().next()
        {
            let loc_prefix = if cand.terms[1] == "在" {
                locative_prefix_after_zai(&cand.terms, 2)
            } else {
                locative_prefix_after_zai(&cand.terms, 1)
                    .map(|s| s.strip_prefix('在').unwrap_or(&s).to_owned())
            };
            if let Some(loc_prefix) = loc_prefix
                && let Some(&vzai_bos_lp) =
                    spatial_vzai_bos_lp.get(&(cand.pinyin.clone(), loc_prefix.clone()))
            {
                let zai_words = trusted_verb_zai_words_cached(
                    req.lexicon,
                    &cand.term_pinyin[0],
                    &mut zai_word_cache,
                )?;
                let has_own = zai_words.iter().any(|(w, _)| w.starts_with(c0));
                if !has_own {
                    let cand_shared_span = format!("{c0}在{loc_prefix}");
                    let (cand_bos_lp, _) =
                        req.hybrid_lm
                            .score_char_with_state(bos_c1, bos_c2, &cand_shared_span);
                    if vzai_bos_lp >= cand_bos_lp - 1.5 {
                        let (ctx_lp, _) = req
                            .hybrid_lm
                            .char_continuation_score(combined_ctx, &cand.terms[0]);
                        let (bos_lp, _) = req.hybrid_lm.char_continuation_score("", &cand.terms[0]);
                        let ctx_theft = (ctx_lp - bos_lp).max(0.0);
                        if ctx_theft >= 2.0 {
                            chimera_penalty += (req.weights.lm_weight + req.weights.neural_weight)
                                * ctx_theft
                                * 0.85
                                + 2.5;
                        }
                    }
                }
            }
        }
        // Classical literary `其|在|<non-locative>` guard (e.g. `其在悲伤` vs `骑在背上`):
        // preserves locative idioms like `其在其中` while demoting ungrammatical `其|在 + adj/noun`.
        if cand.terms.len() >= 3
            && cand.terms[0] == "其"
            && cand.terms[1] == "在"
            && !has_locative_tail_after(&cand.terms, 1)
        {
            chimera_penalty += 2.5;
        }
        // General `给 + <clause conjunction/adverb>` recipient-slot guard (both sentence-final
        // `给同时$` and sentence-medial `给|同时|写报告`, while preserving negated/intransitive
        // verb `不给/没给 + 但是` and attested modifier collocations `给同时进行...`).
        if !held_by_dictionary && cand.terms.len() >= 2 && cand.terms.len() == cand.term_pinyin.len()
        {
            for gei_i in 0..(cand.terms.len() - 1) {
                if cand.terms[gei_i] != "给" {
                    continue;
                }
                let conj_term = &cand.terms[gei_i + 1];
                if !is_clause_conjunction_or_adverb(conj_term.as_str()) {
                    continue;
                }
                let is_sentence_final = gei_i + 2 == cand.terms.len();
                if !is_sentence_final {
                    let preceded_by_intransitive_marker = gei_i > 0
                        && cand.terms[gei_i - 1].chars().next_back().is_some_and(|ch| {
                            matches!(ch, '不' | '没' | '别' | '白' | '少' | '多' | '肯' | '愿')
                        });
                    if preceded_by_intransitive_marker
                        || req
                            .hybrid_lm
                            .has_word_bigram(conj_term.as_str(), cand.terms[gei_i + 2].as_str())
                    {
                        continue;
                    }
                }
                let conj_py = &cand.term_pinyin[gei_i + 1];
                let has_non_conj_homophone = req
                    .lexicon
                    .query_dictionary_key(conj_py, 6)?
                    .into_iter()
                    .any(|e| {
                        e.source_role.is_trusted()
                            && e.weight >= 5_000.0
                            && e.term != *conj_term
                            && !is_clause_conjunction_or_adverb(&e.term)
                    });
                if has_non_conj_homophone {
                    chimera_penalty += if is_sentence_final { 5.0 } else { 5.5 };
                }
            }
        }
        // Negation + locative `N上$` / unattested `没X|上$` chimera guard (`没<名>上` vs `没<动>上`).
        let (neg_shang_pen, _neg_shang_chim) = if !held_by_dictionary {
            negation_locative_shang_penalty(
                req.lexicon,
                &cand,
                &mut vshang_cache,
                &mut weight_cache,
            )?
        } else {
            (0.0, false)
        };
        if neg_shang_pen > 0.0 {
            chimera_penalty += neg_shang_pen;
        }
        // Temporal-aspect contradiction guard (past temporal adverb vs prospective `再+V`/`就行`/`一起+V`).
        if !held_by_dictionary && has_wan_after_first {
            let (temp_pen, _temp_chim) = past_temporal_prospective_clash_penalty(
                req.lexicon,
                &cand,
                &mut completive_wan_cache,
            )?;
            if temp_pen > 0.0 {
                chimera_penalty += temp_pen;
            }
        }
        // M2: Progressive-delimitative (`在` vs `再` + `一下`/`下`) & clause-final cataphoric `V+以下$` calibration.
        // Only M2-A (`V+以下$`) and M2-C2 (`[该/某/各/每]下$`) mark `chimera_penalized`;
        // M2-B and M2-C1 stay independent soft calibrations so valid Page-1 #2 alternatives survive.
        let mut zai_aspect_soft_penalty = 0.0_f32;
        if !held_by_dictionary {
            let (zai_pen, zai_marks_chimera) = progressive_delimitative_and_cataphoric_xia_penalty(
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
                decayed_pre_char_state,
                stage1_right_closed,
                &mut delim_stem_cache,
                &mut weight_cache,
            )?;
            if zai_pen > 0.0 {
                if zai_marks_chimera {
                    chimera_penalty += zai_pen;
                } else {
                    zai_aspect_soft_penalty = zai_pen;
                }
            }
        }
        let (pron_mismatch_penalty, pron_marks_chimera) =
            candidate_pronunciation_consistency_penalty(
                req.lexicon,
                &cand,
                &mut weight_cache,
                &mut span_peek_weight_cache,
                &mut pron_consistency_cache,
            )?;
        let struct_bonus = structured_adjacency::score_candidate(
            structured_slots,
            &cand.term,
            &cand.terms,
        );
        let effective_chimera_for_spoken =
            chimera_penalty + if pron_marks_chimera { pron_mismatch_penalty } else { 0.0 };
        if primary_rank == Some(0) {
            rank0_chimera_penalty = effective_chimera_for_spoken;
        }
        let mut spoken_phrase_bonus = 0.0_f32;
        let mut missing_phrase_parity_bonus = 0.0_f32;
        let mut parity_cap = SPOKEN_PARITY_MAX_BONUS;
        let mut spoken_extra_covered_syls = 0_usize;
        let mut vo_skip_bonus = 0.0_f32;
        if let Some(scorer) = req.spoken_collocations
            && !held_by_dictionary
            && let Some(scan) = spoken_scan_cache.get(&cand.pinyin)
        {
            let same_pinyin_as_rank0 = cand.pinyin == rank0_pinyin;
            // Inheriting `rank0`'s existing prefix chimera penalty (e.g. shared `在+那`) must not
            // suppress a clean `CNIMESC1` idiom/V...O bonus; introducing NEW chimera still blocks.
            let no_extra_chimera = effective_chimera_for_spoken == 0.0
                || (same_pinyin_as_rank0
                    && effective_chimera_for_spoken <= rank0_chimera_penalty + 0.01);
            let mut has_char_map = false;
            if !scan.active_phrase_spans.is_empty()
                && fill_candidate_char_map(
                    &cand,
                    &mut spoken_flat_chars,
                    &mut spoken_flat_term_ids,
                    &mut spoken_term_syl_counts,
                )
            {
                has_char_map = true;
                let len = spoken_flat_chars.len();
                spoken_used_buf.clear();
                spoken_used_buf.resize(len, false);
                for &(start, span_len, ref span_reading) in &scan.active_phrase_spans {
                    if start + span_len > len
                        || spoken_used_buf[start..start + span_len].iter().any(|&u| u)
                    {
                        continue;
                    }
                    // Prevent 2-char colloquial fragments from tearing apart an existing >=3-syl
                    // whole word in rank0 (e.g. `纳闷儿` covering [0,3) vs `门儿` on [1,3)).
                    if span_len == 2
                        && same_pinyin_as_rank0
                        && rank0_term_spans
                            .iter()
                            .any(|&(ts, te)| te - ts >= 3 && ts < start + 2 && te > start)
                    {
                        continue;
                    }
                    spoken_surface_buf.clear();
                    for &ch in &spoken_flat_chars[start..start + span_len] {
                        spoken_surface_buf.push(ch);
                    }
                    let Some(hit) = scorer.phrase_record(span_reading, &spoken_surface_buf) else {
                        continue;
                    };
                    if hit.register_tier == spoken_collocations::RegisterTier::BluntEmotionalSlang
                        || hit.llr_nats <= 0.0
                    {
                        continue;
                    }
                    for flag in &mut spoken_used_buf[start..start + span_len] {
                        *flag = true;
                    }
                    // O(1) `peek_top_weight` fast path (zero Huffman decoding on >95% of spans):
                    // only lazily query top-2 dictionary entries when `peek_w >= 15_000` AND
                    // `spoken_surface_buf` itself matches `peek_w` (preventing self-throttling while
                    // keeping external formal homophones 100% protected).
                    let peek_w = cached_span_peek_top_weight(
                        req.lexicon,
                        span_reading,
                        &mut span_peek_weight_cache,
                    )?
                    .unwrap_or(0.0);
                    let competing_formal_w = if peek_w < SPOKEN_PARITY_FORMAL_WEIGHT {
                        peek_w
                    } else {
                        let self_w = cached_term_weight(
                            req.lexicon,
                            &spoken_surface_buf,
                            span_reading,
                            &mut weight_cache,
                        )?
                        .unwrap_or(0.0);
                        if self_w + 0.5 < peek_w {
                            peek_w
                        } else {
                            let top_entries = cached_span_top_entries(
                                req.lexicon,
                                span_reading,
                                &mut span_top_entries_cache,
                            )?;
                            top_entries
                                .iter()
                                .find(|(_, top_surf)| {
                                    top_surf.as_str() != spoken_surface_buf.as_str()
                                })
                                .map_or(0.0, |(w, _)| *w)
                        }
                    };
                    let rank0_fragmented = same_pinyin_as_rank0
                        && !rank0_term_spans
                            .iter()
                            .any(|&(ts, te)| ts <= start && te >= start + span_len);
                    let rank0_has_same_surface = same_pinyin_as_rank0
                        && rank0_chars
                            .get(start..start + span_len)
                            .is_some_and(|slice| slice.iter().copied().eq(spoken_surface_buf.chars()));
                    let frag_long_safe = span_len >= 3
                        && (rank0_fragmented || rank0_has_same_surface)
                        && competing_formal_w < SPOKEN_PARITY_FORMAL_WEIGHT
                        && hit.allow_stage1_recall
                        && no_extra_chimera;
                    let mut llr = if frag_long_safe {
                        (hit.llr_nats * 3.0).min(SPOKEN_PHRASE_FRAG_LONG_SPAN_MAX_BONUS)
                    } else if span_len >= 3 && competing_formal_w < SPOKEN_PARITY_FORMAL_WEIGHT {
                        (hit.llr_nats * 1.45).min(SPOKEN_PHRASE_LONG_SPAN_MAX_BONUS)
                    } else {
                        hit.llr_nats.min(SPOKEN_PHRASE_SPAN_MAX_BONUS)
                    };
                    if span_len == 2
                        && !effective_ctx
                        && !soft_active
                        && competing_formal_w >= SPOKEN_PHRASE_COLD_FORMAL_WEIGHT
                    {
                        llr = (llr * 0.5).min(1.1);
                    }
                    spoken_phrase_bonus += llr;

                    // Missing whole-entry & low-weight whole-word parity compensation (`SA-P2-02`).
                    let mut crossed_terms = 1_usize;
                    for pos in (start + 1)..(start + span_len) {
                        if spoken_flat_term_ids[pos] != spoken_flat_term_ids[pos - 1] {
                            crossed_terms += 1;
                        }
                    }
                    if hit.allow_stage1_recall
                        && hit.llr_nats >= SPOKEN_PARITY_MIN_LLR
                        && no_extra_chimera
                    {
                        let ctx_formal_limit = if han_ctx {
                            SPOKEN_PARITY_CTX_FORMAL_WEIGHT
                        } else {
                            SPOKEN_PARITY_FORMAL_WEIGHT
                        };
                        let formal_ok = if competing_formal_w < ctx_formal_limit {
                            true
                        } else if han_ctx && rank0_fragmented {
                            true
                        } else if han_ctx {
                            let r0_lp_per_char = *rank0_per_char_lp_cache.get_or_insert_with(|| {
                                let (r0_lp, _) = if let Some((
                                    pre_c1,
                                    pre_c2,
                                    char_alpha,
                                    _,
                                    _,
                                    _,
                                    _,
                                )) = decayed_pre_states
                                {
                                    req.hybrid_lm.score_char_with_decayed_pre_clause_state(
                                        pre_c1,
                                        pre_c2,
                                        char_alpha,
                                        &rank0_term_text,
                                    )
                                } else {
                                    req.hybrid_lm
                                        .score_char_with_state(c1, c2, &rank0_term_text)
                                };
                                r0_lp / (syllables.max(1) as f32)
                            });
                            r0_lp_per_char < -5.2
                        } else {
                            false
                        };
                        if formal_ok {
                            if frag_long_safe {
                                parity_cap = SPOKEN_PARITY_FRAG_LONG_MAX_BONUS;
                            }
                            if crossed_terms >= 2 {
                                let step = if frag_long_safe { 2.5 } else { 2.0 };
                                let span_cap = if frag_long_safe {
                                    SPOKEN_PARITY_FRAG_LONG_MAX_BONUS
                                } else {
                                    SPOKEN_PARITY_MAX_BONUS
                                };
                                missing_phrase_parity_bonus +=
                                    (((crossed_terms - 1) as f32) * step).min(span_cap);
                                for &tid in &spoken_flat_term_ids[start..start + span_len] {
                                    if spoken_term_syl_counts.get(tid).copied().unwrap_or(0) == 1 {
                                        spoken_extra_covered_syls += 1;
                                    }
                                }
                            } else if competing_formal_w < SPOKEN_LOW_WEIGHT_TOP_CAP {
                                let tid = spoken_flat_term_ids[start];
                                if spoken_term_syl_counts.get(tid).copied().unwrap_or(0) == span_len
                                {
                                    let cand_w = cached_term_weight(
                                        req.lexicon,
                                        &spoken_surface_buf,
                                        span_reading,
                                        &mut weight_cache,
                                    )?;
                                    let (thresh, slope, cap) = if frag_long_safe {
                                        (
                                            SPOKEN_LOW_WEIGHT_FRAG_LONG_THRESHOLD,
                                            0.90,
                                            SPOKEN_LOW_WEIGHT_FRAG_LONG_PARITY_MAX,
                                        )
                                    } else {
                                        (
                                            SPOKEN_LOW_WEIGHT_WHOLE_THRESHOLD,
                                            0.70,
                                            SPOKEN_LOW_WEIGHT_PARITY_MAX,
                                        )
                                    };
                                    if let Some(w) = cand_w
                                        && w > 0.0
                                        && w < thresh
                                    {
                                        missing_phrase_parity_bonus +=
                                            ((thresh / w.max(100.0)).ln() * slope).clamp(0.0, cap);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            spoken_phrase_bonus = spoken_phrase_bonus.min(SPOKEN_PHRASE_TOTAL_MAX_BONUS);
            if !scan.active_vo_pairs.is_empty() {
                // Lazy char-map fast path: when there were no phrase spans, inspect only
                // `cand.term.chars()` first (>98% candidates miss in 2ns without ever splitting
                // `term_pinyin`); only fill term/syllable maps when both V & O chars actually match.
                let vo_ready = if has_char_map {
                    true
                } else {
                    spoken_flat_chars.clear();
                    spoken_flat_chars.extend(cand.term.chars());
                    let char_hit = scan.active_vo_pairs.iter().any(|&(i, j, hit)| {
                        j < spoken_flat_chars.len()
                            && spoken_flat_chars[i] == hit.v_char
                            && spoken_flat_chars[j] == hit.o_char
                    });
                    char_hit
                        && fill_candidate_char_map(
                            &cand,
                            &mut spoken_flat_chars,
                            &mut spoken_flat_term_ids,
                            &mut spoken_term_syl_counts,
                        )
                };
                if vo_ready {
                    let vo_match = spoken_collocations::evaluate_precomputed_vo_pairs(
                        &scan.active_vo_pairs,
                        &spoken_flat_chars,
                        &spoken_flat_term_ids,
                        &spoken_term_syl_counts,
                    );
                    vo_skip_bonus = vo_match.bonus.min(spoken_collocations::MAX_VO_SKIP_BONUS);
                    if vo_skip_bonus >= 1.2 && no_extra_chimera {
                        spoken_extra_covered_syls += vo_match.single_anchor_count().min(2);
                    }
                    // Only award swallowed-anchor split parity when `rank0` has a DIFFERENT homophone
                    // character inside a >=2-syl glued word at that anchor (e.g. `叫 != 较`, `家 != 假`),
                    // NEVER when `rank0` already holds the exact same V/O char (e.g. `丢尽了` == `丢`).
                    if vo_skip_bonus >= 1.5
                        && vo_match.has_explicit_intervening
                        && no_extra_chimera
                        && same_pinyin_as_rank0
                    {
                        let v_same =
                            rank0_chars.get(vo_match.v_syl_pos).copied() == Some(vo_match.v_char);
                        let o_same =
                            rank0_chars.get(vo_match.o_syl_pos).copied() == Some(vo_match.o_char);
                        let v_span_len = if vo_match.v_is_single && !v_same {
                            rank0_term_spans
                                .iter()
                                .find(|&&(ts, te)| {
                                    te - ts >= 2
                                        && ts <= vo_match.v_syl_pos
                                        && vo_match.v_syl_pos < te
                                })
                                .map_or(0, |&(ts, te)| te - ts)
                        } else {
                            0
                        };
                        let o_span_len = if vo_match.o_is_single && !o_same {
                            rank0_term_spans
                                .iter()
                                .find(|&&(ts, te)| {
                                    te - ts >= 2
                                        && ts <= vo_match.o_syl_pos
                                        && vo_match.o_syl_pos < te
                                })
                                .map_or(0, |&(ts, te)| te - ts)
                        } else {
                            0
                        };
                        // Tightly scoped 3+ char single-side anchored swallow parity (`+6.0`): offsets
                        // the 3-char lexical split tax only when the opposite anchor is already
                        // matched in `rank0` (leaving 2-char splits untouched at +2.2).
                        let one_sided_3plus_swallow = cand.terms.len() > rank0_terms_len
                            && ((v_span_len >= 3 && o_same) || (o_span_len >= 3 && v_same));
                        if one_sided_3plus_swallow {
                            missing_phrase_parity_bonus += SPOKEN_VO_SPLIT_PARITY_MAX_BONUS;
                            parity_cap = parity_cap.max(SPOKEN_VO_SPLIT_PARITY_MAX_BONUS);
                        } else {
                            let swallowed =
                                usize::from(v_span_len >= 2) + usize::from(o_span_len >= 2);
                            if swallowed > 0 {
                                let vo_split_parity = ((swallowed as f32) * 2.2).min(3.2);
                                missing_phrase_parity_bonus += vo_split_parity;
                            }
                        }
                    }
                }
            }
            // Decision 2A invariant (`D3b` zero extra boost): if the full candidate contains any
            // Tier-2 `BluntEmotionalSlang` entry, passive full-pinyin decoding stays untouched (no
            // censorship or demotion), while all L3 spoken bonuses & extra coverage are strictly 0.
            if (spoken_phrase_bonus > 0.0
                || vo_skip_bonus > 0.0
                || missing_phrase_parity_bonus > 0.0
                || spoken_extra_covered_syls > 0)
                && scorer.is_blunt_emotional_slang_blocked(&cand.term)
            {
                spoken_phrase_bonus = 0.0;
                vo_skip_bonus = 0.0;
                missing_phrase_parity_bonus = 0.0;
                spoken_extra_covered_syls = 0;
            }
            missing_phrase_parity_bonus = missing_phrase_parity_bonus.min(parity_cap);
        }
        let spoken_total_bonus = ((spoken_phrase_bonus + vo_skip_bonus)
            .min(SPOKEN_PHRASE_VO_COMBINED_CAP)
            + missing_phrase_parity_bonus)
            .min(SPOKEN_TOTAL_MAX_BONUS);
        let cross_commit_disposal_bonus = if disposal_ctx_active && !pron_marks_chimera {
            cross_commit_disposal_resultative_bonus(&cand.term)
        } else {
            0.0
        };
        // Converge triple-counted intra-word character frequency inflation (`lex + lm + neural`)
        // on `Decoded` non-modal single-char sentence tails (`此/是/子/时/也` vs `词/事/字/句/页`):
        // compensate part of `ln(top1) - ln(w_tail)` for clean common `Trusted` single-char tails
        // (`w_tail >= 50_000`) at a right boundary, never subsidizing chimera-penalized paths
        // (`能拉|斯`), `1+1` splits that break a competing 2-syllable word, or lower-coverage splits
        // that break a clean multi-char tail word covering the exact same tail surface
        // (`烧|写了一个|字` vs `少写了|一个字`).
        let tail_single_lex_compensation = if !effective_exact_res
            && !held_by_dictionary
            && stage1_closure_mode != NeuralClosureMode::None
            && chimera_penalty == 0.0
            && !pron_marks_chimera
            && syllables >= 4
            && cand.terms.len() >= 2
            && cand.terms.len() == cand.term_pinyin.len()
        {
            let last_idx = cand.terms.len() - 1;
            let last_term = &cand.terms[last_idx];
            let last_reading = &cand.term_pinyin[last_idx];
            let prev_is_one = !cand.term_pinyin[last_idx - 1].contains(' ');
            let prev_is_function = cand.terms[last_idx - 1]
                .chars()
                .next()
                .is_some_and(|c| matches!(c, '个' | '一' | '这' | '那' | '的' | '了'));
            let breaks_tail_two_syl = prev_is_one
                && !prev_is_function
                && syllables >= 2
                && two_syl_word_starts.contains(&(syllables - 2));
            let breaks_higher_cov_multi_tail = tail_multi_words.iter().any(|(tail_w, &max_cov)| {
                max_cov > cand.lexical_coverage.covered_syllables
                    && cand.term.ends_with(tail_w.as_str())
            });
            if !breaks_tail_two_syl
                && !breaks_higher_cov_multi_tail
                && !last_reading.contains(' ')
                && last_term.chars().count() == 1
                && let Some(last_ch) = last_term.chars().next()
                && !is_clause_final_modal_clitic(last_ch)
                && !is_medial_structural_particle(last_ch)
                && let Some((w_tail, top1_w)) =
                    req.lexicon.single_char_entry_weight(last_ch, last_reading)?
                && w_tail >= 50_000.0
                && top1_w > w_tail
            {
                let gap = (top1_w.ln() - w_tail.ln()).max(0.0);
                (TAIL_SINGLE_LEX_DAMP * gap).min(2.2)
            } else {
                0.0
            }
        } else {
            0.0
        };
        // Bounded LM `<eos>` right-boundary penalty when `lattice-lm.bin` encodes explicit `<eos>`
        // transitions (zero-cost no-op on legacy `CNIMELM1` binaries where `has_char_eos() == false`).
        let lm_eos_closure_bonus = if !effective_exact_res
            && !held_by_dictionary
            && !unknown_chars
            && syllables >= 4
            && matches!(
                stage1_closure_mode,
                NeuralClosureMode::Eos | NeuralClosureMode::EosOrSep
            )
            && let Some(eos_lp) = req.hybrid_lm.char_eos_log_prob(&cand.term)
        {
            let w = if stage1_closure_mode == NeuralClosureMode::Eos {
                LM_EOS_WEIGHT_EOS
            } else {
                LM_EOS_WEIGHT_EOS_OR_SEP
            };
            w * (eos_lp - LM_EOS_HEALTHY_CEILING).clamp(-3.5, 0.0)
        } else {
            0.0
        };
        let mid_sentence_modal_suppression = if !effective_exact_res
            && !held_by_dictionary
            && stage1_closure_mode == NeuralClosureMode::None
        {
            mid_sentence_modal_frame_suppression(&cand.terms, &cand.term_pinyin)
        } else {
            0.0
        };
        let stage1 = lex_score
            + req.weights.lm_weight * char_lp
            + req.weights.collocation_weight * word_pmi
            + req.weights.association_weight * assoc
            + struct_bonus
            + standalone_comp_bonus
            + verb_pivot_bonus
            + erhua_adhesion
            + bridge_bonus
            + spoken_total_bonus
            + cross_commit_disposal_bonus
            + tail_single_lex_compensation
            + lm_eos_closure_bonus
            - mid_sentence_modal_suppression
            - non_initial_na_pullback
            - ba_lexical_cancel
            - chimera_penalty
            - zai_aspect_soft_penalty
            - pron_mismatch_penalty;
        if spoken_total_bonus > 0.0 && primary_rank != Some(0) {
            spoken_priorities.push((stage1, cand.term.clone()));
        }
        let is_personal = req.personal_term_ids.contains(&cand.stable_id);
        let mut covered_syllables = cand.lexical_coverage.covered_syllables;
        if cand.terms.len() == cand.term_pinyin.len() {
            let mut selectable_covered = 0_usize;
            for (t, r) in cand.terms.iter().zip(&cand.term_pinyin) {
                let syls = r.split_ascii_whitespace().count();
                if syls >= 2
                    && weight_cache
                        .get(&(t.clone(), r.clone()))
                        .copied()
                        .flatten()
                        .is_some_and(|w| w >= STAGE1_RECALL_ONLY_MIN_WEIGHT)
                {
                    selectable_covered += syls;
                }
            }
            covered_syllables = covered_syllables.max(selectable_covered);
        }
        if spoken_extra_covered_syls > 0 {
            covered_syllables = covered_syllables
                .saturating_add(spoken_extra_covered_syls)
                .min(syllables);
        }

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
            neural_evaluated: false,
            neural_closure: None,
            neural_eos: None,
            neural_closure_bonus: 0.0,
            user_score: 0.0,
            subword_user_score: 0.0,
            final_score: stage1,
            is_personal,
            has_whole_entry,
            chimera_penalized: chimera_penalty > 0.0 || pron_marks_chimera,
            spoken_total_bonus,
        });
        stage1_hints.pron_mismatch_penalties.push(pron_mismatch_penalty);
        stage1_hints.pron_chimeras.push(pron_marks_chimera);
        stage1_hints
            .zai_aspect_soft_penalized
            .push(zai_aspect_soft_penalty > 0.0);
    }

    if !spoken_priorities.is_empty() {
        spoken_priorities.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (_, term) in spoken_priorities.into_iter().take(SPOKEN_PRIORITY_NEURAL_MAX) {
            stage1_hints.priority_neural_terms.insert(term);
        }
    }

    Ok((ranked, whole_trusted, stage1_hints))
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

#[allow(clippy::too_many_arguments)]
fn stage2_score_contextual(
    req: &EngineRequest<'_>,
    candidates: &mut [RankedCandidate],
    whole_trusted: &HashMap<String, bool>,
    combined_ctx: &str,
    soft_clause: &str,
    soft_weight: f32,
    syllables: usize,
    han_ctx: bool,
    structured_slots: &StructuredContextSlots,
    stage1_hints: &Stage1Hints,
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
    let effective_neural_weight = effective_neural_weight_for_soft_carry(
        req.weights.neural_weight,
        soft_clause,
        soft_weight,
    );

    let non_han_struct = has_engaged_non_han_struct(structured_slots, candidates);
    let skip_unk_boundary_neural =
        !han_ctx && !soft_active && non_han_struct && syllables <= 2;
    let effective_exact_res =
        has_trusted_or_short_exact_anchor(req.baseline, whole_trusted, syllables);
    let exact_disposal_closure = effective_exact_res
        && han_ctx
        && syllables == 2
        && has_cross_commit_disposal_np(combined_ctx);
    let closure_mode = if effective_exact_res && !exact_disposal_closure {
        NeuralClosureMode::None
    } else {
        neural_closure_mode(req.document_right_context)
    };
    let multi_tail_closure_scale = if exact_disposal_closure {
        0.90
    } else if syllables >= 4 {
        DECODED_CLOSURE_SCALE_MULTI_TAIL_LONG
    } else {
        DECODED_CLOSURE_SCALE_MULTI_TAIL_SHORT
    };
    let single_tail_closure_scale = decoded_single_tail_closure_scale(
        syllables,
        req.hybrid_lm.has_char_eos(),
        closure_mode,
    );
    if effective_neural_weight > 0.0 && !skip_unk_boundary_neural {
        run_neural_tree_with_hints(
            req.neural,
            neural_ctx,
            candidates,
            &stage1_order,
            req.weights.neural_top_k,
            req.weights.neural_edge_budget,
            syllables,
            stage1_hints,
            closure_mode,
            multi_tail_closure_scale,
            single_tail_closure_scale,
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

    let subword_scores = compute_bounded_subword_scores(
        req,
        candidates,
        syllables,
        held_by_dictionary,
        stage1_hints,
    );

    for (idx, rc) in candidates.iter_mut().enumerate() {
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
        let subword_boost = subword_scores.get(idx).copied().unwrap_or(0.0);
        rc.user_score = user_boost;
        rc.subword_user_score = subword_boost;
        let pron_pen = stage1_hints
            .pron_mismatch_penalties
            .get(idx)
            .copied()
            .unwrap_or(0.0);
        let base_score = if held_by_dictionary {
            let is_trusted_whole_cand = is_trusted_whole(whole_trusted, &rc.candidate.term)
                || ((rc.has_whole_entry || whole_entry(&rc.candidate))
                    && rc.candidate.source_role.is_trusted());
            let whole_bonus = if syllables == 2 && is_trusted_whole_cand {
                2.0
            } else {
                0.0
            };
            rc.lexical_score + whole_bonus + 1.25 * rc.char_lp + 0.25 * rc.neural_score - pron_pen
        } else {
            rc.stage1_score + effective_neural_weight * rc.neural_score
        };
        rc.final_score = base_score + req.weights.user_weight * user_boost + subword_boost
            - ephemeral_penalty(req, rc.candidate.stable_id);
    }
    if !held_by_dictionary {
        apply_zai_twin_neural_prior_calibration(
            candidates,
            &stage1_hints.zai_aspect_soft_penalized,
            effective_neural_weight,
            han_ctx,
        );
    }
}

fn compute_bounded_subword_scores(
    req: &EngineRequest<'_>,
    candidates: &[RankedCandidate],
    syllables: usize,
    held_by_dictionary: bool,
    stage1_hints: &Stage1Hints,
) -> Vec<f32> {
    let mut scores = vec![0.0_f32; candidates.len()];
    let slot_cap = req.weights.subword_slot_cap;
    let sent_cap = req.weights.subword_sentence_cap;
    if slot_cap <= 0.0 || sent_cap <= 0.0 {
        return scores;
    }

    let Some(ud) = req.user_data else {
        return scores;
    };
    if !ud.learning_enabled()
        || held_by_dictionary
        || req.baseline.kind != CandidateResolutionKind::Decoded
        || syllables < 3
    {
        return scores;
    }

    let is_pron_chimera =
        |idx: usize| stage1_hints.pron_chimeras.get(idx).copied().unwrap_or(false);

    let mut trusted_cache: HashMap<(&str, &str), bool> = HashMap::new();
    let mut cand_slots: Vec<Vec<(usize, &str, &str)>> = vec![Vec::new(); candidates.len()];
    let mut span_rivals: HashMap<(usize, &str), Vec<&str>> = HashMap::new();

    for (idx, rc) in candidates.iter().enumerate() {
        if rc.candidate.terms.len() < 2
            || rc.candidate.terms.len() != rc.candidate.term_pinyin.len()
            || rc.chimera_penalized
            || rc.unknown_chars
            || is_pron_chimera(idx)
            || rc.covered_syllables * 4 < syllables * 3
        {
            continue;
        }
        let mut syl_offset = 0_usize;
        for (term, reading) in rc.candidate.terms.iter().zip(&rc.candidate.term_pinyin) {
            let n_syl = reading.split_ascii_whitespace().count();
            if n_syl == 2 && is_subword_personalizable_2c(term, reading) {
                let is_trusted = *trusted_cache
                    .entry((term.as_str(), reading.as_str()))
                    .or_insert_with(|| {
                        req.lexicon
                            .trusted_term_weight(term, reading)
                            .ok()
                            .flatten()
                            .is_some()
                    });
                if is_trusted {
                    cand_slots[idx].push((syl_offset, reading.as_str(), term.as_str()));
                    let group = span_rivals
                        .entry((syl_offset, reading.as_str()))
                        .or_default();
                    if !group.contains(&term.as_str()) {
                        group.push(term.as_str());
                    }
                }
            }
            syl_offset = syl_offset.saturating_add(n_syl);
        }
    }

    let mut eff_counts: HashMap<(&str, &str), f32> = HashMap::new();
    for (&(_span_start, reading), terms) in &span_rivals {
        if terms.len() < 2 {
            continue;
        }
        for &term in terms {
            eff_counts.entry((term, reading)).or_insert_with(|| {
                let sub_id = ime_lexicon::stable_candidate_id(term, reading);
                let c_ctx = ud.candidate_choice_count(sub_id, true, req.time_bucket, false);
                let c_no_ctx = ud.candidate_choice_count(sub_id, false, req.time_bucket, false);
                let c_sub = ud.subword_choice_count(sub_id, req.time_bucket, false);
                c_ctx + 0.90 * c_no_ctx + 0.90 * c_sub
            });
        }
    }

    if eff_counts.is_empty() {
        return scores;
    }

    const SUBWORD_ALPHA: f32 = 0.55;
    for (idx, slots) in cand_slots.iter().enumerate() {
        if slots.is_empty() {
            continue;
        }
        let mut total_boost = 0.0_f32;
        for &(span_start, reading, term) in slots {
            let Some(rivals) = span_rivals.get(&(span_start, reading)) else {
                continue;
            };
            if rivals.len() < 2 {
                continue;
            }
            let n_t = eff_counts.get(&(term, reading)).copied().unwrap_or(0.0);
            if n_t < 1.75 {
                continue;
            }
            let mut n_rival = 0.0_f32;
            for &other in rivals {
                if other != term {
                    let c = eff_counts.get(&(other, reading)).copied().unwrap_or(0.0);
                    if c > n_rival {
                        n_rival = c;
                    }
                }
            }
            if n_t >= 1.5 * n_rival + 0.75 {
                let b_k = (SUBWORD_ALPHA * ((n_t + 1.0) / (n_rival + 1.0)).ln())
                    .clamp(0.0, slot_cap);
                total_boost += b_k;
            }
        }
        scores[idx] = total_boost.min(sent_cap);
    }

    scores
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
            let req_lead = soft_exact_yield_margin(weights.exact_yield_margin, soft_weight);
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

#[allow(dead_code)]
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

#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn select_top_candidate_with_soft_carry(
    req: &EngineRequest<'_>,
    candidates: &[RankedCandidate],
    whole_trusted: &HashMap<String, bool>,
    combined_ctx: &str,
    han_ctx: bool,
    soft_weight: f32,
    syllables: usize,
    structured_slots: &StructuredContextSlots,
) -> usize {
    select_top_candidate_with_soft_carry_and_hints(
        req,
        candidates,
        whole_trusted,
        combined_ctx,
        han_ctx,
        soft_weight,
        syllables,
        structured_slots,
        &Stage1Hints::default(),
    )
}

#[allow(clippy::too_many_arguments)]
fn select_top_candidate_with_soft_carry_and_hints(
    req: &EngineRequest<'_>,
    candidates: &[RankedCandidate],
    whole_trusted: &HashMap<String, bool>,
    combined_ctx: &str,
    han_ctx: bool,
    soft_weight: f32,
    syllables: usize,
    structured_slots: &StructuredContextSlots,
    stage1_hints: &Stage1Hints,
) -> usize {
    select_top_candidate_with_soft_carry_clause_and_hints(
        req,
        candidates,
        whole_trusted,
        combined_ctx,
        "",
        han_ctx,
        soft_weight,
        syllables,
        structured_slots,
        stage1_hints,
    )
}

#[allow(clippy::too_many_arguments)]
fn select_top_candidate_with_soft_carry_clause_and_hints(
    req: &EngineRequest<'_>,
    candidates: &[RankedCandidate],
    whole_trusted: &HashMap<String, bool>,
    _combined_ctx: &str,
    soft_clause: &str,
    han_ctx: bool,
    soft_weight: f32,
    syllables: usize,
    structured_slots: &StructuredContextSlots,
    stage1_hints: &Stage1Hints,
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
    let exact_res = has_trusted_or_short_exact_anchor(req.baseline, whole_trusted, syllables);
    let held_by_dictionary = exact_res && !effective_ctx && syllables < 3;

    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_by(|&a, &b| {
        candidates[b]
            .final_score
            .total_cmp(&candidates[a].final_score)
            .then_with(|| a.cmp(&b))
    });

    let is_pron_chimera =
        |idx: usize| stage1_hints.pron_chimeras.get(idx).copied().unwrap_or(false);
    // A phonetically impossible cross-reading composition (`行|动` under `hang dong`, `长|度`
    // under `zhang du`, `勒|索` under `lei suo`) must yield to any phonetically valid candidate
    // even when neural context strongly favors the alternative-reading word.
    if is_pron_chimera(rank0_idx)
        && let Some(clean_idx) = order.iter().copied().find(|&idx| {
            let cand = &candidates[idx];
            idx != rank0_idx && !cand.unknown_chars && !is_pron_chimera(idx)
        })
    {
        return clean_idx;
    }

    if rank0_penalized {
        if let Some(challenger_idx) = order.iter().copied().find(|&idx| {
            let cand = &candidates[idx];
            idx != rank0_idx
                && !cand.unknown_chars
                && !cand.chimera_penalized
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
                    && !candidates[idx].chimera_penalized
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
    let eff_nw = effective_neural_weight_for_soft_carry(
        req.weights.neural_weight,
        soft_clause,
        soft_weight,
    );
    let rank0_ends_multi = rank0
        .candidate
        .terms
        .last()
        .is_some_and(|t| t.chars().count() >= 2);
    let is_same_final_tail = |cand: &RankedCandidate| -> bool {
        if cand.candidate.pinyin == rank0.candidate.pinyin
            && contrasts_single_zai_char(&cand.candidate.term, &rank0.candidate.term)
        {
            return false;
        }
        !exact_res
            && ((rank0_ends_multi && cand.candidate.terms.last() == rank0.candidate.terms.last())
                || (syllables >= 4
                    && shares_last_k_chars(&cand.candidate.term, &rank0.candidate.term, 2))
                || (cand.candidate.term.chars().next_back()
                    == rank0.candidate.term.chars().next_back()
                    && rank0
                        .candidate
                        .term
                        .chars()
                        .next_back()
                        .is_some_and(|ch| {
                            is_medial_structural_particle(ch) || is_clause_final_modal_clitic(ch)
                        })))
    };
    // Only treat `cand.neural_closure_bonus - rank0.neural_closure_bonus` as the closure delta
    // inside `lead` when BOTH candidates were actually scored with right-boundary closure. An
    // unscored candidate (`neural_closure == None`) inherited `floor` rather than `bonus = 0.0`,
    // so subtracting `-eff_nw * rank0.neural_closure_bonus` would falsely double-penalize it.
    let closure_signed_delta_for = |cand: &RankedCandidate| -> f32 {
        if cand.neural_closure.is_some() && rank0.neural_closure.is_some() {
            eff_nw * (cand.neural_closure_bonus - rank0.neural_closure_bonus)
        } else {
            0.0
        }
    };
    // Preserve raw `final_score` ordering among challengers ranked above `rank0` (so two
    // competing non-`rank0` challengers keep their closure-informed order, e.g. `发了一通脾气`
    // over `发了一桶脾气`), while still visiting any `same_final_tail` candidate whose raw
    // `final_score` was pulled behind `rank0_idx` solely by negative closure noise on an
    // identical tail (`我又申请了个` vs `我有申请了个`).
    let mut seen_rank0 = false;
    for idx in order {
        if idx == rank0_idx {
            seen_rank0 = true;
            continue;
        }
        let cand = &candidates[idx];
        if seen_rank0
            && (!is_same_final_tail(cand)
                || (cand.final_score - rank0.final_score - closure_signed_delta_for(cand)) <= 0.0)
        {
            continue;
        }
        if cand.unknown_chars || is_pron_chimera(idx) {
            continue;
        }
        // Do not promote a `chimera_penalized` non-`rank0` candidate (e.g. a modal-clitic split)
        // when a clean same-reading non-chimera candidate with strictly higher lexical coverage
        // (8/8 vs 6/8) either sits close behind or already qualifies to cleanly replace `rank0`.
        if !exact_res
            && cand.chimera_penalized
            && candidates.iter().any(|clean| {
                !clean.unknown_chars
                    && !clean.chimera_penalized
                    && clean.candidate.pinyin == cand.candidate.pinyin
                    && clean.covered_syllables > cand.covered_syllables
                    && ((cand.final_score - clean.final_score) <= 2.5
                        || (rank0.chimera_penalized
                            && clean.covered_syllables >= rank0.covered_syllables
                            && clean.final_score >= rank0.final_score + 0.25))
            })
        {
            continue;
        }
        if cand.source != CandidateSource::Primary
            && ends_stranded_with_lm(&cand.candidate.terms, req.hybrid_lm)
        {
            continue;
        }
        let soft_active = soft_weight > 0.0;
        let is_lexicon_backed = cand.source == CandidateSource::Primary
            || cand.has_whole_entry
            || is_trusted_whole(whole_trusted, &cand.candidate.term);
        let rank0_trusted = is_trusted_whole(whole_trusted, &rank0.candidate.term);
        let lead = cand.final_score - rank0.final_score;
        let neural_delta = cand.neural_score - rank0.neural_score;
        let char_lp_delta = cand.char_lp - rank0.char_lp;
        let subword_user_delta = cand.subword_user_score - rank0.subword_user_score;
        let select_closure_mode = if exact_res {
            NeuralClosureMode::None
        } else {
            neural_closure_mode(req.document_right_context)
        };
        let rank0_modal_tail = rank0
            .candidate
            .term
            .chars()
            .next_back()
            .is_some_and(is_clause_final_modal_clitic);
        let cand_modal_tail = cand
            .candidate
            .term
            .chars()
            .next_back()
            .is_some_and(is_clause_final_modal_clitic);
        let protect_rank0_modal =
            select_closure_mode != NeuralClosureMode::None && rank0_modal_tail && !cand_modal_tail;
        let closure_delta = cand
            .neural_closure
            .zip(rank0.neural_closure)
            .map(|(c, r)| c - r);
        let rank0_bad_tail_closure = rank0.neural_closure.is_some_and(|c| c <= -3.0)
            && rank0.neural_eos.is_some_and(|e| e <= -5.5)
            && closure_delta.is_some_and(|d| d >= 2.1);
        let modal_vs_healthy_multi_tail = !exact_res
            && cand_modal_tail
            && !rank0_modal_tail
            && rank0_ends_multi
            && !rank0_bad_tail_closure;
        let tail_closure_same_prefix_1 = !exact_res
            && !cand.chimera_penalized
            && !protect_rank0_modal
            && cand.candidate.pinyin == rank0.candidate.pinyin
            && cand.covered_syllables >= rank0.covered_syllables
            && shares_n_minus_k_char_prefix(&cand.candidate.term, &rank0.candidate.term, 1)
            && closure_delta.is_some_and(|d| d >= 2.0)
            && neural_delta > 0.0;
        let tail_closure_modal_rescue = !exact_res
            && !rank0_trusted
            && syllables >= 4
            && !cand.chimera_penalized
            && cand_modal_tail
            && !rank0_modal_tail
            && rank0.candidate.terms.last().is_some_and(|t| t.chars().count() == 2)
            && cand.candidate.pinyin == rank0.candidate.pinyin
            && rank0
                .covered_syllables
                .saturating_sub(cand.covered_syllables)
                <= 2
            && shares_n_minus_k_char_prefix(&cand.candidate.term, &rank0.candidate.term, 2)
            && rank0_bad_tail_closure
            && neural_delta > 0.0;
        let rank0_unshared_longs = stage1_hints
            .low_weight_long_terms
            .get(&rank0.candidate.term);
        let rank0_has_very_low_glue = rank0_unshared_longs.is_some_and(|subs| {
            subs.iter().any(|(sub_t, w)| {
                !cand.candidate.terms.contains(sub_t)
                    && *w < 1_500.0
                    && is_function_glue_long_term(sub_t)
            })
        });
        let rank0_has_any_unshared_low = rank0_unshared_longs.is_some_and(|subs| {
            subs.iter()
                .any(|(sub_t, w)| !cand.candidate.terms.contains(sub_t) && *w < 8_000.0)
        });
        let cand_has_glue_long = cand
            .candidate
            .terms
            .iter()
            .any(|t| t.chars().count() >= 3 && is_function_glue_long_term(t));
        let rank0_low_weight_very_low = !exact_res
            && syllables >= 4
            && !cand.chimera_penalized
            && !cand_has_glue_long
            && !protect_rank0_modal
            && cand.candidate.pinyin == rank0.candidate.pinyin
            && cand.covered_syllables + 1 >= rank0.covered_syllables
            && rank0_has_very_low_glue
            && neural_delta >= 1.2;
        let rank0_low_weight_mid = !exact_res
            && syllables >= 4
            && !cand.chimera_penalized
            && !cand_has_glue_long
            && !protect_rank0_modal
            && cand.candidate.pinyin == rank0.candidate.pinyin
            && cand.covered_syllables >= rank0.covered_syllables
            && rank0_has_any_unshared_low
            && neural_delta >= 1.8;
        let rank0_chimera_relief = !exact_res
            && rank0.chimera_penalized
            && !cand.chimera_penalized
            && !protect_rank0_modal
            && cand.candidate.pinyin == rank0.candidate.pinyin
            && (cand.covered_syllables >= rank0.covered_syllables
                || (rank0.candidate.term.ends_with('下')
                    && cand.candidate.term.ends_with('下')
                    && rank0
                        .covered_syllables
                        .saturating_sub(cand.covered_syllables)
                        <= 2
                    && (rank0_bad_tail_closure || neural_delta > 0.0)));
        let cand_construction =
            monotonic_construction_bonus(&cand.candidate.terms, &cand.candidate.term_pinyin);
        let rank0_construction =
            monotonic_construction_bonus(&rank0.candidate.terms, &rank0.candidate.term_pinyin);
        let mut required = if !exact_res {
            if rank0_low_weight_very_low {
                0.04
            } else if rank0_chimera_relief {
                0.25
            } else if rank0_low_weight_mid {
                0.45
            } else {
                req.weights.promotion_margin
            }
        } else if soft_active {
            if is_lexicon_backed {
                soft_exact_lexicon_margin(soft_weight)
            } else {
                soft_exact_yield_margin(req.weights.exact_yield_margin, soft_weight)
            }
        } else {
            2.0
        };
        if !exact_res
            && !rank0_trusted
            && (!cand.chimera_penalized || rank0.chimera_penalized)
            && !protect_rank0_modal
            && cand.candidate.pinyin == rank0.candidate.pinyin
            && cand.covered_syllables >= rank0.covered_syllables
            && cand.spoken_total_bonus >= 1.5
            && rank0.spoken_total_bonus == 0.0
        {
            required = required.min(0.55);
        }
        let is_single_zai_twin = cand.candidate.pinyin == rank0.candidate.pinyin
            && contrasts_single_zai_char(&cand.candidate.term, &rank0.candidate.term);
        let is_same_frame_zai_contrast =
            is_single_zai_twin && cand.candidate.term_pinyin == rank0.candidate.term_pinyin;
        let same_frame_cov_ok = cand.covered_syllables == rank0.covered_syllables
            && (cand.covered_syllables == syllables
                || (is_same_frame_zai_contrast
                    && syllables >= 4
                    && cand.covered_syllables + 1 == syllables));
        if !exact_res
            && !protect_rank0_modal
            && !cand.chimera_penalized
            && rank0_construction == 0.0
            && cand.candidate.pinyin == rank0.candidate.pinyin
        {
            if cand.candidate.term_pinyin == rank0.candidate.term_pinyin {
                if let Some(diff_slot_syls) =
                    single_differing_multi_syllable_slot_syls(&cand.candidate, &rank0.candidate)
                {
                    if same_frame_cov_ok
                        && neural_delta > 0.35
                        && (char_lp_delta >= -0.50 || is_same_frame_zai_contrast)
                    {
                        required = required.min(req.weights.same_frame_rival_margin);
                    }
                    if diff_slot_syls == 2
                        && subword_user_delta > 0.25
                        && cand.covered_syllables * 4 >= syllables * 3
                        && cand.covered_syllables >= rank0.covered_syllables
                    {
                        required = required.min(0.25);
                    }
                } else if is_same_frame_zai_contrast && same_frame_cov_ok && neural_delta > 0.35 {
                    required = required.min(req.weights.same_frame_rival_margin);
                }
            } else if is_single_zai_twin
                && syllables >= 4
                && cand.covered_syllables >= rank0.covered_syllables
                && cand.covered_syllables + 1 >= syllables
                && neural_delta > 0.0
            {
                // Same-pinyin `在↔再` twin whose segmentation differs only by lexicon gluing
                // (e.g. `你|再测试下` 4/5 vs `你|在测试|下` 3/5) with strictly non-lower coverage
                // and positive neural preference uses the same-frame rival margin.
                required = required.min(req.weights.same_frame_rival_margin);
            }
        }
        // S3.2 / C2: Fair arbitration between sibling candidates sharing the same monotonic
        // construction frame (>= 3.2 covers F2b `把` disposal as well as F1a~F1d / F2a / F2d).
        if !exact_res
            && syllables >= 5
            && !cand.chimera_penalized
            && !protect_rank0_modal
            && cand.candidate.pinyin == rank0.candidate.pinyin
            && cand.covered_syllables >= rank0.covered_syllables
            && rank0_construction >= 3.2
            && cand_construction >= 3.2
        {
            required = required.min(0.50);
        }
        // When BOTH syntactic construction frame (>= 3.2 vs 0.0) AND Stage-2 neural LM
        // (`neural_delta < 0.0`) agree on `rank0`, prevent uncontextualized BOS char-LM skew
        // (e.g. `那他一点办法没有` vs `拿他一点办法没有`) from overthrowing `rank0` on Stage-1 prior alone.
        if !exact_res
            && !rank0.chimera_penalized
            && rank0_construction >= 3.2
            && cand_construction == 0.0
            && neural_delta < 0.0
        {
            required += 1.0;
        }
        if tail_closure_same_prefix_1 {
            let catastrophic_tail = rank0.neural_closure.is_some_and(|c| c <= -4.5)
                && closure_delta.is_some_and(|d| d >= 3.0);
            required = required.min(if catastrophic_tail { 0.05 } else { 0.35 });
        } else if tail_closure_modal_rescue {
            required = required.min(0.35);
        } else if !exact_res
            && select_closure_mode == NeuralClosureMode::None
            && rank0_modal_tail
            && !cand_modal_tail
            && !cand.chimera_penalized
            && cand.candidate.pinyin == rank0.candidate.pinyin
            && cand.covered_syllables >= rank0.covered_syllables
        {
            // Mid-sentence right context revoked Stage-0's context-blind modal frame bonus on
            // `rank0`, so a clean non-modal continuation needs only a light margin to take #1.
            required = required.min(0.25);
        }
        let construction_exempt_frag = cand_construction >= 2.8
            && rank0
                .covered_syllables
                .saturating_sub(cand.covered_syllables)
                <= 2
            && rank0_has_function_glue_word(&rank0.candidate);
        let zai_resplit_exempt_frag =
            !exact_res && is_function_zai_glue_resplit(&cand.candidate, &rank0.candidate);
        let chimera_bad_closure_exempt_frag = !exact_res
            && rank0.chimera_penalized
            && !cand.chimera_penalized
            && !protect_rank0_modal
            && cand.candidate.pinyin == rank0.candidate.pinyin
            && ((rank0_bad_tail_closure && cand.covered_syllables + 1 >= rank0.covered_syllables)
                || (rank0.candidate.term.ends_with('下')
                    && cand.candidate.term.ends_with('下')
                    && rank0
                        .covered_syllables
                        .saturating_sub(cand.covered_syllables)
                        <= 2
                    && (rank0_bad_tail_closure || neural_delta > 0.0)));
        if !cand.has_whole_entry
            && cand.covered_syllables < rank0.covered_syllables
            && !construction_exempt_frag
            && !zai_resplit_exempt_frag
            && !chimera_bad_closure_exempt_frag
            && !rank0_low_weight_very_low
            && !tail_closure_modal_rescue
        {
            required += req.weights.fragmentation_margin
                * neural_score_scale(req.weights.neural_weight);
        }
        let lex_deficit = rank0.lexical_score - cand.lexical_score;
        if exact_res && syllables >= 3 && rank0_trusted && lex_deficit >= 3.0 {
            if !effective_ctx && !soft_active {
                continue;
            }
            let strong_req = if soft_active {
                soft_exact_yield_margin(req.weights.exact_yield_margin, soft_weight)
            } else {
                req.weights.exact_yield_margin
            };
            required = required.max(strong_req);
        }
        // Prevent right-boundary closure noise (and `single_tail` vs `multi_tail` scale asymmetry)
        // from flipping OR blocking earlier-word promotion symmetrically when `cand` and `rank0`
        // share the exact same multi-char final term (`任务|效果` vs `人无|效果`, `建好|仓库` vs
        // `减号|仓库`), the exact same last 2 characters across different segmentations
        // (`少写了|一个字` vs `烧|写了一个|字`), or the exact same final structural/modal particle
        // (`挑大梁|了` vs `挑|打量了`).
        let same_final_tail = is_same_final_tail(cand);
        let closure_signed_delta = closure_signed_delta_for(cand);
        let effective_lead = if same_final_tail {
            lead - closure_signed_delta
        } else {
            lead
        };
        if effective_lead < required {
            continue;
        }
        // Prevent sentence-final modal clitics (`吧/吗/呢/啊/...`) from hijacking a `rank0` that
        // ends in a healthy `Trusted` multi-char word purely through modal closure inflation.
        if modal_vs_healthy_multi_tail && lead - closure_signed_delta.max(0.0) < required {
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
                    lead >= soft_exact_yield_margin(req.weights.exact_yield_margin, soft_weight)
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
                let other_protect_modal = select_closure_mode != NeuralClosureMode::None
                    && other
                        .candidate
                        .term
                        .chars()
                        .next_back()
                        .is_some_and(is_clause_final_modal_clitic)
                    && !cand_modal_tail;
                let other_neural_delta = cand.neural_score - other.neural_score;
                let other_has_very_low_glue = stage1_hints
                    .low_weight_long_terms
                    .get(&other.candidate.term)
                    .is_some_and(|subs| {
                        subs.iter().any(|(sub_t, w)| {
                            !cand.candidate.terms.contains(sub_t)
                                && *w < 1_500.0
                                && is_function_glue_long_term(sub_t)
                        })
                    });
                let other_low_weight_very_low = !exact_res
                    && syllables >= 4
                    && !cand.chimera_penalized
                    && !cand_has_glue_long
                    && !other_protect_modal
                    && cand.candidate.pinyin == other.candidate.pinyin
                    && cand.covered_syllables + 1 >= other.covered_syllables
                    && other_has_very_low_glue
                    && other_neural_delta >= 1.2;
                let other_closure_delta = cand
                    .neural_closure
                    .zip(other.neural_closure)
                    .map(|(c, o)| c - o);
                let other_tail_closure_modal_rescue = !exact_res
                    && syllables >= 4
                    && !cand.chimera_penalized
                    && cand_modal_tail
                    && !other
                        .candidate
                        .term
                        .chars()
                        .next_back()
                        .is_some_and(is_clause_final_modal_clitic)
                    && other
                        .candidate
                        .terms
                        .last()
                        .is_some_and(|t| t.chars().count() == 2)
                    && cand.candidate.pinyin == other.candidate.pinyin
                    && other
                        .covered_syllables
                        .saturating_sub(cand.covered_syllables)
                        <= 2
                    && shares_n_minus_k_char_prefix(
                        &cand.candidate.term,
                        &other.candidate.term,
                        2,
                    )
                    && other.neural_closure.is_some_and(|c| c <= -3.0)
                    && other.neural_eos.is_some_and(|e| e <= -5.5)
                    && other_closure_delta.is_some_and(|d| d >= 2.1)
                    && other_neural_delta > 0.0;
                let other_bad_tail_closure = other.neural_closure.is_some_and(|c| c <= -3.0)
                    && other.neural_eos.is_some_and(|e| e <= -5.5)
                    && other_closure_delta.is_some_and(|d| d >= 2.1);
                let other_chimera_exempt_frag = !exact_res
                    && other.chimera_penalized
                    && !cand.chimera_penalized
                    && !other_protect_modal
                    && cand.candidate.pinyin == other.candidate.pinyin
                    && ((other_bad_tail_closure
                        && cand.covered_syllables + 1 >= other.covered_syllables)
                        || (other.candidate.term.ends_with('下')
                            && cand.candidate.term.ends_with('下')
                            && other
                                .covered_syllables
                                .saturating_sub(cand.covered_syllables)
                                <= 2
                            && (other_bad_tail_closure || other_neural_delta > 0.0)));
                let other_exempt = (cand_construction >= 2.8
                    && other
                        .covered_syllables
                        .saturating_sub(cand.covered_syllables)
                        <= 2
                    && rank0_has_function_glue_word(&other.candidate))
                    || (!exact_res && is_function_zai_glue_resplit(&cand.candidate, &other.candidate))
                    || other_chimera_exempt_frag;
                let margin = if other_low_weight_very_low {
                    0.04
                } else if other_tail_closure_modal_rescue {
                    0.35
                } else if other_chimera_exempt_frag {
                    0.25
                } else if other_exempt {
                    req.weights.promotion_margin
                } else {
                    req.weights.fragmentation_margin
                        * neural_score_scale(req.weights.neural_weight)
                };
                other.source != CandidateSource::Primary
                    || other.covered_syllables <= cand.covered_syllables
                    || (cand.final_score - other.final_score) >= margin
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

    // Do not let right-boundary closure noise shield a `chimera_penalized` `rank0` (e.g.
    // unattested foreign-transliteration tail `能拉|斯`) against a clean same-reading non-chimera
    // candidate (`能拉|丝`) that has non-catastrophic `<eos>` (> -5.5) and decisively beats `rank0`
    // on both pure neural prefix and closure-free total score.
    if !exact_res
        && rank0.chimera_penalized
        && rank0.neural_closure.is_some()
        && rank0.neural_closure_bonus > -1.0
    {
        let rank0_prefix_score = rank0.neural_score - rank0.neural_closure_bonus;
        let rank0_no_closure_final = rank0.final_score - eff_nw * rank0.neural_closure_bonus;
        let rank0_modal_tail = rank0
            .candidate
            .term
            .chars()
            .next_back()
            .is_some_and(is_clause_final_modal_clitic);
        if let Some((best_idx, _)) = candidates
            .iter()
            .enumerate()
            .filter(|&(idx, cand)| {
                if idx == rank0_idx
                    || cand.unknown_chars
                    || cand.chimera_penalized
                    || cand.neural_closure.is_none()
                    || is_pron_chimera(idx)
                    || cand.candidate.pinyin != rank0.candidate.pinyin
                    || cand.covered_syllables < rank0.covered_syllables
                    || (cand.source != CandidateSource::Primary
                        && ends_stranded_with_lm(&cand.candidate.terms, req.hybrid_lm))
                {
                    return false;
                }
                let cand_modal_tail = cand
                    .candidate
                    .term
                    .chars()
                    .next_back()
                    .is_some_and(is_clause_final_modal_clitic);
                if rank0_modal_tail && !cand_modal_tail {
                    return false;
                }
                let cand_eos_ok = cand.neural_eos.is_some_and(|e| e > -5.5);
                let cand_prefix_score = cand.neural_score - cand.neural_closure_bonus;
                let cand_no_closure_final = cand.final_score - eff_nw * cand.neural_closure_bonus;
                cand_eos_ok
                    && (cand_prefix_score - rank0_prefix_score) >= 1.5
                    && (cand_no_closure_final - rank0_no_closure_final) >= 1.0
                    && !entry_holds(
                        effective_ctx,
                        soft_weight,
                        rank0,
                        cand,
                        whole_trusted,
                        exact_res,
                        syllables,
                        &req.weights,
                    )
            })
            .max_by(|(_, a), (_, b)| {
                let a_nc = a.final_score - eff_nw * a.neural_closure_bonus;
                let b_nc = b.final_score - eff_nw * b.neural_closure_bonus;
                a_nc.total_cmp(&b_nc)
            })
        {
            return best_idx;
        }
    }

    rank0_idx
}

#[allow(clippy::too_many_arguments)]
fn apply_document_right_context(
    req: &EngineRequest<'_>,
    candidates: &[RankedCandidate],
    whole_trusted: &HashMap<String, bool>,
    combined_ctx: &str,
    soft_clause: &str,
    syllables: usize,
    current_top: usize,
    stage1_hints: &Stage1Hints,
) -> usize {
    let Some((right_head, is_direct_han)) =
        extract_right_context_han_head(req.document_right_context)
    else {
        return current_top;
    };
    let current_top_modal = candidates[current_top]
        .candidate
        .term
        .chars()
        .next_back()
        .is_some_and(is_clause_final_modal_clitic);
    // When a leading inline ASCII/code token separates the cursor from the following Han predicate
    // (`API改一下`, `` `API`改一下 ``), concatenating `term + right_head` skips the ASCII object;
    // never let that displace a clean non-modal `current_top`.
    if !is_direct_han && !current_top_modal {
        return current_top;
    }
    if req.locks_first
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
        if idx != current_top {
            if stage1_hints.pron_chimeras.get(idx).copied().unwrap_or(false) {
                continue;
            }
            let is_whole = cand.has_whole_entry
                || whole_entry(&cand.candidate)
                || is_trusted_whole(whole_trusted, &cand.candidate.term);
            if !is_whole && cand.chimera_penalized {
                continue;
            }
        }
        let cand_modal = cand
            .candidate
            .term
            .chars()
            .next_back()
            .is_some_and(is_clause_final_modal_clitic);
        let eligible_source = cand.source == CandidateSource::Primary
            || cand.has_whole_entry
            || is_trusted_whole(whole_trusted, &cand.candidate.term)
            || (cand.covered_syllables == syllables
                && !ends_stranded_with_lm(&cand.candidate.terms, req.hybrid_lm))
            || (!exact_res
                && current_top_modal
                && !cand_modal
                && !cand.chimera_penalized
                && cand.covered_syllables >= candidates[current_top].covered_syllables);
        if idx == current_top
            || (eligible_source
                && !ends_stranded_with_lm(&cand.candidate.terms, req.hybrid_lm)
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
        let cand_modal = cand
            .candidate
            .term
            .chars()
            .next_back()
            .is_some_and(is_clause_final_modal_clitic);
        if !is_direct_han && cand_modal {
            continue;
        }
        let req_margin = if both_trusted_whole
            && (neural_delta.is_some_and(|d| d >= 0.5)
                || ((cand_r_lp - base_r_lp) >= 2.2
                    && neural_delta.is_none_or(|d| d >= -0.25)))
        {
            1.0
        } else if neural_delta.is_some_and(|d| d >= 0.5)
            && (cand.source == CandidateSource::Primary
                || cand.has_whole_entry
                || is_trusted_whole(whole_trusted, &cand.candidate.term)
                || (current_top_modal
                    && !cand_modal
                    && !cand.chimera_penalized
                    && cand.covered_syllables >= candidates[current_top].covered_syllables))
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

/// Coalesces validated F2b `把 + <1-syl bare disposal object>` grammatical heads
/// (followed by a `>=2`-syllable verbal predicate) into a cohesive 2-syllable phrase
/// span so downstream fragment-based heuristics (`soft_typo_window`) do not mistake
/// productive Ba-disposal syntax for accidental single-syllable fragmentation.
fn coalesce_cohesive_ba_disposal_spans(cand: &mut Candidate) {
    if cand.terms.len() < 3 || cand.terms.len() != cand.term_pinyin.len() {
        return;
    }
    let mut has_any = false;
    for idx in 0..cand.terms.len().saturating_sub(2) {
        if has_f2b_ba_disposal_at(&cand.terms, &cand.term_pinyin, idx) {
            has_any = true;
            break;
        }
    }
    if !has_any {
        return;
    }
    let mut new_terms = Vec::with_capacity(cand.terms.len() - 1);
    let mut new_readings = Vec::with_capacity(cand.term_pinyin.len() - 1);
    let mut idx = 0;
    while idx < cand.terms.len() {
        if idx + 2 < cand.terms.len()
            && has_f2b_ba_disposal_at(&cand.terms, &cand.term_pinyin, idx)
        {
            new_terms.push(format!("{}{}", cand.terms[idx], cand.terms[idx + 1]));
            new_readings.push(format!("{} {}", cand.term_pinyin[idx], cand.term_pinyin[idx + 1]));
            idx += 2;
        } else {
            new_terms.push(cand.terms[idx].clone());
            new_readings.push(cand.term_pinyin[idx].clone());
            idx += 1;
        }
    }
    cand.terms = new_terms;
    cand.term_pinyin = new_readings;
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
            coalesce_cohesive_ba_disposal_spans(&mut cand);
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
                    && (rc.source == CandidateSource::Primary
                        || !ends_stranded_with_lm(&rc.candidate.terms, req.hybrid_lm))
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

    let ends_with_two_singles = |terms: &[String]| -> bool {
        terms.len() >= 2
            && terms[terms.len() - 1].chars().count() == 1
            && terms[terms.len() - 2].chars().count() == 1
    };
    let is_grammatical_clitic_or_er_tail = |terms: &[String]| -> bool {
        terms.last().and_then(|t| t.chars().next()).is_some_and(|ch| {
            matches!(ch, '了' | '吗' | '呢' | '吧' | '呀' | '哦' | '嘛' | '儿')
        })
    };
    let tail_two_singles_are_trusted_word = |terms: &[String], term_pinyin: &[String]| -> bool {
        if terms.len() < 2 || terms.len() != term_pinyin.len() {
            return false;
        }
        let n = terms.len();
        if terms[n - 1].chars().count() != 1 || terms[n - 2].chars().count() != 1 {
            return false;
        }
        let joined_term = format!("{}{}", terms[n - 2], terms[n - 1]);
        let joined_py = format!("{} {}", term_pinyin[n - 2], term_pinyin[n - 1]);
        req.lexicon
            .trusted_term_weight(&joined_term, &joined_py)
            .ok()
            .flatten()
            .is_some_and(|w| w >= 20_000.0)
    };
    let has_ctx = if req.converted_prefix.is_empty() {
        context_has_han_tail(req.context) || context_has_intra_sentence_han_clause(req.context)
    } else if context_has_han_tail(req.converted_prefix) {
        true
    } else {
        let combined = format!("{}{}", req.context, req.converted_prefix);
        context_has_intra_sentence_han_clause(&combined)
    };
    let top_ends_multi = top
        .candidate
        .terms
        .last()
        .is_some_and(|t| t.chars().count() >= 2);
    let top_has_uncovered_double_single_tail =
        ends_with_two_singles(&top.candidate.terms) && top.covered_syllables + 2 <= syllables;

    let top_is_word = (top.has_whole_entry || whole_entry(&top.candidate))
        && is_trusted_whole(whole_trusted, &top.candidate.term);
    // `held_by_dictionary` (`exact_res && !has_ctx && syllables < 3`) scores candidates with a
    // fixed `0.25 * neural_score` rather than `req.weights.neural_weight`, so its Stage-3 gap
    // scale must stay `1.0` to prevent widening Page-1 recall_only windows.
    let stage3_score_scale = if exact_res && !has_ctx && syllables < 3 {
        1.0
    } else {
        neural_score_scale(req.weights.neural_weight)
    };
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_by(|&a, &b| {
        candidates[b]
            .final_score
            .total_cmp(&candidates[a].final_score)
            .then_with(|| a.cmp(&b))
    });

    let mut rank0_kept = false;
    let mut reserved_displaced_rank0 = false;
    if rank0_idx != top_idx {
        let rank0 = &candidates[rank0_idx];
        let rank0_is_whole = rank0.has_whole_entry
            || whole_entry(&rank0.candidate)
            || is_trusted_whole(whole_trusted, &rank0.candidate.term);
        let shares_double_single_prefix = top_has_uncovered_double_single_tail
            && top.candidate.terms.len() >= 3
            && rank0.candidate.terms.len() >= 3
            && rank0.candidate.terms[..rank0.candidate.terms.len() - 2]
                == top.candidate.terms[..top.candidate.terms.len() - 2];
        let rank0_redundant_double_single = !rank0_is_whole
            && !rank0.is_personal
            && rank0.candidate.terms.len() >= 3
            && ends_with_two_singles(&rank0.candidate.terms)
            && !is_grammatical_clitic_or_er_tail(&rank0.candidate.terms)
            && !tail_two_singles_are_trusted_word(
                &rank0.candidate.terms,
                &rank0.candidate.term_pinyin,
            )
            && ((top_has_uncovered_double_single_tail
                && (rank0.candidate.pinyin == top.candidate.pinyin || shares_double_single_prefix))
                || (top_ends_multi && rank0.covered_syllables + 2 <= top.covered_syllables));
        let rank0_gap = (top_score - rank0.final_score) / stage3_score_scale;
        let rank0_closure_collapsed = rank0.neural_closure.is_some_and(|c| c <= -3.5)
            && rank0.neural_eos.is_some_and(|e| e <= -5.5)
            && top
                .neural_closure
                .zip(rank0.neural_closure)
                .is_some_and(|(tc, rc)| tc - rc >= 2.0);
        let clean_full_cov_rank0 = !exact_res
            && !top_is_word
            && !rank0.unknown_chars
            && !rank0.chimera_penalized
            && !rank0_redundant_double_single
            && !rank0_closure_collapsed
            && ((rank0.covered_syllables == syllables
                && rank0_gap <= if syllables >= 6 { 13.5 } else { 10.5 })
                || (syllables >= 6
                    && rank0.covered_syllables + 1 == syllables
                    && rank0_gap <= 10.5));
        let keep_displaced = !rank0.chimera_penalized
            && !rank0_redundant_double_single
            && (rank0_gap <= req.weights.fallback_window
                || is_trusted_whole(whole_trusted, &rank0.candidate.term)
                || clean_full_cov_rank0);
        let rank0_zai_or_yixia_contrast = rank0.candidate.pinyin == top.candidate.pinyin
            && (contrasts_single_zai_char(&rank0.candidate.term, &top.candidate.term)
                || (rank0.candidate.term.ends_with("以下") && top.candidate.term.ends_with("一下")));
        let defer_displaced_rank0_to_order = keep_displaced
            && !is_trusted_whole(whole_trusted, &rank0.candidate.term)
            && (rank0_closure_collapsed || rank0_zai_or_yixia_contrast)
            && order.iter().copied().any(|idx| {
                if idx == top_idx || idx == rank0_idx {
                    return false;
                }
                let rc = &candidates[idx];
                !rc.unknown_chars
                    && !rc.chimera_penalized
                    && rc.covered_syllables >= rank0.covered_syllables
                    && (rc.source == CandidateSource::Primary
                        || !ends_stranded_with_lm(&rc.candidate.terms, req.hybrid_lm))
                    && (rc.final_score - rank0.final_score) > 2.5 * stage3_score_scale
            });
        if defer_displaced_rank0_to_order {
            reserved_displaced_rank0 = true;
        } else if keep_displaced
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

    let mut trusted_whole_kept = usize::from(top_is_word)
        + usize::from(
            rank0_kept
                && (is_trusted_whole(whole_trusted, &candidates[rank0_idx].candidate.term)
                    || ((candidates[rank0_idx].has_whole_entry
                        || whole_entry(&candidates[rank0_idx].candidate))
                        && candidates[rank0_idx].candidate.source_role.is_trusted())),
        );
    let mut recall_only_whole_kept = usize::from(
        !top_is_word && (top.has_whole_entry || whole_entry(&top.candidate)),
    ) + usize::from(
        rank0_kept
            && (candidates[rank0_idx].has_whole_entry
                || whole_entry(&candidates[rank0_idx].candidate))
            && !is_trusted_whole(whole_trusted, &candidates[rank0_idx].candidate.term)
            && !candidates[rank0_idx].candidate.source_role.is_trusted(),
    );
    let comp_window = if top_is_word {
        if syllables >= 3 {
            if has_ctx {
                (1.5 * syllables as f32).clamp(6.0, 8.5)
            } else {
                3.2_f32
            }
        } else if has_ctx {
            5.5_f32
        } else {
            1.5_f32
        }
    } else {
        (1.15 * syllables as f32).clamp(4.8, 8.8)
    };
    let whole_trusted_count = candidates
        .iter()
        .filter(|rc| is_trusted_whole(whole_trusted, &rc.candidate.term))
        .count();
    let single_whole_exact_alt_idx = if top_is_word
        && exact_res
        && syllables == 3
        && whole_trusted_count <= 2
        && req.weights.max_composed_alternatives > 0
    {
        (0..candidates.len())
            .filter(|&idx| {
                let rc = &candidates[idx];
                if idx == top_idx
                    || rc.unknown_chars
                    || rc.chimera_penalized
                    || rc.has_whole_entry
                    || whole_entry(&rc.candidate)
                    || rc.covered_syllables != 2
                    || rc.candidate.terms.len() != 2
                    || rc.candidate.term_pinyin.len() != 2
                    || ends_stranded_with_lm(&rc.candidate.terms, req.hybrid_lm)
                    || (!rc.is_personal && (window_ref_score - rc.final_score) > 14.5)
                {
                    return false;
                }
                let t0 = &rc.candidate.terms[0];
                let t1 = &rc.candidate.terms[1];
                let r0 = &rc.candidate.term_pinyin[0];
                let r1 = &rc.candidate.term_pinyin[1];
                let (w2_pair, w1_pair, shares_anchor) =
                    if t0.chars().count() == 2 && t1.chars().count() == 1 {
                        ((t0, r0), (t1, r1), top.candidate.term.ends_with(t1.as_str()))
                    } else if t0.chars().count() == 1 && t1.chars().count() == 2 {
                        ((t1, r1), (t0, r0), top.candidate.term.starts_with(t0.as_str()))
                    } else {
                        return false;
                    };
                if !shares_anchor {
                    return false;
                }
                let w2_ok = req
                    .lexicon
                    .trusted_term_weight(w2_pair.0, w2_pair.1)
                    .ok()
                    .flatten()
                    .is_some_and(|w| w >= 20_000.0);
                let w1_ok = req
                    .lexicon
                    .trusted_term_weight(w1_pair.0, w1_pair.1)
                    .ok()
                    .flatten()
                    .is_some_and(|w| w >= 100_000.0);
                w2_ok && w1_ok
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
                    && !(rc.candidate.terms.len() >= 3
                        && ends_with_two_singles(&rc.candidate.terms)
                        && !is_grammatical_clitic_or_er_tail(&rc.candidate.terms)
                        && !tail_two_singles_are_trusted_word(
                            &rc.candidate.terms,
                            &rc.candidate.term_pinyin,
                        )
                        && ((top_ends_multi && rc.covered_syllables + 2 <= top.covered_syllables)
                            || (top_has_uncovered_double_single_tail
                                && top.candidate.terms.len() >= 3
                                && rc.candidate.terms[..rc.candidate.terms.len() - 2]
                                    == top.candidate.terms[..top.candidate.terms.len() - 2])))
                    && (rc.source == CandidateSource::Primary
                        || !ends_stranded_with_lm(&rc.candidate.terms, req.hybrid_lm))
                    && (rc.is_personal || (window_ref_score - rc.final_score) <= alt_seg_window)
            })
        })
        .flatten();

    const DEFERRED_COMPLETE_MAX: usize = 8;
    let best_clean_stage1_score = candidates
        .iter()
        .filter(|rc| !rc.unknown_chars && !rc.chimera_penalized)
        .map(|rc| rc.stage1_score)
        .fold(f32::NEG_INFINITY, f32::max);
    let mut deferred_completes = Vec::<usize>::new();
    let mut deferred_tail_prefix_counts = HashMap::<Vec<String>, usize>::new();
    let mut used_full_word_sibling = false;
    let mut used_zai_frame_sibling = false;
    for idx in order {
        let is_reserved_rank0 = idx == rank0_idx && reserved_displaced_rank0;
        let tier1_cap = if reserved_displaced_rank0 && !is_reserved_rank0 && max_complete_total >= 2
        {
            max_complete_total - 1
        } else {
            max_complete_total
        };
        let tier1_full = out.len() >= tier1_cap;
        if tier1_full
            && !reserved_displaced_rank0
            && deferred_completes.len() >= DEFERRED_COMPLETE_MAX
        {
            break;
        }
        if idx == top_idx || (idx == rank0_idx && rank0_kept) {
            continue;
        }
        let rc = &candidates[idx];
        if is_reserved_rank0 {
            if out.len() < max_complete_total
                && push_complete(rc, &mut out, &mut seen_terms, &mut seen_ids)
            {
                rank0_kept = true;
                reserved_displaced_rank0 = false;
                record_single_tail_prefix(&mut single_tail_prefix_counts, &rc.candidate.terms);
                if rc.candidate.pinyin != top.candidate.pinyin {
                    has_alt_reading = true;
                }
                let is_tr = is_trusted_whole(whole_trusted, &rc.candidate.term)
                    || ((rc.has_whole_entry || whole_entry(&rc.candidate))
                        && rc.candidate.source_role.is_trusted());
                if is_tr {
                    trusted_whole_kept += 1;
                } else if rc.has_whole_entry || whole_entry(&rc.candidate) {
                    recall_only_whole_kept += 1;
                } else if rc.candidate.terms.len() >= 2 {
                    composed_alts += 1;
                }
            }
            continue;
        }
        if rc.unknown_chars {
            continue;
        }
        if rc.source != CandidateSource::Primary
            && ends_stranded_with_lm(&rc.candidate.terms, req.hybrid_lm)
        {
            continue;
        }
        let raw_gap = window_ref_score - rc.final_score;
        let gap = raw_gap / stage3_score_scale;
        let is_whole = rc.has_whole_entry
            || whole_entry(&rc.candidate)
            || is_trusted_whole(whole_trusted, &rc.candidate.term);
        let is_trusted_whole_cand = is_trusted_whole(whole_trusted, &rc.candidate.term)
            || ((rc.has_whole_entry || whole_entry(&rc.candidate))
                && rc.candidate.source_role.is_trusted());
        let is_recall_only_whole_cand = is_whole && !is_trusted_whole_cand;
        if !is_whole && !rc.is_personal && rc.chimera_penalized {
            continue;
        }
        let is_reserved_alt = !has_alt_reading && best_alt_reading_idx == Some(idx);
        let is_full_word_tail_sibling = !used_full_word_sibling
            && syllables >= 3
            && (rc.covered_syllables == syllables
                || (top.candidate.terms.len() == 2 && rc.covered_syllables + 1 == syllables))
            && top.candidate.terms.len() >= 2
            && rc.candidate.terms.len() == top.candidate.terms.len()
            && rc.candidate.terms[..rc.candidate.terms.len() - 1]
                == top.candidate.terms[..top.candidate.terms.len() - 1];
        let is_zai_frame_sibling = !used_zai_frame_sibling
            && syllables >= 4
            && !rc.chimera_penalized
            && rc.candidate.pinyin == top.candidate.pinyin
            && contrasts_single_zai_char(&rc.candidate.term, &top.candidate.term)
            && ((top.candidate.term.starts_with('在')
                && top.candidate.term.ends_with('下')
                && top.candidate.terms.len() >= 3
                && top.candidate.terms.last().is_some_and(|t| t == "下"))
                || top.candidate.term.contains('再'));
        if !is_whole
            && !rc.is_personal
            && !is_reserved_alt
            && rc.candidate.terms.len() >= 3
            && ends_with_two_singles(&rc.candidate.terms)
        {
            let tail_trusted =
                tail_two_singles_are_trusted_word(&rc.candidate.terms, &rc.candidate.term_pinyin);
            if top_ends_multi
                && !is_grammatical_clitic_or_er_tail(&rc.candidate.terms)
                && !tail_trusted
                && rc.covered_syllables + 2 <= top.covered_syllables
                && (gap > 1.5
                    || rc.candidate.pinyin == top.candidate.pinyin
                    || (top.candidate.terms.len() >= 2
                        && rc.candidate.terms[..rc.candidate.terms.len() - 2]
                            == top.candidate.terms[..top.candidate.terms.len() - 1]))
            {
                continue;
            }
            if top_has_uncovered_double_single_tail
                && !is_grammatical_clitic_or_er_tail(&rc.candidate.terms)
                && !tail_trusted
                && (rc.candidate.pinyin == top.candidate.pinyin
                    || (top.candidate.terms.len() >= 3
                        && rc.candidate.terms[..rc.candidate.terms.len() - 2]
                            == top.candidate.terms[..top.candidate.terms.len() - 2]))
            {
                continue;
            }
        }
        let single_tail_prefix = (!is_whole
            && !rc.is_personal
            && !is_reserved_alt
            && rc.candidate.terms.len() >= 2
            && rc
                .candidate
                .terms
                .last()
                .is_some_and(|t| t.chars().count() == 1))
        .then(|| &rc.candidate.terms[..rc.candidate.terms.len() - 1]);
        let tier1_single_tail_saturated = single_tail_prefix.is_some_and(|prefix| {
            single_tail_prefix_counts.get(prefix).copied().unwrap_or(0) >= 2
        });
        let mut try_defer = |rc: &RankedCandidate, idx: usize| {
            if deferred_completes.len() >= DEFERRED_COMPLETE_MAX || is_recall_only_whole_cand {
                return;
            }
            if !is_whole {
                if exact_res && syllables == 2 && !has_ctx {
                    return;
                }
                let stage1_clean_recall = rc.covered_syllables * 4 >= syllables * 3
                    && best_clean_stage1_score.is_finite()
                    && (best_clean_stage1_score - rc.stage1_score) <= 9.0
                    && gap <= 20.0;
                if !rc.is_personal && gap > 12.5 && !stage1_clean_recall {
                    return;
                }
                if !rc.is_personal
                    && rc.candidate.terms.len() >= 2
                    && rc
                        .candidate
                        .terms
                        .last()
                        .is_some_and(|t| t.chars().count() == 1)
                {
                    let prefix = &rc.candidate.terms[..rc.candidate.terms.len() - 1];
                    let total_for_prefix = single_tail_prefix_counts.get(prefix).copied().unwrap_or(0)
                        + deferred_tail_prefix_counts.get(prefix).copied().unwrap_or(0);
                    if total_for_prefix >= 4 {
                        return;
                    }
                }
            } else if !rc.is_personal && gap > req.weights.word_window.max(20.0) {
                return;
            }
            deferred_completes.push(idx);
            record_single_tail_prefix(&mut deferred_tail_prefix_counts, &rc.candidate.terms);
        };
        if tier1_full || tier1_single_tail_saturated {
            try_defer(rc, idx);
            continue;
        }
        if is_whole {
            let allowed_word_window = if is_trusted_whole_cand {
                req.weights.word_window
            } else {
                req.weights.recall_only_word_window
            };
            let high_trust_primary_whole = is_trusted_whole_cand
                && (rc.candidate.weight >= 20_000.0
                    || rc.primary_rank.is_some_and(|r| r < 4));
            let whole_gap = if is_trusted_whole_cand { gap } else { raw_gap };
            if !rc.is_personal && !high_trust_primary_whole && whole_gap > allowed_word_window {
                try_defer(rc, idx);
                continue;
            }
            if is_recall_only_whole_cand
                && !rc.is_personal
                && (!exact_res || trusted_whole_kept >= 3)
                && recall_only_whole_kept >= 2
            {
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
                try_defer(rc, idx);
                continue;
            }
            let allowed_gap = if is_reserved_alt {
                alt_seg_window
            } else if single_whole_exact_alt_idx == Some(idx) {
                14.5
            } else if is_full_word_tail_sibling {
                comp_window + 3.5
            } else if is_zai_frame_sibling {
                comp_window + 2.5
            } else {
                comp_window
            };
            if !rc.is_personal && gap > allowed_gap {
                try_defer(rc, idx);
                continue;
            }
        }
        if push_complete(rc, &mut out, &mut seen_terms, &mut seen_ids) {
            record_single_tail_prefix(&mut single_tail_prefix_counts, &rc.candidate.terms);
            if is_full_word_tail_sibling {
                used_full_word_sibling = true;
            }
            if is_zai_frame_sibling {
                used_zai_frame_sibling = true;
            }
            if rc.candidate.pinyin != top.candidate.pinyin {
                has_alt_reading = true;
            }
            if is_trusted_whole_cand {
                trusted_whole_kept += 1;
            } else if is_recall_only_whole_cand {
                recall_only_whole_kept += 1;
            } else {
                composed_alts += 1;
            }
        }
    }
    if reserved_displaced_rank0 && out.len() < max_complete_total {
        let rank0 = &candidates[rank0_idx];
        if push_complete(rank0, &mut out, &mut seen_terms, &mut seen_ids) {
            record_single_tail_prefix(&mut single_tail_prefix_counts, &rank0.candidate.terms);
        }
    }

    // Preserve/refresh partial word prefixes matching the top winner + competing segmentation + baseline partials,
    // gated by prefix-word confidence so weak homophone prefixes (`这歌`/`这哥` behind `这个`) never crowd Page 1
    // ahead of leading single characters (deferred partials remain reachable after singles).
    let mut decoded_prefixes = Vec::<(Candidate, usize)>::new();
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
                let consumed = ime_lexicon::raw_consumed_bytes_for_letters(
                    req.raw_pinyin,
                    p.consumed_input_bytes,
                );
                decoded_prefixes.push((p.candidate, consumed));
            }
        }
    }

    let mut max_span_weight = HashMap::<usize, f32>::new();
    for (p_cand, p_consumed) in &decoded_prefixes {
        if *p_consumed < full && p_cand.term.chars().count() >= 2 {
            let entry = max_span_weight.entry(*p_consumed).or_insert(0.0);
            *entry = entry.max(p_cand.weight);
        }
    }
    for (cand, consumed) in req.baseline_rows {
        if *consumed < full && cand.term.chars().count() >= 2 {
            let entry = max_span_weight.entry(*consumed).or_insert(0.0);
            *entry = entry.max(cand.weight);
        }
    }

    let mut non_literal_span_counts = HashMap::<usize, usize>::new();
    let mut admit_prefix_before_singles = |p_cand: &Candidate, p_consumed: usize| -> bool {
        if top.candidate.term.starts_with(&p_cand.term) {
            return p_cand.source_role.is_trusted() || p_cand.weight >= 1_500.0;
        }
        let max_w = max_span_weight.get(&p_consumed).copied().unwrap_or(0.0);
        let non_lit = non_literal_span_counts.entry(p_consumed).or_insert(0);
        if p_cand.source_role.is_trusted()
            && p_cand.weight >= 10_000.0
            && p_cand.weight >= max_w * 0.15
            && *non_lit < 1
        {
            *non_lit += 1;
            true
        } else {
            false
        }
    };

    for (p_cand, p_consumed) in decoded_prefixes {
        if out.len() >= req.limit {
            break;
        }
        if p_consumed < full
            && p_cand.term.chars().count() >= 2
            && admit_prefix_before_singles(&p_cand, p_consumed)
            && seen_terms.insert(p_cand.term.clone())
            && seen_ids.insert(p_cand.stable_id)
        {
            out.push((p_cand, p_consumed));
        }
    }

    for (cand, consumed) in req.baseline_rows {
        if out.len() >= req.limit {
            break;
        }
        if *consumed < full
            && cand.term.chars().count() >= 2
            && admit_prefix_before_singles(cand, *consumed)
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
    let mut deferred_singles = Vec::<(Candidate, usize)>::new();
    const DEFERRED_COMPLETE_MIN_OFFSET: usize = 10;
    const DEFERRED_COMPLETE_PAGE1_FLOOR: usize = 5;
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
            if !deferred_completes.is_empty() && out.len() >= DEFERRED_COMPLETE_MIN_OFFSET {
                deferred_singles.push((s.candidate, s.consumed_input_bytes));
                continue;
            }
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

    // Tier-2 clean full-sentence recall: never intrudes on Page 1 (ranks 1..=5) or Page 2
    // leading singles (ranks 6..=10 when singles fill Page 2), surfacing overflow clean
    // complete sentences at Page 3 ahead of rare tail single characters.
    if !deferred_completes.is_empty() && out.len() >= DEFERRED_COMPLETE_PAGE1_FLOOR {
        for idx in deferred_completes {
            if out.len() >= req.limit {
                break;
            }
            push_complete(&candidates[idx], &mut out, &mut seen_terms, &mut seen_ids);
        }
    }

    for (cand, consumed) in deferred_singles {
        if out.len() >= req.limit {
            break;
        }
        if seen_terms.insert(cand.term.clone()) && seen_ids.insert(cand.stable_id) {
            out.push((cand, consumed));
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
            spoken_collocations: None,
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

    fn build_mini_lm(
        words: &[(&str, f64)],
        chars: &[(char, f64)],
        word_bigrams: &[(usize, usize, f64)],
        char_bigrams: &[(usize, usize, f64)],
        char_trigrams: &[(usize, usize, usize, f64)],
    ) -> HybridLanguageModel {
        let mut w = vec![
            ("<unk>".to_owned(), 1e-8, 1.0),
            ("<s>".to_owned(), 1e-4, 1.0),
        ];
        for &(s, p) in words {
            w.push((s.to_owned(), p, 0.5));
        }
        let mut c = vec![('\0', 1e-6, 1.0), ('\x01', 1e-4, 1.0)];
        for &(ch, p) in chars {
            c.push((ch, p, 0.5));
        }
        let bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: w,
            chars: c,
            word_bigrams: word_bigrams
                .iter()
                .map(|&(a, b, p)| ((a + 2) as u16, (b + 2) as u16, p, 0.5))
                .collect(),
            word_trigrams: Vec::new(),
            char_bigrams: char_bigrams
                .iter()
                .map(|&(a, b, p)| ((a + 2) as u16, (b + 2) as u16, p, 0.5))
                .collect(),
            char_trigrams: char_trigrams
                .iter()
                .map(|&(a, b, d, p)| ((a + 2) as u16, (b + 2) as u16, (d + 2) as u16, p))
                .collect(),
        })
        .expect("encode mini lm");
        HybridLanguageModel::from_bytes(bytes).expect("open mini lm")
    }

    #[test]
    fn l1_1_bound_chars_cleanup_and_ends_stranded_syntactic_exemption() {
        let freed_33 = [
            '哈', '呵', '嘿', '嘻', '气', '觉', '面', '天', '门', '活', '客', '步', '账', '歉',
            '谎', '空', '场', '关', '理', '谢', '命', '价', '伙', '次', '件', '位', '颗', '动',
            '定', '通', '准', '平', '实',
        ];
        assert_eq!(freed_33.len(), 33);
        for ch in freed_33 {
            assert!(!is_bound_han(ch), "freed char '{ch}' must not remain in BOUND_CHARS");
        }
        for bound in ['尴', '萄', '圾', '圳', '统', '制', '技', '系', '政', '府', '际', '惚', '僚'] {
            assert!(is_bound_han(bound), "true bound morpheme '{bound}' must remain in BOUND_CHARS");
        }

        // Separable V-O object `气`, potential complement `动`, modal `哈` are not stranded
        assert!(!ends_stranded(&["生".into(), "他".into(), "的".into(), "气".into()]));
        assert!(!ends_stranded(&["走".into(), "不".into(), "动".into()]));
        assert!(!ends_stranded(&["好".into(), "哈".into()]));

        // Syntactic slot exemption after `的/得/不/个/这/那` requires non-lianmian & char_uni_ln >= -9.2
        let lm = build_mini_lm(
            &[],
            &[
                ('国', 0.005), // ln ~ -5.3 >= -9.2 (in BOUND_CHARS, non-lianmian)
                ('尴', 0.005), // hard-locked lianmian char: MUST stay stranded even if frequent
                ('僚', 1e-5),  // ln ~ -11.5 < -9.2: MUST stay stranded
            ],
            &[],
            &[],
            &[],
        );
        assert!(ends_stranded_with_lm(&["我们".into(), "国".into()], &lm));
        assert!(!ends_stranded_with_lm(&["我们".into(), "的".into(), "国".into()], &lm));
        assert!(ends_stranded_with_lm(&["非常".into(), "的".into(), "尴".into()], &lm));
        assert!(ends_stranded_with_lm(&["一".into(), "个".into(), "僚".into()], &lm));
    }

    #[test]
    fn l1_2_directional_modal_anti_split_recovers_words_while_sparing_two_clause_sentence() {
        let entries = vec![
            SourceEntry { term: "没啥".into(), pinyin: "mei sha".into(), weight: 20_000.0 },
            SourceEntry { term: "吧".into(), pinyin: "ba".into(), weight: 2_000_000.0 },
            SourceEntry { term: "我".into(), pinyin: "wo".into(), weight: 8_000_000.0 },
            SourceEntry { term: "把握".into(), pinyin: "ba wo".into(), weight: 30_000.0 },
            SourceEntry { term: "去".into(), pinyin: "qu".into(), weight: 2_000_000.0 },
            SourceEntry { term: "等你".into(), pinyin: "deng ni".into(), weight: 50_000.0 },
            SourceEntry { term: "你的".into(), pinyin: "ni de".into(), weight: 400_000.0 },
            SourceEntry { term: "过".into(), pinyin: "guo".into(), weight: 4_000_000.0 },
            SourceEntry { term: "是".into(), pinyin: "shi".into(), weight: 10_000_000.0 },
            SourceEntry { term: "过失".into(), pinyin: "guo shi".into(), weight: 18_000.0 },
            SourceEntry { term: "走了".into(), pinyin: "zou le".into(), weight: 100_000.0 },
            SourceEntry { term: "走".into(), pinyin: "zou".into(), weight: 600_000.0 },
            SourceEntry { term: "了".into(), pinyin: "le".into(), weight: 9_000_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        // Chars: 0=没, 1=啥, 2=吧, 3=我, 4=把, 5=握, 6=去, 7=等, 8=你, 9=的, 10=过, 11=是, 12=失, 13=走, 14=了
        // Words: 0=没啥, 1=吧, 2=我, 3=把握, 4=去, 5=等你, 6=你的, 7=过, 8=是, 9=过失
        let lm = build_mini_lm(
            &[
                ("没啥", 0.002),
                ("吧", 0.015),
                ("我", 0.030),
                ("把握", 0.005),
                ("去", 0.015),
                ("等你", 0.004),
                ("你的", 0.010),
                ("过", 0.015),
                ("是", 0.040),
                ("过失", 0.003),
            ],
            &[
                ('没', 0.015),
                ('啥', 0.003),
                ('吧', 0.015),
                ('我', 0.030),
                ('把', 0.010),
                ('握', 0.004),
                ('去', 0.015),
                ('等', 0.008),
                ('你', 0.025),
                ('的', 0.050),
                ('过', 0.015),
                ('是', 0.040),
                ('失', 0.005),
                ('走', 0.010),
                ('了', 0.045),
            ],
            &[
                (0, 3, 0.25), // 没啥 -> 把握
                (4, 1, 0.25), // 去 -> 吧
                (1, 2, 0.12), // 吧 -> 我
                (2, 5, 0.30), // 我 -> 等你
                (6, 9, 0.20), // 你的 -> 过失
            ],
            &[
                (0, 1, 0.25),
                (1, 4, 0.15),
                (4, 5, 0.55), // 把->握
                (6, 2, 0.30), // 去->吧
                (2, 3, 0.18), // 吧->我
                (3, 7, 0.35), // 我->等
                (7, 8, 0.50), // 等->你
                (8, 9, 0.40), // 你->的
                (9, 10, 0.20),
                (10, 12, 0.35), // 过->失
                (10, 11, 0.0005), // 过->是 repelling
                (13, 14, 0.40),
                (14, 2, 0.30), // 了->吧
            ],
            &[
                (6, 2, 3, 0.35), // 去吧我
                (2, 3, 7, 0.40), // 吧我等
                (1, 4, 5, 0.50), // 啥把握
                (9, 10, 12, 0.45), // 的过失
            ],
        );
        let personal = HashSet::new();

        // 1. Positive anti-split at sentence tail: `没啥|吧|我` yields to merged `没啥|把握`
        let bad_split = lexicon
            .compose_exact_path(
                &["没啥".into(), "吧".into(), "我".into()],
                &["mei sha".into(), "ba".into(), "wo".into()],
            )
            .unwrap()
            .unwrap();
        let base_tail = CandidateResolution {
            consumed_input_bytes: "meishabawo".len(),
            candidates: vec![bad_split.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_tail = vec![(bad_split, "meishabawo".len())];
        let out_tail = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "meishabawo",
            &base_tail,
            &rows_tail,
        ))
        .unwrap();
        assert_eq!(out_tail[0].0.term, "没啥把握");

        // 2. SA-01 negative guard: unpunctuated two-clause `去吧我等你` MUST NOT hijack to `去把握等你`
        let two_clause = lexicon
            .compose_exact_path(
                &["去".into(), "吧".into(), "我".into(), "等你".into()],
                &["qu".into(), "ba".into(), "wo".into(), "deng ni".into()],
            )
            .unwrap()
            .unwrap();
        let bad_merge = lexicon
            .compose_exact_path(
                &["去".into(), "把握".into(), "等你".into()],
                &["qu".into(), "ba wo".into(), "deng ni".into()],
            )
            .unwrap()
            .unwrap();
        let base_sa01 = CandidateResolution {
            consumed_input_bytes: "qubawodengni".len(),
            candidates: vec![two_clause.clone(), bad_merge.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_sa01 = vec![
            (two_clause, "qubawodengni".len()),
            (bad_merge, "qubawodengni".len()),
        ];
        let out_sa01 = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "qubawodengni",
            &base_sa01,
            &rows_sa01,
        ))
        .unwrap();
        assert_eq!(
            out_sa01[0].0.term, "去吧我等你",
            "SA-01 guard failed: two-clause sentence was hijacked"
        );

        // 3. `的 + 过 + 是` revokes `过` aspectual exemption so `你的过失` beats `你的|过|是`
        let bad_guoshi = lexicon
            .compose_exact_path(
                &["你的".into(), "过".into(), "是".into()],
                &["ni de".into(), "guo".into(), "shi".into()],
            )
            .unwrap()
            .unwrap();
        let good_guoshi = lexicon
            .compose_exact_path(
                &["你的".into(), "过失".into()],
                &["ni de".into(), "guo shi".into()],
            )
            .unwrap()
            .unwrap();
        let base_gs = CandidateResolution {
            consumed_input_bytes: "nideguoshi".len(),
            candidates: vec![bad_guoshi.clone(), good_guoshi.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_gs = vec![
            (bad_guoshi, "nideguoshi".len()),
            (good_guoshi, "nideguoshi".len()),
        ];
        let out_gs = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "nideguoshi",
            &base_gs,
            &rows_gs,
        ))
        .unwrap();
        assert_eq!(out_gs[0].0.term, "你的过失");
    }

    #[test]
    fn l1_3_na_three_way_recall_and_suppressed_standalone_bonus_with_formal_guards() {
        let entries = vec![
            SourceEntry { term: "那他".into(), pinyin: "na ta".into(), weight: 20_000.0 },
            SourceEntry { term: "那我".into(), pinyin: "na wo".into(), weight: 30_000.0 },
            SourceEntry { term: "那".into(), pinyin: "na".into(), weight: 300_000.0 },
            SourceEntry { term: "哪".into(), pinyin: "na".into(), weight: 100_000.0 },
            SourceEntry { term: "拿".into(), pinyin: "na".into(), weight: 80_000.0 },
            SourceEntry { term: "他".into(), pinyin: "ta".into(), weight: 500_000.0 },
            SourceEntry { term: "我".into(), pinyin: "wo".into(), weight: 800_000.0 },
            SourceEntry { term: "开涮".into(), pinyin: "kai shuan".into(), weight: 18_000.0 },
            SourceEntry { term: "先".into(), pinyin: "xian".into(), weight: 400_000.0 },
            SourceEntry { term: "走了".into(), pinyin: "zou le".into(), weight: 120_000.0 },
            SourceEntry { term: "跟单".into(), pinyin: "gen dan".into(), weight: 25_000.0 },
            SourceEntry { term: "跟".into(), pinyin: "gen".into(), weight: 150_000.0 },
            SourceEntry { term: "但".into(), pinyin: "dan".into(), weight: 300_000.0 },
            SourceEntry { term: "终止".into(), pinyin: "zhong zhi".into(), weight: 40_000.0 },
            SourceEntry { term: "原因".into(), pinyin: "yuan yin".into(), weight: 80_000.0 },
            // Suppressed standalone verb test (`搞` measured weight_ln=12.60 -> ~296k, behind `高` 900k)
            SourceEntry { term: "高".into(), pinyin: "gao".into(), weight: 900_000.0 },
            SourceEntry { term: "搞".into(), pinyin: "gao".into(), weight: 300_000.0 },
            SourceEntry { term: "好".into(), pinyin: "hao".into(), weight: 500_000.0 },
            SourceEntry { term: "了".into(), pinyin: "le".into(), weight: 5_000_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        // Chars: 0=那, 1=拿, 2=他, 3=我, 4=开, 5=涮, 6=先, 7=走, 8=了, 9=跟, 10=单, 11=但, 12=终, 13=止, 14=原, 15=因
        // Words: 0=那他, 1=那我, 2=拿, 3=他, 4=我, 5=开涮, 6=先, 7=走了, 8=跟单, 9=终止, 10=原因
        let lm = build_mini_lm(
            &[
                ("那他", 0.002),
                ("那我", 0.006),
                ("拿", 0.008),
                ("他", 0.020),
                ("我", 0.030),
                ("开涮", 0.002),
                ("先", 0.010),
                ("走了", 0.008),
                ("跟单", 0.004),
                ("终止", 0.006),
                ("原因", 0.008),
            ],
            &[
                ('那', 0.025),
                ('拿', 0.008),
                ('他', 0.020),
                ('我', 0.030),
                ('开', 0.010),
                ('涮', 0.001),
                ('先', 0.010),
                ('走', 0.010),
                ('了', 0.040),
                ('跟', 0.008),
                ('单', 0.008),
                ('但', 0.015),
                ('终', 0.005),
                ('止', 0.005),
                ('原', 0.008),
                ('因', 0.008),
            ],
            &[
                (2, 3, 0.25),  // 拿 -> 他
                (3, 5, 0.20),  // 他 -> 开涮
                (1, 6, 0.30),  // 那我 -> 先
                (6, 7, 0.35),  // 先 -> 走了
                (8, 9, 0.25),  // 跟单 -> 终止
                (9, 10, 0.40), // 终止 -> 原因
            ],
            &[
                (1, 2, 0.25),  // 拿->他
                (2, 4, 0.25),  // 他->开
                (4, 5, 0.40),  // 开->涮
                (0, 3, 0.30),  // 那->我
                (3, 6, 0.30),  // 我->先
                (6, 7, 0.35),  // 先->走
                (7, 8, 0.50),  // 走->了
                (9, 10, 0.35), // 跟->单
                (10, 12, 0.30),
                (12, 13, 0.60),
                (13, 14, 0.35),
                (14, 15, 0.65),
            ],
            &[
                (1, 2, 4, 0.45), // 拿他开
                (0, 3, 6, 0.45), // 那我先
                (9, 10, 12, 0.40),
            ],
        );
        let personal = HashSet::new();

        // 1. Positive: `那他|开涮` recalls `拿|他|开涮` and promotes `拿他开涮`
        let glued_nata = lexicon
            .compose_exact_path(
                &["那他".into(), "开涮".into()],
                &["na ta".into(), "kai shuan".into()],
            )
            .unwrap()
            .unwrap();
        let base_nata = CandidateResolution {
            consumed_input_bytes: "natakaishuan".len(),
            candidates: vec![glued_nata.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_nata = vec![(glued_nata, "natakaishuan".len())];
        let out_nata = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "natakaishuan",
            &base_nata,
            &rows_nata,
        ))
        .unwrap();
        assert_eq!(out_nata[0].0.term, "拿他开涮");

        // 2. Formal guard: `那我先走了` MUST NOT be hijacked to `拿我先走了`
        let nawo = lexicon
            .compose_exact_path(
                &["那我".into(), "先".into(), "走了".into()],
                &["na wo".into(), "xian".into(), "zou le".into()],
            )
            .unwrap()
            .unwrap();
        let base_nawo = CandidateResolution {
            consumed_input_bytes: "nawoxianzoule".len(),
            candidates: vec![nawo.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_nawo = vec![(nawo, "nawoxianzoule".len())];
        let out_nawo = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "nawoxianzoule",
            &base_nawo,
            &rows_nawo,
        ))
        .unwrap();
        assert_eq!(out_nawo[0].0.term, "那我先走了");

        // 3. Formal guard: `跟单终止原因` MUST NOT be hijacked to `跟但终止原因`
        let gendan = lexicon
            .compose_exact_path(
                &["跟单".into(), "终止".into(), "原因".into()],
                &["gen dan".into(), "zhong zhi".into(), "yuan yin".into()],
            )
            .unwrap()
            .unwrap();
        let base_gd = CandidateResolution {
            consumed_input_bytes: "gendanzhongzhiyuanyin".len(),
            candidates: vec![gendan.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_gd = vec![(gendan, "gendanzhongzhiyuanyin".len())];
        let out_gd = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "gendanzhongzhiyuanyin",
            &base_gd,
            &rows_gd,
        ))
        .unwrap();
        assert_eq!(out_gd[0].0.term, "跟单终止原因");

        // 4. Suppressed non-top-1 standalone verb bonus (`搞` under `gao`, `syllables >= 3`)
        let empty_two_syl = HashSet::new();
        let gao_bonus = suppressed_standalone_verb_bonus(
            &lexicon,
            &["搞".into(), "好".into(), "了".into()],
            &["gao".into(), "hao".into(), "le".into()],
            &empty_two_syl,
            3,
        )
        .unwrap();
        assert!(
            (0.60..=1.35).contains(&gao_bonus),
            "expected bounded bonus for suppressed verb 搞, got {gao_bonus}"
        );
        // Must be 0.0 when 1+1 overlaps a competing 2-char dictionary word (`憋屈` vs `别|去`)
        let competing_two_syl = HashSet::from([0_usize]);
        assert_eq!(
            suppressed_standalone_verb_bonus(
                &lexicon,
                &["搞".into(), "好".into(), "了".into()],
                &["gao".into(), "hao".into(), "le".into()],
                &competing_two_syl,
                3,
            )
            .unwrap(),
            0.0
        );
        // Must be 0.0 for 2-syllable paths and for excluded high-freq particles (`了`)
        assert_eq!(
            suppressed_standalone_verb_bonus(
                &lexicon,
                &["搞".into(), "好".into()],
                &["gao".into(), "hao".into()],
                &empty_two_syl,
                2,
            )
            .unwrap(),
            0.0
        );
    }

    #[test]
    fn l1_4_verb_pivot_pmi_and_erhua_bridge_recall_with_literary_guards() {
        let entries = vec![
            SourceEntry { term: "起".into(), pinyin: "qi".into(), weight: 500_000.0 },
            SourceEntry { term: "骑".into(), pinyin: "qi".into(), weight: 60_000.0 },
            SourceEntry { term: "在".into(), pinyin: "zai".into(), weight: 5_000_000.0 },
            SourceEntry { term: "骏马".into(), pinyin: "jun ma".into(), weight: 80_000.0 },
            SourceEntry { term: "背上".into(), pinyin: "bei shang".into(), weight: 40_000.0 },
            SourceEntry { term: "这事".into(), pinyin: "zhe shi".into(), weight: 30_000.0 },
            SourceEntry { term: "这".into(), pinyin: "zhe".into(), weight: 5_000_000.0 },
            SourceEntry { term: "事儿".into(), pinyin: "shi er".into(), weight: 25_000.0 },
            SourceEntry { term: "而不".into(), pinyin: "er bu".into(), weight: 45_000.0 },
            SourceEntry { term: "儿".into(), pinyin: "er".into(), weight: 100_000.0 },
            SourceEntry { term: "不".into(), pinyin: "bu".into(), weight: 8_000_000.0 },
            SourceEntry { term: "行".into(), pinyin: "xing".into(), weight: 400_000.0 },
            SourceEntry { term: "总而言之".into(), pinyin: "zong er yan zhi".into(), weight: 50_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        // Chars: 0=起, 1=骑, 2=在, 3=骏, 4=马, 5=背, 6=上, 7=这, 8=事, 9=儿, 10=而, 11=不, 12=行
        // Words: 0=起, 1=骑, 2=在, 3=骏马, 4=背上, 5=这, 6=事儿, 7=而不, 8=不, 9=行
        let lm = build_mini_lm(
            &[
                ("起", 0.012),
                ("骑", 0.002),
                ("在", 0.030),
                ("骏马", 0.005),
                ("背上", 0.003),
                ("这", 0.025),
                ("事儿", 0.004),
                ("而不", 0.004),
                ("不", 0.030),
                ("行", 0.010),
            ],
            &[
                ('起', 0.012),
                ('骑', 0.002),
                ('在', 0.030),
                ('骏', 0.008),
                ('马', 0.005),
                ('背', 0.008),
                ('上', 0.020),
                ('这', 0.025),
                ('事', 0.012),
                ('儿', 0.006),
                ('而', 0.015),
                ('不', 0.030),
                ('行', 0.010),
            ],
            &[
                (1, 2, 0.35), // 骑 -> 在 strong empirical PMI
                (0, 2, 0.003), // 起 -> 在 negative PMI
                (2, 3, 0.15),
                (3, 4, 0.30),
                (5, 6, 0.25), // 这 -> 事儿
                (6, 8, 0.25), // 事儿 -> 不
                (8, 9, 0.35), // 不 -> 行
            ],
            &[
                (1, 2, 0.35),
                (0, 2, 0.003),
                (2, 3, 0.15),
                (3, 4, 0.55),
                (4, 5, 0.25),
                (5, 6, 0.50),
                (7, 8, 0.25),
                (8, 9, 0.30),
                (9, 11, 0.25),
                (11, 12, 0.35),
            ],
            &[(1, 2, 3, 0.30), (7, 8, 9, 0.40)],
        );
        let personal = HashSet::new();

        // 1. Verb pivot PMI + `X + 在 + ... + 方位尾` recall promotes `骑在骏马背上`
        let bad_qi = lexicon
            .compose_exact_path(
                &["起".into(), "在".into(), "骏马".into(), "背上".into()],
                &["qi".into(), "zai".into(), "jun ma".into(), "bei shang".into()],
            )
            .unwrap()
            .unwrap();
        let base_qi = CandidateResolution {
            consumed_input_bytes: "qizaijunmabeishang".len(),
            candidates: vec![bad_qi.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_qi = vec![(bad_qi, "qizaijunmabeishang".len())];
        let out_qi = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "qizaijunmabeishang",
            &base_qi,
            &rows_qi,
        ))
        .unwrap();
        assert_eq!(out_qi[0].0.term, "骑在骏马背上");

        // 2. Erhua cross-word bridge recall rescues `这事儿不行` from `这事|而不|行`
        let bad_er = lexicon
            .compose_exact_path(
                &["这事".into(), "而不".into(), "行".into()],
                &["zhe shi".into(), "er bu".into(), "xing".into()],
            )
            .unwrap()
            .unwrap();
        let base_er = CandidateResolution {
            consumed_input_bytes: "zheshierbuxing".len(),
            candidates: vec![bad_er.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_er = vec![(bad_er, "zheshierbuxing".len())];
        let out_er = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "zheshierbuxing",
            &base_er,
            &rows_er,
        ))
        .unwrap();
        assert_eq!(out_er[0].0.term, "这事儿不行");

        // 3. Literary idiom `总而言之` gets zero erhua adhesion bonus
        let mut erhua_cache = HashMap::new();
        let mut er_compound_cache = HashMap::new();
        assert_eq!(
            empirical_erhua_adhesion_bonus(
                &lexicon,
                &["总而言之".into()],
                &["zong er yan zhi".into()],
                &mut erhua_cache,
                &mut er_compound_cache,
            )
            .unwrap(),
            0.0
        );
    }

    #[test]
    fn g3_formal_guards_block_ba_splits_erhua_hijacks_and_na_classifier_swaps() {
        let entries = vec![
            SourceEntry { term: "把握".into(), pinyin: "ba wo".into(), weight: 50_000.0 },
            SourceEntry { term: "把控".into(), pinyin: "ba kong".into(), weight: 30_000.0 },
            SourceEntry { term: "把".into(), pinyin: "ba".into(), weight: 2_000_000.0 },
            SourceEntry { term: "吧".into(), pinyin: "ba".into(), weight: 1_500_000.0 },
            SourceEntry { term: "我".into(), pinyin: "wo".into(), weight: 8_000_000.0 },
            SourceEntry { term: "空".into(), pinyin: "kong".into(), weight: 500_000.0 },
            SourceEntry { term: "核心".into(), pinyin: "he xin".into(), weight: 120_000.0 },
            SourceEntry { term: "架构".into(), pinyin: "jia gou".into(), weight: 90_000.0 },
            SourceEntry { term: "项目".into(), pinyin: "xiang mu".into(), weight: 180_000.0 },
            SourceEntry { term: "风险".into(), pinyin: "feng xian".into(), weight: 120_000.0 },
            SourceEntry { term: "过去".into(), pinyin: "guo qu".into(), weight: 200_000.0 },
            SourceEntry { term: "搭".into(), pinyin: "da".into(), weight: 300_000.0 },
            SourceEntry { term: "把手".into(), pinyin: "ba shou".into(), weight: 25_000.0 },
            SourceEntry { term: "手".into(), pinyin: "shou".into(), weight: 600_000.0 },
            SourceEntry { term: "几把".into(), pinyin: "ji ba".into(), weight: 15_000.0 },
            SourceEntry { term: "椅子".into(), pinyin: "yi zi".into(), weight: 40_000.0 },
            SourceEntry { term: "而已".into(), pinyin: "er yi".into(), weight: 80_000.0 },
            SourceEntry { term: "儿".into(), pinyin: "er".into(), weight: 100_000.0 },
            SourceEntry { term: "一".into(), pinyin: "yi".into(), weight: 9_000_000.0 },
            SourceEntry { term: "歇会儿".into(), pinyin: "xie hui er".into(), weight: 18_000.0 },
            SourceEntry { term: "协会".into(), pinyin: "xie hui".into(), weight: 150_000.0 },
            SourceEntry { term: "会儿".into(), pinyin: "hui er".into(), weight: 25_000.0 },
            SourceEntry { term: "咱".into(), pinyin: "zan".into(), weight: 200_000.0 },
            SourceEntry { term: "再".into(), pinyin: "zai".into(), weight: 1_500_000.0 },
            SourceEntry { term: "继续".into(), pinyin: "ji xu".into(), weight: 180_000.0 },
            SourceEntry { term: "没啥".into(), pinyin: "mei sha".into(), weight: 25_000.0 },
            SourceEntry { term: "没".into(), pinyin: "mei".into(), weight: 2_000_000.0 },
            SourceEntry { term: "啥吧".into(), pinyin: "sha ba".into(), weight: 4_000.0 },
            SourceEntry { term: "那".into(), pinyin: "na".into(), weight: 2_000_000.0 },
            SourceEntry { term: "拿".into(), pinyin: "na".into(), weight: 150_000.0 },
            SourceEntry { term: "点".into(), pinyin: "dian".into(), weight: 600_000.0 },
            SourceEntry { term: "事".into(), pinyin: "shi".into(), weight: 800_000.0 },
            SourceEntry { term: "算".into(), pinyin: "suan".into(), weight: 300_000.0 },
            SourceEntry { term: "什么".into(), pinyin: "shen me".into(), weight: 1_000_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = build_mini_lm(
            &[
                ("把握", 0.006),
                ("核心", 0.008),
                ("架构", 0.006),
                ("把控", 0.004),
                ("项目", 0.008),
                ("风险", 0.006),
                ("过去", 0.008),
                ("搭", 0.006),
                ("把手", 0.004),
                ("吧", 0.015),
                ("几把", 0.003),
                ("椅子", 0.005),
                ("而已", 0.008),
                ("歇会儿", 0.003),
                ("咱", 0.006),
                ("再", 0.012),
                ("继续", 0.008),
                ("没啥", 0.003),
                ("那", 0.025),
                ("点", 0.012),
                ("事", 0.015),
                ("算", 0.008),
                ("什么", 0.020),
            ],
            &[
                ('把', 0.012), ('握', 0.006), ('核', 0.006), ('心', 0.010), ('架', 0.005),
                ('构', 0.005), ('控', 0.005), ('项', 0.006), ('目', 0.006), ('风', 0.008),
                ('险', 0.005), ('过', 0.015), ('去', 0.015), ('搭', 0.006), ('手', 0.010),
                ('吧', 0.015), ('我', 0.030), ('空', 0.008), ('几', 0.008), ('椅', 0.003),
                ('子', 0.015), ('而', 0.015), ('已', 0.010), ('儿', 0.006), ('一', 0.040),
                ('歇', 0.003), ('会', 0.015), ('协', 0.005), ('咱', 0.006), ('再', 0.012),
                ('继', 0.006), ('续', 0.006), ('没', 0.015), ('啥', 0.003), ('那', 0.025),
                ('拿', 0.006), ('点', 0.012), ('事', 0.015), ('算', 0.008), ('什', 0.015),
                ('么', 0.015),
            ],
            &[
                (0, 1, 0.30), (1, 2, 0.45), // 把握 -> 核心 -> 架构
                (3, 4, 0.30), (4, 5, 0.45), // 把控 -> 项目 -> 风险
                (6, 7, 0.25), (7, 8, 0.30), (8, 9, 0.30), // 过去 -> 搭 -> 把手 -> 吧
                (10, 11, 0.35), (11, 12, 0.35), // 几把 -> 椅子 -> 而已
                (13, 9, 0.30), (9, 14, 0.25), (14, 15, 0.30), (15, 16, 0.40), // 歇会儿 -> 吧 -> 咱 -> 再 -> 继续
                (17, 0, 0.30), // 没啥 -> 把握
            ],
            &[
                (0, 1, 0.55), (0, 6, 0.45), (14, 15, 0.35), (20, 21, 0.30), (21, 22, 0.55),
                (25, 26, 0.45), (26, 23, 0.40), (23, 15, 0.30), (34, 36, 0.35),
            ],
            &[],
        );
        let personal = HashSet::new();

        // 1. `把握核心架构` MUST NOT be hijacked to `把我核心架构`
        let c_bawo = lexicon
            .compose_exact_path(
                &["把握".into(), "核心".into(), "架构".into()],
                &["ba wo".into(), "he xin".into(), "jia gou".into()],
            )
            .unwrap()
            .unwrap();
        let b_bawo = CandidateResolution {
            consumed_input_bytes: "bawohexinjiagou".len(),
            candidates: vec![c_bawo.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_bawo = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "bawohexinjiagou",
            &b_bawo,
            &[(c_bawo, "bawohexinjiagou".len())],
        ))
        .unwrap();
        assert_eq!(out_bawo[0].0.term, "把握核心架构");

        // 2. `把控项目风险` MUST NOT be hijacked to `把空项目风险`
        let c_bakong = lexicon
            .compose_exact_path(
                &["把控".into(), "项目".into(), "风险".into()],
                &["ba kong".into(), "xiang mu".into(), "feng xian".into()],
            )
            .unwrap()
            .unwrap();
        let b_bakong = CandidateResolution {
            consumed_input_bytes: "bakongxiangmufengxian".len(),
            candidates: vec![c_bakong.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_bakong = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "bakongxiangmufengxian",
            &b_bakong,
            &[(c_bakong, "bakongxiangmufengxian".len())],
        ))
        .unwrap();
        assert_eq!(out_bakong[0].0.term, "把控项目风险");

        // 3. `过去搭把手吧` MUST NOT replace trailing `吧` with `把`
        let c_da = lexicon
            .compose_exact_path(
                &["过去".into(), "搭".into(), "把手".into(), "吧".into()],
                &["guo qu".into(), "da".into(), "ba shou".into(), "ba".into()],
            )
            .unwrap()
            .unwrap();
        let b_da = CandidateResolution {
            consumed_input_bytes: "guoqudabashouba".len(),
            candidates: vec![c_da.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_da = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "guoqudabashouba",
            &b_da,
            &[(c_da, "guoqudabashouba".len())],
        ))
        .unwrap();
        assert_eq!(out_da[0].0.term, "过去搭把手吧");

        // 4. `几把椅子而已` MUST NOT be hijacked to `几把椅子儿一`
        let c_yizi = lexicon
            .compose_exact_path(
                &["几把".into(), "椅子".into(), "而已".into()],
                &["ji ba".into(), "yi zi".into(), "er yi".into()],
            )
            .unwrap()
            .unwrap();
        let b_yizi = CandidateResolution {
            consumed_input_bytes: "jibayizieryi".len(),
            candidates: vec![c_yizi.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_yizi = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "jibayizieryi",
            &b_yizi,
            &[(c_yizi, "jibayizieryi".len())],
        ))
        .unwrap();
        assert_eq!(out_yizi[0].0.term, "几把椅子而已");

        // 5. `歇会儿吧咱再继续` MUST NOT be hijacked to `协会儿把咱再继续`
        let c_xie = lexicon
            .compose_exact_path(
                &["歇会儿".into(), "吧".into(), "咱".into(), "再".into(), "继续".into()],
                &["xie hui er".into(), "ba".into(), "zan".into(), "zai".into(), "ji xu".into()],
            )
            .unwrap()
            .unwrap();
        let b_xie = CandidateResolution {
            consumed_input_bytes: "xiehuierbazanzaijixu".len(),
            candidates: vec![c_xie.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_xie = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "xiehuierbazanzaijixu",
            &b_xie,
            &[(c_xie, "xiehuierbazanzaijixu".len())],
        ))
        .unwrap();
        assert_eq!(out_xie[0].0.term, "歇会儿吧咱再继续");

        // 6. Sentence-tail dangling preposition `没啥|把|我` & modal-tail word `没|啥吧|我` both merge to `没啥把握`
        let c_dangling = lexicon
            .compose_exact_path(
                &["没啥".into(), "把".into(), "我".into()],
                &["mei sha".into(), "ba".into(), "wo".into()],
            )
            .unwrap()
            .unwrap();
        let b_dangling = CandidateResolution {
            consumed_input_bytes: "meishabawo".len(),
            candidates: vec![c_dangling.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_dangling = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "meishabawo",
            &b_dangling,
            &[(c_dangling, "meishabawo".len())],
        ))
        .unwrap();
        assert_eq!(out_dangling[0].0.term, "没啥把握");

        // 7. Demonstrative + classifier `那|点|事|算|什么` MUST NOT swap `那` -> `拿`
        let c_nadian = lexicon
            .compose_exact_path(
                &["那".into(), "点".into(), "事".into(), "算".into(), "什么".into()],
                &["na".into(), "dian".into(), "shi".into(), "suan".into(), "shen me".into()],
            )
            .unwrap()
            .unwrap();
        let b_nadian = CandidateResolution {
            consumed_input_bytes: "nadianshisuanshenme".len(),
            candidates: vec![c_nadian.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_nadian = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "nadianshisuanshenme",
            &b_nadian,
            &[(c_nadian, "nadianshisuanshenme".len())],
        ))
        .unwrap();
        assert_eq!(out_nadian[0].0.term, "那点事算什么");
    }

    #[test]
    fn l2_1_cross_commit_prefix_bridge_and_anti_lock_guard() {
        let entries = vec![
            SourceEntry { term: "打".into(), pinyin: "da".into(), weight: 400_000.0 },
            SourceEntry { term: "个".into(), pinyin: "ge".into(), weight: 1_500_000.0 },
            SourceEntry { term: "原厂".into(), pinyin: "yuan chang".into(), weight: 30_000.0 },
            SourceEntry { term: "圆场".into(), pinyin: "yuan chang".into(), weight: 8_000.0 },
            SourceEntry { term: "打个圆场".into(), pinyin: "da ge yuan chang".into(), weight: 5_000.0 },
            SourceEntry { term: "刹".into(), pinyin: "cha".into(), weight: 5_000.0 },
            SourceEntry { term: "那".into(), pinyin: "na".into(), weight: 400_000.0 },
            SourceEntry { term: "那圆场".into(), pinyin: "na yuan chang".into(), weight: 5_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        // Chars: 0=打, 1=个, 2=原, 3=厂, 4=圆, 5=场, 6=刹, 7=那
        // Words: 0=打个, 1=原厂, 2=圆场
        let lm = build_mini_lm(
            &[("打个", 0.005), ("原厂", 0.004), ("圆场", 0.003)],
            &[
                ('打', 0.010),
                ('个', 0.025),
                ('原', 0.008),
                ('厂', 0.006),
                ('圆', 0.005),
                ('场', 0.008),
                ('刹', 0.0005),
                ('那', 0.015),
            ],
            &[(0, 2, 0.30)], // 打个 -> 圆场
            &[
                (0, 1, 0.35),
                (1, 4, 0.25),
                (4, 5, 0.45),
                (2, 3, 0.35),
                (6, 7, 0.92), // 刹 -> 那 locked pair!
            ],
            &[(0, 1, 4, 0.50)],
        );
        let personal = HashSet::new();

        let base = CandidateResolution {
            consumed_input_bytes: "yuanchang".len(),
            candidates: lexicon.query("yuanchang", 4).unwrap(),
            kind: CandidateResolutionKind::Exact,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows: Vec<(Candidate, usize)> = base
            .candidates
            .iter()
            .cloned()
            .map(|c| (c, "yuanchang".len()))
            .collect();
        assert_eq!(rows[0].0.term, "原厂");

        // 1. Direct Han left context `"打个"` bridges via `"打个圆场"` and promotes `"圆场"`
        let mut req_ctx = base_request(&lexicon, &lm, &personal, "yuanchang", &base, &rows);
        req_ctx.context = "打个";
        let out_ctx = rank_and_format(req_ctx).unwrap();
        assert_eq!(out_ctx[0].0.term, "圆场");

        // 2. Comma or period after `"打个"` MUST NOT trigger L2.1 cross-commit bridge
        let mut req_comma = base_request(&lexicon, &lm, &personal, "yuanchang", &base, &rows);
        req_comma.context = "打个，";
        let out_comma = rank_and_format(req_comma).unwrap();
        assert_eq!(out_comma[0].0.term, "原厂");

        // 3. Anti-lock guard: `"刹那"` has `is_locked_char_pair('刹', '那') == true`, so m=1
        // bridge on `'那'` alone (`那圆场`) MUST NOT fire
        assert!(lm.is_locked_char_pair('刹', '那'));
        let mut req_locked = base_request(&lexicon, &lm, &personal, "yuanchang", &base, &rows);
        req_locked.context = "刹那";
        let out_locked = rank_and_format(req_locked).unwrap();
        assert_eq!(out_locked[0].0.term, "原厂");
    }

    #[test]
    fn l2_2_comma_passthrough_and_apple_guoran_guard() {
        let entries = vec![
            SourceEntry { term: "果然".into(), pinyin: "guo ran".into(), weight: 60_000.0 },
            SourceEntry { term: "果肉".into(), pinyin: "guo rou".into(), weight: 20_000.0 },
            SourceEntry { term: "果".into(), pinyin: "guo".into(), weight: 300_000.0 },
            SourceEntry { term: "然".into(), pinyin: "ran".into(), weight: 200_000.0 },
            SourceEntry { term: "肉".into(), pinyin: "rou".into(), weight: 150_000.0 },
            SourceEntry { term: "果然".into(), pinyin: "guo ran".into(), weight: 60_000.0 },
            SourceEntry { term: "过染".into(), pinyin: "guo ran".into(), weight: 4_000.0 },
            SourceEntry { term: "但是".into(), pinyin: "dan shi".into(), weight: 80_000.0 },
            SourceEntry { term: "单室".into(), pinyin: "dan shi".into(), weight: 120_000.0 },
            SourceEntry { term: "很好".into(), pinyin: "hen hao".into(), weight: 100_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        // Chars: 0=苹, 1=果, 2=然, 3=肉, 4=过, 5=染, 6=虽, 7=但, 8=是, 9=单, 10=室, 11=很, 12=好
        // Words: 0=苹果, 1=果然, 2=过染, 3=虽然, 4=但是, 5=单室, 6=很好
        let lm = build_mini_lm(
            &[
                ("苹果", 0.005),
                ("果然", 0.008),
                ("过染", 0.001),
                ("虽然", 0.008),
                ("但是", 0.012),
                ("单室", 0.002),
                ("很好", 0.008),
            ],
            &[
                ('苹', 0.003),
                ('果', 0.008),
                ('然', 0.008),
                ('肉', 0.004),
                ('过', 0.010),
                ('染', 0.002),
                ('虽', 0.005),
                ('但', 0.012),
                ('是', 0.030),
                ('单', 0.008),
                ('室', 0.005),
                ('很', 0.015),
                ('好', 0.020),
            ],
            &[
                (3, 4, 0.45), // 虽然 -> 但是 strong cross-clause discourse link
                (4, 6, 0.30), // 但是 -> 很好
            ],
            &[
                (0, 1, 0.85),
                (1, 2, 0.45),
                (7, 8, 0.55),
                (8, 11, 0.30),
                (11, 12, 0.60),
                (9, 10, 0.25),
            ],
            &[
                (0, 1, 3, 0.90), // 苹+果 -> 肉 huge bleed if comma erased
                (6, 7, 8, 0.40),
            ],
        );
        let personal = HashSet::new();

        // 1. Negative guard: `"苹果，"` + `guoran` keeps `"果然"` #1 (2-syl exact stays held & bounded)
        let base_gr = CandidateResolution {
            consumed_input_bytes: "guoran".len(),
            candidates: lexicon.query("guoran", 4).unwrap(),
            kind: CandidateResolutionKind::Exact,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_gr: Vec<(Candidate, usize)> = base_gr
            .candidates
            .iter()
            .cloned()
            .map(|c| (c, "guoran".len()))
            .collect();
        let mut req_gr = base_request(&lexicon, &lm, &personal, "guoran", &base_gr, &rows_gr);
        req_gr.context = "苹果，";
        let out_gr = rank_and_format(req_gr).unwrap();
        assert_eq!(out_gr[0].0.term, "果然");

        // 2. Positive intra-sentence comma passthrough: `"虽然，"` + `danshihenhao` promotes `但是很好`
        let bad_ds = lexicon
            .compose_exact_path(
                &["单室".into(), "很好".into()],
                &["dan shi".into(), "hen hao".into()],
            )
            .unwrap()
            .unwrap();
        let base_ds = CandidateResolution {
            consumed_input_bytes: "danshihenhao".len(),
            candidates: vec![bad_ds.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_ds = vec![(bad_ds, "danshihenhao".len())];
        let mut req_ds = base_request(&lexicon, &lm, &personal, "danshihenhao", &base_ds, &rows_ds);
        req_ds.context = "虽然，";
        let out_ds = rank_and_format(req_ds).unwrap();
        assert_eq!(out_ds[0].0.term, "但是很好");
    }

    #[test]
    fn l2_3_soft_clause_stage1_monotonic_margin_and_sensitive_base_only_short_circuit() {
        // 1. Monotonicity & bounds of soft_exact_yield_margin / soft_exact_lexicon_margin
        let m_low = soft_exact_yield_margin(6.0, 0.35);
        let m_mid = soft_exact_yield_margin(6.0, 0.65);
        let m_high = soft_exact_yield_margin(6.0, 1.0);
        assert!((m_high - 6.0).abs() < 1e-6);
        assert!((m_low - 7.625).abs() < 1e-6);
        assert!(m_low > m_mid && m_mid > m_high);
        assert!(m_low < 8.0, "soft exact yield must never exceed cold-start 8.0");

        let l_low = soft_exact_lexicon_margin(0.35);
        let l_high = soft_exact_lexicon_margin(1.0);
        assert!((l_high - 2.0).abs() < 1e-6);
        assert!((l_low - 3.5).abs() < 1e-6);

        // 2. Soft carry guides Stage-1 decode_language_guided AND SensitiveBaseOnly short-circuits L2
        let entries = vec![
            SourceEntry { term: "项目".into(), pinyin: "xiang mu".into(), weight: 95_000.0 },
            SourceEntry { term: "橡木".into(), pinyin: "xiang mu".into(), weight: 100_000.0 },
            SourceEntry { term: "进度".into(), pinyin: "jin du".into(), weight: 80_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        // Chars: 0=聊, 1=到, 2=项, 3=目, 4=橡, 5=木, 6=进, 7=度
        // Words: 0=聊到, 1=项目, 2=橡木, 3=进度
        let lm = build_mini_lm(
            &[
                ("聊到", 0.005),
                ("项目", 0.008),
                ("橡木", 0.008),
                ("进度", 0.006),
            ],
            &[
                ('聊', 0.005),
                ('到', 0.015),
                ('项', 0.008),
                ('目', 0.008),
                ('橡', 0.008),
                ('木', 0.008),
                ('进', 0.008),
                ('度', 0.008),
            ],
            &[
                (0, 1, 0.45), // 聊到 -> 项目
                (1, 3, 0.50), // 项目 -> 进度
                (2, 3, 0.03), // 橡木 -> 进度 (weak; cold lead ~1.35 < 1.6, soft lead ~1.68 >= 1.6)
            ],
            &[
                (0, 1, 0.40),
                (1, 2, 0.35),
                (2, 3, 0.45),
                (4, 5, 0.45),
                (3, 6, 0.25),
                (5, 6, 0.25),
                (6, 7, 0.50),
            ],
            &[(0, 1, 2, 0.55)],
        );
        let personal = HashSet::new();

        let primary_bad = lexicon
            .compose_exact_path(
                &["橡木".into(), "进度".into()],
                &["xiang mu".into(), "jin du".into()],
            )
            .unwrap()
            .unwrap();
        let base = CandidateResolution {
            consumed_input_bytes: "xiangmujindu".len(),
            candidates: vec![primary_bad.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows = vec![(primary_bad, "xiangmujindu".len())];

        // SensitiveBaseOnly / empty context (ctx="", soft="", weight=0.0): L2 fully short-circuited
        let out_sensitive = rank_and_format_with_soft_carry(
            base_request(&lexicon, &lm, &personal, "xiangmujindu", &base, &rows),
            "",
            0.0,
        )
        .unwrap();
        assert_eq!(
            out_sensitive[0].0.term, "橡木进度",
            "empty/SensitiveBaseOnly context must short-circuit L2 and stay at static baseline"
        );

        // With decayed soft carry (`soft_weight = 0.45`), soft_clause enters Stage-1 and
        // Decoded promotion uses flat `promotion_margin` (not divided by 0.45) to promote `项目进度`
        let out_soft = rank_and_format_with_soft_carry(
            base_request(&lexicon, &lm, &personal, "xiangmujindu", &base, &rows),
            "刚刚聊到",
            0.45,
        )
        .unwrap();
        assert_eq!(out_soft[0].0.term, "项目进度");
    }

    #[test]
    fn round3_a1_a5_modal_guard_dangling_two_char_light_verbs_recall_only_locative_and_low_weight_long_term()
    {
        use ime_lexicon::{LayeredSourceEntry, encode_layered};

        let entries = vec![
            LayeredSourceEntry {
                entry: SourceEntry { term: "心里".into(), pinyin: "xin li".into(), weight: 200_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "没啥".into(), pinyin: "mei sha".into(), weight: 25_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "把我".into(), pinyin: "ba wo".into(), weight: 376_960.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "把握".into(), pinyin: "ba wo".into(), weight: 90_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "别".into(), pinyin: "bie".into(), weight: 500_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "莫及".into(), pinyin: "mo ji".into(), weight: 3_388.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "磨叽".into(), pinyin: "mo ji".into(), weight: 9_999.0 },
                role: LexiconLayerRole::RecallOnly,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "了".into(), pinyin: "le".into(), weight: 5_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "通".into(), pinyin: "tong".into(), weight: 500_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "桶".into(), pinyin: "tong".into(), weight: 40_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "发".into(), pinyin: "fa".into(), weight: 600_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "一".into(), pinyin: "yi".into(), weight: 9_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "脾气".into(), pinyin: "pi qi".into(), weight: 40_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "干".into(), pinyin: "gan".into(), weight: 800_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "赶".into(), pinyin: "gan".into(), weight: 60_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "末班".into(), pinyin: "mo ban".into(), weight: 20_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "起".into(), pinyin: "qi".into(), weight: 5_820_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "骑".into(), pinyin: "qi".into(), weight: 60_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "在".into(), pinyin: "zai".into(), weight: 25_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "骑在".into(), pinyin: "qi zai".into(), weight: 17_595.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "正在".into(), pinyin: "zheng zai".into(), weight: 200_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "都".into(), pinyin: "dou".into(), weight: 8_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "骏马".into(), pinyin: "jun ma".into(), weight: 80_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "背上".into(), pinyin: "bei shang".into(), weight: 40_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "屋里".into(), pinyin: "wu li".into(), weight: 30_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "过去".into(), pinyin: "guo qu".into(), weight: 200_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "搭".into(), pinyin: "da".into(), weight: 300_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "把手".into(), pinyin: "ba shou".into(), weight: 25_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "吧".into(), pinyin: "ba".into(), weight: 1_500_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "把".into(), pinyin: "ba".into(), weight: 2_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "稀罕你".into(), pinyin: "xi han ni".into(), weight: 12_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "拿点东西".into(), pinyin: "na dian dong xi".into(), weight: 400.8 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "那".into(), pinyin: "na".into(), weight: 2_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "点东西".into(), pinyin: "dian dong xi".into(), weight: 15_000.0 },
                role: LexiconLayerRole::Trusted,
            },
        ];
        let lexicon = Lexicon::from_bytes(encode_layered(&entries).unwrap()).unwrap();
        let lm = build_mini_lm(
            &[
                ("心里", 0.008),
                ("没啥", 0.004),
                ("把握", 0.006),
                ("把我", 0.004),
                ("别", 0.015),
                ("磨叽", 0.005),
                ("莫及", 0.001),
                ("了", 0.040),
                ("骑在", 0.004),
                ("骏马", 0.008),
                ("背上", 0.006),
            ],
            &[
                ('心', 0.012), ('里', 0.015), ('没', 0.015), ('啥', 0.004), ('把', 0.012),
                ('握', 0.006), ('我', 0.030), ('别', 0.015), ('磨', 0.004), ('叽', 0.002),
                ('莫', 0.003), ('及', 0.008), ('了', 0.040), ('起', 0.012), ('骑', 0.004),
                ('在', 0.030), ('骏', 0.008), ('马', 0.006), ('背', 0.008), ('上', 0.020),
            ],
            &[
                (0, 1, 0.30), (1, 2, 0.35), // 心里 -> 没啥 -> 把握
                (4, 5, 0.35), (5, 7, 0.40), // 别 -> 磨叽 -> 了
                (8, 9, 0.30), (9, 10, 0.35), // 骑在 -> 骏马 -> 背上
            ],
            &[
                (0, 1, 0.45), (2, 3, 0.35), (4, 5, 0.50), (7, 8, 0.30), (8, 9, 0.45), (9, 12, 0.40),
                (14, 15, 0.35), (15, 16, 0.25), (16, 17, 0.55), (17, 18, 0.25), (18, 19, 0.50),
            ],
            &[],
        );
        let personal = HashSet::new();

        // A1.2: 2-char dangling prep+pronoun tail word `心里|没啥|把我` recovers `心里没啥把握`
        let c_bawo_bad = lexicon
            .compose_exact_path(
                &["心里".into(), "没啥".into(), "把我".into()],
                &["xin li".into(), "mei sha".into(), "ba wo".into()],
            )
            .unwrap()
            .unwrap();
        let b_bawo = CandidateResolution {
            consumed_input_bytes: "xinlimeishabawo".len(),
            candidates: vec![c_bawo_bad.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_bawo = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "xinlimeishabawo",
            &b_bawo,
            &[(c_bawo_bad, "xinlimeishabawo".len())],
        ))
        .unwrap();
        assert_eq!(out_bawo[0].0.term, "心里没啥把握");

        // A2.1: `'桶'` (noun/classifier) gets 0.0 bonus while light verb `'赶'` before 2-syl `'末班'`
        // still receives bounded bonus even when `two_syl_word_starts` contains 0.
        let empty_starts = HashSet::new();
        assert_eq!(
            suppressed_standalone_verb_bonus(
                &lexicon,
                &["发".into(), "了".into(), "一".into(), "桶".into(), "脾气".into()],
                &["fa".into(), "le".into(), "yi".into(), "tong".into(), "pi qi".into()],
                &empty_starts,
                6,
            )
            .unwrap(),
            0.0,
            "noun/classifier 桶 must NOT receive standalone light-verb bonus"
        );
        let starts_at_zero = HashSet::from([0_usize]);
        let gan_bonus = suppressed_standalone_verb_bonus(
            &lexicon,
            &["赶".into(), "末班".into()],
            &["gan".into(), "mo ban".into()],
            &starts_at_zero,
            3,
        )
        .unwrap();
        assert!(
            (0.65..=1.35).contains(&gan_bonus),
            "light verb 赶 followed by 2-syl 末班 must receive bounded bonus, got {gan_bonus}"
        );

        // A3.1: High-weight RecallOnly 2-char word `磨叽` is recalled over `莫及` and wins Top-1
        let c_moji_bad = lexicon
            .compose_exact_path(
                &["别".into(), "莫及".into(), "了".into()],
                &["bie".into(), "mo ji".into(), "le".into()],
            )
            .unwrap()
            .unwrap();
        let b_moji = CandidateResolution {
            consumed_input_bytes: "biemojile".len(),
            candidates: vec![c_moji_bad.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_moji = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "biemojile",
            &b_moji,
            &[(c_moji_bad, "biemojile".len())],
        ))
        .unwrap();
        assert_eq!(out_moji[0].0.term, "别磨叽了");

        // A4.1: Dual-form `[V+在] + NP + 方位尾` calibration (+2.5 whole word, -1.6 split mismatch, 0.0 adverbs)
        let mut zai_cache = HashMap::new();
        let whole_zai_bonus = verb_pivot_pmi_calibration(
            &lexicon,
            &lm,
            &["骑在".into(), "骏马".into(), "背上".into()],
            &["qi zai".into(), "jun ma".into(), "bei shang".into()],
            &mut zai_cache,
        )
        .unwrap();
        assert!((whole_zai_bonus - 2.5).abs() < 1e-6);

        let adverb_zai = verb_pivot_pmi_calibration(
            &lexicon,
            &lm,
            &["正在".into(), "屋里".into()],
            &["zheng zai".into(), "wu li".into()],
            &mut zai_cache,
        )
        .unwrap();
        assert_eq!(adverb_zai, 0.0, "正在 must be excluded from locative verb+zai bonus");

        let split_mismatch = verb_pivot_pmi_calibration(
            &lexicon,
            &lm,
            &["起".into(), "在".into(), "骏马".into(), "背上".into()],
            &["qi".into(), "zai".into(), "jun ma".into(), "bei shang".into()],
            &mut zai_cache,
        )
        .unwrap();
        assert!(
            split_mismatch <= -1.6,
            "split 起+在 with trusted 骑在 must receive -1.6 mismatch penalty, got {split_mismatch}"
        );

        let dou_zai = verb_pivot_pmi_calibration(
            &lexicon,
            &lm,
            &["都".into(), "在".into(), "屋里".into()],
            &["dou".into(), "zai".into(), "wu li".into()],
            &mut zai_cache,
        )
        .unwrap();
        assert_eq!(dou_zai, 0.0, "adverb 都+在 must not be penalized");

        // A1.1 & A5.2 direct selection guard verification:
        // (1) Modal-tail rank0 `过去搭把手吧` MUST NOT yield to non-modal `过去搭把手把` at lead=1.075 even with neural_delta=2.5
        let c_modal = lexicon
            .compose_exact_path(
                &["过去".into(), "搭".into(), "把手".into(), "吧".into()],
                &["guo qu".into(), "da".into(), "ba shou".into(), "ba".into()],
            )
            .unwrap()
            .unwrap();
        let c_non_modal = lexicon
            .compose_exact_path(
                &["过去".into(), "搭".into(), "把手".into(), "把".into()],
                &["guo qu".into(), "da".into(), "ba shou".into(), "ba".into()],
            )
            .unwrap()
            .unwrap();
        let b_modal = CandidateResolution {
            consumed_input_bytes: "guoqudabashouba".len(),
            candidates: vec![c_modal.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_modal = vec![(c_modal.clone(), "guoqudabashouba".len())];
        let req_modal = base_request(
            &lexicon,
            &lm,
            &personal,
            "guoqudabashouba",
            &b_modal,
            &rows_modal,
        );
        let modal_cands = vec![
            RankedCandidate {
                candidate: c_modal,
                source: CandidateSource::Primary,
                primary_rank: Some(0),
                lexical_score: 0.0,
                char_lp: -10.0,
                unknown_chars: false,
                covered_syllables: 4,
                stage1_score: -10.0,
                struct_bonus: 0.0,
                neural_score: -30.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -49.116,
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
            RankedCandidate {
                candidate: c_non_modal,
                source: CandidateSource::Substitution,
                primary_rank: None,
                lexical_score: 0.0,
                char_lp: -10.0,
                unknown_chars: false,
                covered_syllables: 4,
                stage1_score: -10.0,
                struct_bonus: 0.0,
                neural_score: -27.5, // neural_delta = +2.5
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -48.041, // lead = +1.075 (< 1.6)
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
        ];
        let picked_modal = select_top_candidate_with_soft_carry_and_hints(
            &req_modal,
            &modal_cands,
            &HashMap::new(),
            "",
            false,
            0.0,
            6,
            &StructuredContextSlots::default(),
            &Stage1Hints::default(),
        );
        assert_eq!(picked_modal, 0, "modal-tail rank0 过去搭把手吧 must resist 0.6 relaxation");

        // (2) A5.2: Low-weight >=3-char Primary phrase `稀罕你拿点东西` yields at lead=0.052 >= 0.04
        // when neural_delta >= 1.8 and covered+1 >= rank0.covered, but holds without low_weight_long_terms
        let c_long_bad = lexicon
            .compose_exact_path(
                &["稀罕你".into(), "拿点东西".into()],
                &["xi han ni".into(), "na dian dong xi".into()],
            )
            .unwrap()
            .unwrap();
        let c_long_good = lexicon
            .compose_exact_path(
                &["稀罕你".into(), "那".into(), "点东西".into()],
                &["xi han ni".into(), "na".into(), "dian dong xi".into()],
            )
            .unwrap()
            .unwrap();
        let b_long = CandidateResolution {
            consumed_input_bytes: "xihanninadiandongxi".len(),
            candidates: vec![c_long_bad.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_long = vec![(c_long_bad.clone(), "xihanninadiandongxi".len())];
        let req_long = base_request(
            &lexicon,
            &lm,
            &personal,
            "xihanninadiandongxi",
            &b_long,
            &rows_long,
        );
        let long_cands = vec![
            RankedCandidate {
                candidate: c_long_bad,
                source: CandidateSource::Primary,
                primary_rank: Some(0),
                lexical_score: 0.0,
                char_lp: -10.0,
                unknown_chars: false,
                covered_syllables: 7,
                stage1_score: -10.0,
                struct_bonus: 0.0,
                neural_score: -20.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -29.848,
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
            RankedCandidate {
                candidate: c_long_good,
                source: CandidateSource::Substitution,
                primary_rank: None,
                lexical_score: 0.0,
                char_lp: -10.0,
                unknown_chars: false,
                covered_syllables: 6,
                stage1_score: -10.0,
                struct_bonus: 0.0,
                neural_score: -18.0, // neural_delta = +2.0 >= 1.8
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -29.796, // lead = +0.052 >= 0.04
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
        ];
        let mut hints_long = Stage1Hints::default();
        hints_long
            .low_weight_long_terms
            .insert("稀罕你拿点东西".to_owned(), vec![("拿点东西".to_owned(), 400.8)]);
        let picked_unlocked = select_top_candidate_with_soft_carry_and_hints(
            &req_long,
            &long_cands,
            &HashMap::new(),
            "",
            false,
            0.0,
            7,
            &StructuredContextSlots::default(),
            &hints_long,
        );
        assert_eq!(picked_unlocked, 1, "low-weight >=3-char Primary must yield at lead=0.052");

        // Very low-weight (< 1_500.0) long phrase also yields at cold-start neural_delta=1.3 (>= 1.2),
        // whereas mid-low weight (5_200.0) still requires neural_delta >= 1.8
        let mut cold_long_cands = long_cands.clone();
        cold_long_cands[1].neural_score = -18.7; // neural_delta = +1.3
        let picked_cold_very_low = select_top_candidate_with_soft_carry_and_hints(
            &req_long,
            &cold_long_cands,
            &HashMap::new(),
            "",
            false,
            0.0,
            7,
            &StructuredContextSlots::default(),
            &hints_long,
        );
        assert_eq!(
            picked_cold_very_low, 1,
            "very low-weight (<1500) >=3-char Primary must yield at neural_delta=1.3"
        );
        let mut hints_mid_low = Stage1Hints::default();
        hints_mid_low
            .low_weight_long_terms
            .insert("稀罕你拿点东西".to_owned(), vec![("拿点东西".to_owned(), 5_200.0)]);
        let picked_cold_mid_low = select_top_candidate_with_soft_carry_and_hints(
            &req_long,
            &cold_long_cands,
            &HashMap::new(),
            "",
            false,
            0.0,
            7,
            &StructuredContextSlots::default(),
            &hints_mid_low,
        );
        assert_eq!(
            picked_cold_mid_low, 0,
            "mid-low weight (5200) Primary must still require neural_delta >= 1.8"
        );

        let picked_normal = select_top_candidate_with_soft_carry_and_hints(
            &req_long,
            &long_cands,
            &HashMap::new(),
            "",
            false,
            0.0,
            7,
            &StructuredContextSlots::default(),
            &Stage1Hints::default(),
        );
        assert_eq!(picked_normal, 0, "high-weight Primary without low-weight long term must keep moat");
    }

    #[test]
    fn round4_g3_bashou_guard_d2_protections_symmetric_yue_and_recall_only_guided_coverage() {
        use ime_lexicon::{LayeredSourceEntry, encode_layered};

        let entries = vec![
            LayeredSourceEntry {
                entry: SourceEntry { term: "过去".into(), pinyin: "guo qu".into(), weight: 200_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "搭".into(), pinyin: "da".into(), weight: 300_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "把手".into(), pinyin: "ba shou".into(), weight: 25_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "罢手".into(), pinyin: "ba shou".into(), weight: 12_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "吧".into(), pinyin: "ba".into(), weight: 1_500_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "丢尽".into(), pinyin: "diu jin".into(), weight: 15_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "丢进".into(), pinyin: "diu jin".into(), weight: 12_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "了".into(), pinyin: "le".into(), weight: 5_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "人".into(), pinyin: "ren".into(), weight: 4_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "心里".into(), pinyin: "xin li".into(), weight: 200_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "没啥".into(), pinyin: "mei sha".into(), weight: 25_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "吧我".into(), pinyin: "ba wo".into(), weight: 120_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "把握".into(), pinyin: "ba wo".into(), weight: 90_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "别".into(), pinyin: "bie".into(), weight: 500_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "在这".into(), pinyin: "zai zhe".into(), weight: 40_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "在".into(), pinyin: "zai".into(), weight: 5_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "这".into(), pinyin: "zhe".into(), weight: 5_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "莫".into(), pinyin: "mo".into(), weight: 150_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "及".into(), pinyin: "ji".into(), weight: 300_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "磨叽".into(), pinyin: "mo ji".into(), weight: 9_999.0 },
                role: LexiconLayerRole::RecallOnly,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "越想".into(), pinyin: "yue xiang".into(), weight: 35_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "越".into(), pinyin: "yue".into(), weight: 500_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "想".into(), pinyin: "xiang".into(), weight: 800_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "这件事".into(), pinyin: "zhe jian shi".into(), weight: 60_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "去".into(), pinyin: "qu".into(), weight: 1_500_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "憋屈".into(), pinyin: "bie qu".into(), weight: 12_000.0 },
                role: LexiconLayerRole::RecallOnly,
            },
        ];
        let lexicon = Lexicon::from_bytes(encode_layered(&entries).unwrap()).unwrap();
        let lm = build_mini_lm(
            &[
                ("心里", 0.008),
                ("没啥", 0.004),
                ("把握", 0.006),
                ("别", 0.015),
                ("在这", 0.008),
                ("磨叽", 0.005),
                ("越想", 0.006),
                ("这件事", 0.006),
                ("越", 0.012),
                ("憋屈", 0.005),
            ],
            &[
                ('心', 0.012), ('里', 0.015), ('没', 0.015), ('啥', 0.004), ('吧', 0.015),
                ('把', 0.012), ('握', 0.006), ('我', 0.030), ('别', 0.015), ('在', 0.030),
                ('这', 0.025), ('莫', 0.005), ('及', 0.008), ('磨', 0.004), ('叽', 0.002),
                ('越', 0.012), ('想', 0.015), ('件', 0.010), ('事', 0.015), ('憋', 0.003),
                ('屈', 0.003), ('去', 0.015),
            ],
            &[
                (0, 1, 0.30), (1, 2, 0.35), // 心里 -> 没啥 -> 把握
                (3, 4, 0.35), (4, 5, 0.40), // 别 -> 在这 -> 磨叽
                (6, 7, 0.30), (7, 8, 0.30), (8, 9, 0.35), // 越想 -> 这件事 -> 越 -> 憋屈
            ],
            &[
                (0, 1, 0.45), (2, 3, 0.35), (5, 6, 0.50),
                (8, 9, 0.30), (9, 10, 0.40), (10, 13, 0.30), (13, 14, 0.50),
                (15, 16, 0.40), (16, 10, 0.25), (10, 17, 0.40), (17, 18, 0.45),
                (18, 15, 0.30), (15, 19, 0.35), (19, 20, 0.55),
            ],
            &[],
        );
        let personal = HashSet::new();

        // 1. G3 regression guard: `过去搭把手吧` vs `过去搭罢手吧` at lead=1.564 (< 1.60)
        // MUST stay on `过去搭把手吧` now that `same_pinyin_strong_neural = 0.6` is removed!
        let c_bashou = lexicon
            .compose_exact_path(
                &["过去".into(), "搭".into(), "把手".into(), "吧".into()],
                &["guo qu".into(), "da".into(), "ba shou".into(), "ba".into()],
            )
            .unwrap()
            .unwrap();
        let c_bashou_bad = lexicon
            .compose_exact_path(
                &["过去".into(), "搭".into(), "罢手".into(), "吧".into()],
                &["guo qu".into(), "da".into(), "ba shou".into(), "ba".into()],
            )
            .unwrap()
            .unwrap();
        let b_bashou = CandidateResolution {
            consumed_input_bytes: "guoqudabashouba".len(),
            candidates: vec![c_bashou.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_bashou = vec![(c_bashou.clone(), "guoqudabashouba".len())];
        let req_bashou = base_request(
            &lexicon,
            &lm,
            &personal,
            "guoqudabashouba",
            &b_bashou,
            &rows_bashou,
        );
        let bashou_cands = vec![
            RankedCandidate {
                candidate: c_bashou,
                source: CandidateSource::Primary,
                primary_rank: Some(0),
                lexical_score: 0.0,
                char_lp: -10.0,
                unknown_chars: false,
                covered_syllables: 4,
                stage1_score: -10.0,
                struct_bonus: 0.0,
                neural_score: -30.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -49.116,
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
            RankedCandidate {
                candidate: c_bashou_bad,
                source: CandidateSource::Substitution,
                primary_rank: None,
                lexical_score: 0.0,
                char_lp: -10.0,
                unknown_chars: false,
                covered_syllables: 4,
                stage1_score: -10.0,
                struct_bonus: 0.0,
                neural_score: -27.5, // neural_delta = +2.5
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -47.552, // lead = +1.564 (< 1.60)
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
        ];
        assert_eq!(
            select_top_candidate_with_soft_carry_and_hints(
                &req_bashou,
                &bashou_cands,
                &HashMap::new(),
                "",
                false,
                0.0,
                6,
                &StructuredContextSlots::default(),
                &Stage1Hints::default(),
            ),
            0,
            "过去搭把手吧 must not flip to 过去搭罢手吧 at lead=1.564 < 1.60"
        );

        // 2. D2 regression guard: `丢尽了人` vs `丢进了人` at lead=1.40 (< 1.60) holds
        let c_diujin = lexicon
            .compose_exact_path(
                &["丢尽".into(), "了".into(), "人".into()],
                &["diu jin".into(), "le".into(), "ren".into()],
            )
            .unwrap()
            .unwrap();
        let c_diujin_bad = lexicon
            .compose_exact_path(
                &["丢进".into(), "了".into(), "人".into()],
                &["diu jin".into(), "le".into(), "ren".into()],
            )
            .unwrap()
            .unwrap();
        let b_diujin = CandidateResolution {
            consumed_input_bytes: "diujinleren".len(),
            candidates: vec![c_diujin.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_diujin = vec![(c_diujin.clone(), "diujinleren".len())];
        let req_diujin = base_request(
            &lexicon,
            &lm,
            &personal,
            "diujinleren",
            &b_diujin,
            &rows_diujin,
        );
        let diujin_cands = vec![
            RankedCandidate {
                candidate: c_diujin,
                source: CandidateSource::Primary,
                primary_rank: Some(0),
                lexical_score: 0.0,
                char_lp: -8.0,
                unknown_chars: false,
                covered_syllables: 2,
                stage1_score: -8.0,
                struct_bonus: 0.0,
                neural_score: -20.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -30.0,
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
            RankedCandidate {
                candidate: c_diujin_bad,
                source: CandidateSource::Substitution,
                primary_rank: None,
                lexical_score: 0.0,
                char_lp: -8.0,
                unknown_chars: false,
                covered_syllables: 2,
                stage1_score: -8.0,
                struct_bonus: 0.0,
                neural_score: -17.5,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -28.6, // lead = +1.40 (< 1.60)
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
        ];
        assert_eq!(
            select_top_candidate_with_soft_carry_and_hints(
                &req_diujin,
                &diujin_cands,
                &HashMap::new(),
                "",
                false,
                0.0,
                4,
                &StructuredContextSlots::default(),
                &Stage1Hints::default(),
            ),
            0,
            "D2: 丢尽了人 must not flip to 丢进了人 at lead=1.40 < 1.60"
        );

        // 3. Cold-start 2-char modal+pronoun tail word `心里|没啥|吧我` recovers `心里没啥把握`
        let c_bawo_modal = lexicon
            .compose_exact_path(
                &["心里".into(), "没啥".into(), "吧我".into()],
                &["xin li".into(), "mei sha".into(), "ba wo".into()],
            )
            .unwrap()
            .unwrap();
        let b_bawo_modal = CandidateResolution {
            consumed_input_bytes: "xinlimeishabawo".len(),
            candidates: vec![c_bawo_modal.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_bawo_modal = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "xinlimeishabawo",
            &b_bawo_modal,
            &[(c_bawo_modal, "xinlimeishabawo".len())],
        ))
        .unwrap();
        assert_eq!(out_bawo_modal[0].0.term, "心里没啥把握");

        // 4. Adjacent 1+1 split `别|在这|莫|及` rescues high-weight RecallOnly `磨叽` -> Top-1 `别在这磨叽`
        let c_moji_split = lexicon
            .compose_exact_path(
                &["别".into(), "在这".into(), "莫".into(), "及".into()],
                &["bie".into(), "zai zhe".into(), "mo".into(), "ji".into()],
            )
            .unwrap()
            .unwrap();
        let b_moji_split = CandidateResolution {
            consumed_input_bytes: "biezaizhemoji".len(),
            candidates: vec![c_moji_split.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_moji_split = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "biezaizhemoji",
            &b_moji_split,
            &[(c_moji_split, "biezaizhemoji".len())],
        ))
        .unwrap();
        assert_eq!(out_moji_split[0].0.term, "别在这磨叽");

        // 5. Symmetric F1d + RecallOnly multi-syllable coverage promotes `越想这件事越憋屈` over `越|想|这件事|越|别|去`
        let c_yue_bad = lexicon
            .compose_exact_path(
                &["越".into(), "想".into(), "这件事".into(), "越".into(), "别".into(), "去".into()],
                &["yue".into(), "xiang".into(), "zhe jian shi".into(), "yue".into(), "bie".into(), "qu".into()],
            )
            .unwrap()
            .unwrap();
        let b_yue = CandidateResolution {
            consumed_input_bytes: "yuexiangzhejianshiyuebiequ".len(),
            candidates: vec![c_yue_bad.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_yue = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "yuexiangzhejianshiyuebiequ",
            &b_yue,
            &[(c_yue_bad, "yuexiangzhejianshiyuebiequ".len())],
        ))
        .unwrap();
        assert_eq!(out_yue[0].0.term, "越想这件事越憋屈");
    }

    #[test]
    fn round5_s1_s5_synthesis_modal_before_sub_shared_long_exclusion_same_frame_and_tail_backoff() {
        use ime_lexicon::{LayeredSourceEntry, encode_layered};

        let entries = vec![
            LayeredSourceEntry {
                entry: SourceEntry { term: "赶".into(), pinyin: "gan".into(), weight: 60_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "模版吧".into(), pinyin: "mo ban ba".into(), weight: 5_241.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "模版".into(), pinyin: "mo ban".into(), weight: 30_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "末班".into(), pinyin: "mo ban".into(), weight: 20_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "巴士".into(), pinyin: "ba shi".into(), weight: 40_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "是".into(), pinyin: "shi".into(), weight: 10_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "回家".into(), pinyin: "hui jia".into(), weight: 150_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "弄得".into(), pinyin: "nong de".into(), weight: 126_660.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "弄的".into(), pinyin: "nong de".into(), weight: 80_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "里外不是人".into(), pinyin: "li wai bu shi ren".into(), weight: 1_095.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "丢尽".into(), pinyin: "diu jin".into(), weight: 4_945.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "丢尽了".into(), pinyin: "diu jin le".into(), weight: 4_857.4 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "丢进".into(), pinyin: "diu jin".into(), weight: 4_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "了".into(), pinyin: "le".into(), weight: 5_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "人".into(), pinyin: "ren".into(), weight: 4_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "拔丝地瓜".into(), pinyin: "ba si di gua".into(), weight: 10_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "能拉".into(), pinyin: "neng la".into(), weight: 8_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "能".into(), pinyin: "neng".into(), weight: 2_000_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "拉丝".into(), pinyin: "la si".into(), weight: 2_985.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "斯".into(), pinyin: "si".into(), weight: 600_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "那他".into(), pinyin: "na ta".into(), weight: 19_850.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "拿他".into(), pinyin: "na ta".into(), weight: 17_115.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "一点".into(), pinyin: "yi dian".into(), weight: 200_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "办法".into(), pinyin: "ban fa".into(), weight: 180_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "没有".into(), pinyin: "mei you".into(), weight: 400_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "聊天".into(), pinyin: "liao tian".into(), weight: 80_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "天儿".into(), pinyin: "tian er".into(), weight: 8_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "儿".into(), pinyin: "er".into(), weight: 100_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "协会".into(), pinyin: "xie hui".into(), weight: 150_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "会儿".into(), pinyin: "hui er".into(), weight: 25_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "越想".into(), pinyin: "yue xiang".into(), weight: 35_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "这件事".into(), pinyin: "zhe jian shi".into(), weight: 60_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "越".into(), pinyin: "yue".into(), weight: 500_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "憋屈".into(), pinyin: "bie qu".into(), weight: 12_000.0 },
                role: LexiconLayerRole::RecallOnly,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "别".into(), pinyin: "bie".into(), weight: 500_000.0 },
                role: LexiconLayerRole::Trusted,
            },
            LayeredSourceEntry {
                entry: SourceEntry { term: "去".into(), pinyin: "qu".into(), weight: 1_500_000.0 },
                role: LexiconLayerRole::Trusted,
            },
        ];
        let lexicon = Lexicon::from_bytes(encode_layered(&entries).unwrap()).unwrap();
        let lm = build_mini_lm(
            &[
                ("赶", 0.006),
                ("末班", 0.005),
                ("巴士", 0.005),
                ("回家", 0.012),
                ("拔丝地瓜", 0.003),
                ("能", 0.020),
                ("拉丝", 0.004),
                ("能拉", 0.002),
                ("斯", 0.006),
                ("拿他", 0.004),
                ("一点", 0.015),
                ("办法", 0.012),
                ("没有", 0.025),
            ],
            &[
                ('赶', 0.006), ('末', 0.006), ('班', 0.008), ('巴', 0.008), ('士', 0.008),
                ('回', 0.012), ('家', 0.015), ('模', 0.006), ('版', 0.006), ('吧', 0.015),
                ('是', 0.030), ('拔', 0.004), ('丝', 0.005), ('地', 0.015), ('瓜', 0.004),
                ('能', 0.020), ('拉', 0.008), ('斯', 0.004), ('那', 0.025), ('拿', 0.008),
                ('他', 0.030), ('一', 0.040), ('点', 0.015), ('办', 0.010), ('法', 0.012),
                ('没', 0.020), ('有', 0.030),
            ],
            &[
                (0, 1, 0.30), (1, 2, 0.35), (2, 3, 0.35), // 赶 -> 末班 -> 巴士 -> 回家
                (4, 5, 0.30), (5, 6, 0.35), // 拔丝地瓜 -> 能 -> 拉丝
                (9, 10, 0.25), (10, 11, 0.35), (11, 12, 0.35), // 拿他 -> 一点 -> 办法 -> 没有
            ],
            &[
                (0, 1, 0.30), (1, 2, 0.45), (2, 3, 0.30), (3, 4, 0.45), (4, 5, 0.30), (5, 6, 0.50),
                (11, 12, 0.35), (12, 13, 0.30), (13, 14, 0.45), (14, 15, 0.25), (15, 16, 0.30),
                (16, 12, 0.25), (16, 17, 0.45), // ('拉','斯') foreign transliteration bigram
                (19, 20, 0.30), (20, 21, 0.25), (21, 22, 0.45), (22, 23, 0.25), (23, 24, 0.50),
                (24, 25, 0.25), (25, 26, 0.55),
            ],
            &[],
        );
        let personal = HashSet::new();

        // S1: `stage1_modal_merge_recall` runs BEFORE 1-word sub so `赶|模版吧|是|回家` -> `赶|模版|巴士|回家` -> `赶|末班|巴士|回家`
        let c_gan_bad = lexicon
            .compose_exact_path(
                &["赶".into(), "模版吧".into(), "是".into(), "回家".into()],
                &["gan".into(), "mo ban ba".into(), "shi".into(), "hui jia".into()],
            )
            .unwrap()
            .unwrap();
        let b_gan = CandidateResolution {
            consumed_input_bytes: "ganmobanbashihuijia".len(),
            candidates: vec![c_gan_bad.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_gan = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "ganmobanbashihuijia",
            &b_gan,
            &[(c_gan_bad, "ganmobanbashihuijia".len())],
        ))
        .unwrap();
        assert_eq!(out_gan[0].0.term, "赶末班巴士回家");

        // S2.3: 2-char erhua stem `聊天|儿` gets +4.2 while `*协会|儿` gets 0.0
        let mut erhua_cache = HashMap::new();
        let mut er_compound_cache = HashMap::new();
        assert_eq!(
            empirical_erhua_adhesion_bonus(
                &lexicon,
                &["聊天".into(), "儿".into()],
                &["liao tian".into(), "er".into()],
                &mut erhua_cache,
                &mut er_compound_cache,
            )
            .unwrap(),
            4.2
        );
        assert_eq!(
            empirical_erhua_adhesion_bonus(
                &lexicon,
                &["协会".into(), "儿".into()],
                &["xie hui".into(), "er".into()],
                &mut erhua_cache,
                &mut er_compound_cache,
            )
            .unwrap(),
            0.0
        );

        // S3.1: Shared low-weight 5-char idiom `里外不是人` MUST NOT unlock 0.04 moat for `弄的|里外不是人`
        let c_nongde = lexicon
            .compose_exact_path(
                &["弄得".into(), "里外不是人".into()],
                &["nong de".into(), "li wai bu shi ren".into()],
            )
            .unwrap()
            .unwrap();
        let c_nongde_bad = lexicon
            .compose_exact_path(
                &["弄的".into(), "里外不是人".into()],
                &["nong de".into(), "li wai bu shi ren".into()],
            )
            .unwrap()
            .unwrap();
        let b_nong = CandidateResolution {
            consumed_input_bytes: "nongdeliwaibushiren".len(),
            candidates: vec![c_nongde.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_nong = vec![(c_nongde.clone(), "nongdeliwaibushiren".len())];
        let req_nong = base_request(
            &lexicon,
            &lm,
            &personal,
            "nongdeliwaibushiren",
            &b_nong,
            &rows_nong,
        );
        let nong_cands = vec![
            RankedCandidate {
                candidate: c_nongde,
                source: CandidateSource::Primary,
                primary_rank: Some(0),
                lexical_score: 0.0,
                char_lp: -12.0,
                unknown_chars: false,
                covered_syllables: 7,
                stage1_score: -12.0,
                struct_bonus: 0.0,
                neural_score: -25.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -41.797,
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
            RankedCandidate {
                candidate: c_nongde_bad,
                source: CandidateSource::Substitution,
                primary_rank: None,
                lexical_score: 0.0,
                char_lp: -12.0,
                unknown_chars: false,
                covered_syllables: 7,
                stage1_score: -12.0,
                struct_bonus: 0.0,
                neural_score: -23.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -41.603, // lead = +0.194
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
        ];
        let mut hints_shared = Stage1Hints::default();
        hints_shared.low_weight_long_terms.insert(
            "弄得里外不是人".to_owned(),
            vec![("里外不是人".to_owned(), 1_095.0)],
        );
        assert_eq!(
            select_top_candidate_with_soft_carry_and_hints(
                &req_nong,
                &nong_cands,
                &HashMap::new(),
                "",
                false,
                0.0,
                7,
                &StructuredContextSlots::default(),
                &hints_shared,
            ),
            0,
            "shared low-weight idiom 里外不是人 must not unlock 0.04 moat for 弄的"
        );

        // S3.1: Regular aspect compound `丢尽了` (`丢尽` 4945 >= 2500 + `了`) is excluded from low_weight_long_terms
        let c_diujinle = lexicon
            .compose_exact_path(
                &["丢尽了".into(), "人".into()],
                &["diu jin le".into(), "ren".into()],
            )
            .unwrap()
            .unwrap();
        let b_diujinle = CandidateResolution {
            consumed_input_bytes: "diujinleren".len(),
            candidates: vec![c_diujinle.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_diujinle = vec![(c_diujinle, "diujinleren".len())];
        let req_diujinle = base_request(
            &lexicon,
            &lm,
            &personal,
            "diujinleren",
            &b_diujinle,
            &rows_diujinle,
        );
        let (_, _, hints_diu) = stage1_collect_and_score(
            &req_diujinle,
            &[(0, &rows_diujinle[0].0)],
            "",
            "",
            0.0,
            false,
            false,
            4,
            &StructuredContextSlots::default(),
        )
        .unwrap();
        assert!(
            !hints_diu.low_weight_long_terms.contains_key("丢尽了人"),
            "regular aspect compound 丢尽了 must not be flagged in low_weight_long_terms"
        );

        // S3.2: Same-frame sibling (`越想|这件事|越|憋屈` vs `越想|这件事|越|别|去`, both F1d=4.5) wins at lead=1.368 >= 0.50
        let c_yue_r0 = lexicon
            .compose_exact_path(
                &["越想".into(), "这件事".into(), "越".into(), "别".into(), "去".into()],
                &["yue xiang".into(), "zhe jian shi".into(), "yue".into(), "bie".into(), "qu".into()],
            )
            .unwrap()
            .unwrap();
        let c_yue_win = lexicon
            .compose_selectable_path_with_min_syls(
                &["越想".into(), "这件事".into(), "越".into(), "憋屈".into()],
                &["yue xiang".into(), "zhe jian shi".into(), "yue".into(), "bie qu".into()],
                8,
                STAGE1_RECALL_ONLY_MIN_WEIGHT,
            )
            .unwrap()
            .unwrap();
        let b_yue_sib = CandidateResolution {
            consumed_input_bytes: "yuexiangzhejianshiyuebiequ".len(),
            candidates: vec![c_yue_r0.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_yue_sib = vec![(c_yue_r0.clone(), "yuexiangzhejianshiyuebiequ".len())];
        let req_yue_sib = base_request(
            &lexicon,
            &lm,
            &personal,
            "yuexiangzhejianshiyuebiequ",
            &b_yue_sib,
            &rows_yue_sib,
        );
        let yue_sib_cands = vec![
            RankedCandidate {
                candidate: c_yue_r0,
                source: CandidateSource::Primary,
                primary_rank: Some(0),
                lexical_score: 0.0,
                char_lp: -12.0,
                unknown_chars: false,
                covered_syllables: 5,
                stage1_score: -12.0,
                struct_bonus: 0.0,
                neural_score: -25.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -49.106,
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
            RankedCandidate {
                candidate: c_yue_win,
                source: CandidateSource::Substitution,
                primary_rank: None,
                lexical_score: 0.0,
                char_lp: -12.0,
                unknown_chars: false,
                covered_syllables: 7,
                stage1_score: -12.0,
                struct_bonus: 0.0,
                neural_score: -23.5,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -47.738, // lead = +1.368 >= 0.50
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
        ];
        assert_eq!(
            select_top_candidate_with_soft_carry_and_hints(
                &req_yue_sib,
                &yue_sib_cands,
                &HashMap::new(),
                "",
                false,
                0.0,
                8,
                &StructuredContextSlots::default(),
                &Stage1Hints::default(),
            ),
            1,
            "same-frame sibling 越想这件事越憋屈 must win at lead=1.368 >= 0.50"
        );

        // S4.2: Tail unattested char-bigram backoff countermeasure flips `拔丝地瓜|能拉|斯` -> `拔丝地瓜能拉丝`
        let c_lasi_bad = lexicon
            .compose_exact_path(
                &["拔丝地瓜".into(), "能拉".into(), "斯".into()],
                &["ba si di gua".into(), "neng la".into(), "si".into()],
            )
            .unwrap()
            .unwrap();
        let b_lasi = CandidateResolution {
            consumed_input_bytes: "basidiguanenglasi".len(),
            candidates: vec![c_lasi_bad.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_lasi = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "basidiguanenglasi",
            &b_lasi,
            &[(c_lasi_bad, "basidiguanenglasi".len())],
        ))
        .unwrap();
        assert_eq!(out_lasi[0].0.term, "拔丝地瓜能拉丝");

        // S5.1: Cold-start 2-char `那他` -> `拿他` with F2a +4.5 wins `拿他一点办法没有`
        let c_nata_bad = lexicon
            .compose_exact_path(
                &["那他".into(), "一点".into(), "办法".into(), "没有".into()],
                &["na ta".into(), "yi dian".into(), "ban fa".into(), "mei you".into()],
            )
            .unwrap()
            .unwrap();
        let b_nata = CandidateResolution {
            consumed_input_bytes: "natayidianbanfameiyou".len(),
            candidates: vec![c_nata_bad.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_nata = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "natayidianbanfameiyou",
            &b_nata,
            &[(c_nata_bad, "natayidianbanfameiyou".len())],
        ))
        .unwrap();
        assert_eq!(out_nata[0].0.term, "拿他一点办法没有");
    }

    #[test]
    fn round6_g3_four_guards_and_d1_xintongshi_low_weight_long() {
        let entries = vec![
            SourceEntry { term: "把握".into(), pinyin: "ba wo".into(), weight: 90_000.0 },
            SourceEntry { term: "把我".into(), pinyin: "ba wo".into(), weight: 376_960.0 },
            SourceEntry { term: "发展".into(), pinyin: "fa zhan".into(), weight: 200_000.0 },
            SourceEntry { term: "方向".into(), pinyin: "fang xiang".into(), weight: 180_000.0 },
            SourceEntry { term: "歇会儿".into(), pinyin: "xie hui er".into(), weight: 18_000.0 },
            SourceEntry { term: "吧".into(), pinyin: "ba".into(), weight: 1_500_000.0 },
            SourceEntry { term: "咱".into(), pinyin: "zan".into(), weight: 200_000.0 },
            SourceEntry { term: "再".into(), pinyin: "zai".into(), weight: 1_500_000.0 },
            SourceEntry { term: "在".into(), pinyin: "zai".into(), weight: 25_000_000.0 },
            SourceEntry { term: "继续".into(), pinyin: "ji xu".into(), weight: 180_000.0 },
            SourceEntry { term: "汇报".into(), pinyin: "hui bao".into(), weight: 80_000.0 },
            SourceEntry { term: "回报".into(), pinyin: "hui bao".into(), weight: 60_000.0 },
            SourceEntry { term: "给".into(), pinyin: "gei".into(), weight: 1_200_000.0 },
            SourceEntry { term: "心同时".into(), pinyin: "xin tong shi".into(), weight: 5_745.0 },
            SourceEntry { term: "新同事".into(), pinyin: "xin tong shi".into(), weight: 255.0 },
            SourceEntry { term: "做记录".into(), pinyin: "zuo ji lu".into(), weight: 12_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = build_mini_lm(
            &[
                ("把握", 0.008),
                ("发展", 0.012),
                ("方向", 0.010),
                ("歇会儿", 0.004),
                ("吧", 0.015),
                ("咱", 0.006),
                ("再", 0.015),
                ("继续", 0.010),
                ("今天", 0.015),
                ("汇报", 0.008),
                ("回报", 0.005),
                ("给", 0.020),
                ("新同事", 0.005),
                ("做记录", 0.004),
            ],
            &[
                ('把', 0.012), ('握', 0.006), ('我', 0.030), ('发', 0.015), ('展', 0.010),
                ('方', 0.012), ('向', 0.012), ('歇', 0.003), ('会', 0.015), ('儿', 0.006),
                ('吧', 0.015), ('咱', 0.006), ('再', 0.015), ('在', 0.030), ('继', 0.006),
                ('续', 0.006), ('今', 0.015), ('天', 0.018), ('汇', 0.006), ('回', 0.012),
                ('报', 0.010), ('给', 0.020), ('心', 0.012), ('新', 0.015), ('同', 0.012),
                ('时', 0.015), ('事', 0.015), ('做', 0.008), ('记', 0.015), ('录', 0.004),
            ],
            &[
                (0, 1, 0.35), (1, 2, 0.45), // 把握 -> 发展 -> 方向
                (3, 4, 0.30), (4, 5, 0.25), (5, 6, 0.35), (6, 7, 0.40), // 歇会儿 -> 吧 -> 咱 -> 再 -> 继续
                (8, 9, 0.35), // 今天 -> 汇报
                (11, 12, 0.30), (12, 13, 0.35), // 给 -> 新同事 -> 做记录
            ],
            &[
                (0, 1, 0.55), (3, 4, 0.50), (5, 6, 0.50),
                (11, 12, 0.35), (12, 14, 0.35), (14, 15, 0.55),
                (16, 17, 0.55), (17, 18, 0.25), (18, 20, 0.50),
            ],
            &[],
        );
        let personal = HashSet::new();

        // 1. FG_049: `把握发展方向` stays Top-1
        let c_fg049 = lexicon
            .compose_exact_path(
                &["把握".into(), "发展".into(), "方向".into()],
                &["ba wo".into(), "fa zhan".into(), "fang xiang".into()],
            )
            .unwrap()
            .unwrap();
        let b_fg049 = CandidateResolution {
            consumed_input_bytes: "bawofazhanfangxiang".len(),
            candidates: vec![c_fg049.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_fg049 = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "bawofazhanfangxiang",
            &b_fg049,
            &[(c_fg049, "bawofazhanfangxiang".len())],
        ))
        .unwrap();
        assert_eq!(out_fg049[0].0.term, "把握发展方向");

        // 2. FG_063: `歇会儿吧咱再继续` stays Top-1 (no standalone bonus hijacking `再` -> `在`)
        let c_fg063 = lexicon
            .compose_exact_path(
                &["歇会儿".into(), "吧".into(), "咱".into(), "再".into(), "继续".into()],
                &["xie hui er".into(), "ba".into(), "zan".into(), "zai".into(), "ji xu".into()],
            )
            .unwrap()
            .unwrap();
        let b_fg063 = CandidateResolution {
            consumed_input_bytes: "xiehuierbazanzaijixu".len(),
            candidates: vec![c_fg063.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let out_fg063 = rank_and_format(base_request(
            &lexicon,
            &lm,
            &personal,
            "xiehuierbazanzaijixu",
            &b_fg063,
            &[(c_fg063, "xiehuierbazanzaijixu".len())],
        ))
        .unwrap();
        assert_eq!(out_fg063[0].0.term, "歇会儿吧咱再继续");

        // 3. FG_134: `今天` + `huibao` stays `汇报`
        let base_hb = CandidateResolution {
            consumed_input_bytes: "huibao".len(),
            candidates: lexicon.query("huibao", 4).unwrap(),
            kind: CandidateResolutionKind::Exact,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_hb: Vec<(Candidate, usize)> = base_hb
            .candidates
            .iter()
            .cloned()
            .map(|c| (c, "huibao".len()))
            .collect();
        let mut req_hb = base_request(&lexicon, &lm, &personal, "huibao", &base_hb, &rows_hb);
        req_hb.context = "今天";
        let out_hb = rank_and_format(req_hb).unwrap();
        assert_eq!(out_hb[0].0.term, "汇报");

        // 4. `给心同时做记录` retains `心同时` (5745 < 8000) in `low_weight_long_terms`
        let c_xts = lexicon
            .compose_exact_path(
                &["给".into(), "心同时".into(), "做记录".into()],
                &["gei".into(), "xin tong shi".into(), "zuo ji lu".into()],
            )
            .unwrap()
            .unwrap();
        let b_xts = CandidateResolution {
            consumed_input_bytes: "geixintongshizuojilu".len(),
            candidates: vec![c_xts.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_xts = vec![(c_xts, "geixintongshizuojilu".len())];
        let req_xts = base_request(
            &lexicon,
            &lm,
            &personal,
            "geixintongshizuojilu",
            &b_xts,
            &rows_xts,
        );
        let (_, _, hints_xts) = stage1_collect_and_score(
            &req_xts,
            &[(0, &rows_xts[0].0)],
            "",
            "",
            0.0,
            false,
            false,
            7,
            &StructuredContextSlots::default(),
        )
        .unwrap();
        assert!(
            hints_xts
                .low_weight_long_terms
                .get("给心同时做记录")
                .is_some_and(|subs| subs.iter().any(|(t, _)| t == "心同时")),
            "low-weight 3-char 心同时 must be tracked in low_weight_long_terms"
        );
    }

    #[test]
    fn round7_s4_2_tail_particle_erhua_immunity_and_tiered_low_weight_long_thresholds() {
        let entries = vec![
            SourceEntry { term: "过去".into(), pinyin: "guo qu".into(), weight: 200_000.0 },
            SourceEntry { term: "搭把手".into(), pinyin: "da ba shou".into(), weight: 3_200.0 },
            SourceEntry { term: "搭".into(), pinyin: "da".into(), weight: 300_000.0 },
            SourceEntry { term: "罢手".into(), pinyin: "ba shou".into(), weight: 12_000.0 },
            SourceEntry { term: "手把".into(), pinyin: "shou ba".into(), weight: 15_000.0 },
            SourceEntry { term: "吧".into(), pinyin: "ba".into(), weight: 1_500_000.0 },
            SourceEntry { term: "聊天".into(), pinyin: "liao tian".into(), weight: 80_000.0 },
            SourceEntry { term: "儿".into(), pinyin: "er".into(), weight: 100_000.0 },
            SourceEntry { term: "天而".into(), pinyin: "tian er".into(), weight: 8_000.0 },
            SourceEntry { term: "给".into(), pinyin: "gei".into(), weight: 1_200_000.0 },
            SourceEntry { term: "心同时".into(), pinyin: "xin tong shi".into(), weight: 5_745.0 },
            SourceEntry { term: "新同事".into(), pinyin: "xin tong shi".into(), weight: 2_500.0 },
            SourceEntry { term: "做记录".into(), pinyin: "zuo ji lu".into(), weight: 12_000.0 },
        ];
        let lexicon = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = build_mini_lm(
            &[
                ("过去", 0.008),
                ("搭把手", 0.002),
                ("吧", 0.015),
                ("聊天", 0.006),
                ("儿", 0.006),
                ("给", 0.020),
                ("心同时", 0.002),
                ("新同事", 0.004),
                ("做记录", 0.004),
            ],
            &[
                ('过', 0.015), ('去', 0.015), ('搭', 0.008), ('把', 0.012), ('手', 0.010),
                ('吧', 0.015), ('聊', 0.004), ('天', 0.018), ('儿', 0.006), ('给', 0.020),
                ('心', 0.012), ('新', 0.015), ('同', 0.012), ('时', 0.015), ('事', 0.015),
                ('做', 0.008), ('记', 0.015), ('录', 0.004), ('罢', 0.004),
            ],
            &[],
            &[
                (4, 5, 0.35), // ('手','吧') strong char bigram without word bigram ("搭把手","吧")
                (7, 8, 0.40), // ('天','儿') strong char bigram without word bigram ("聊天","儿")
            ],
            &[],
        );
        let personal = HashSet::new();

        // 1. S4.2 immunity: `过去|搭把手|吧` and `聊天|儿` MUST NOT be chimera_penalized
        let c_fg045 = lexicon
            .compose_exact_path(
                &["过去".into(), "搭把手".into(), "吧".into()],
                &["guo qu".into(), "da ba shou".into(), "ba".into()],
            )
            .unwrap()
            .unwrap();
        let b_fg045 = CandidateResolution {
            consumed_input_bytes: "guoqudabashouba".len(),
            candidates: vec![c_fg045.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_fg045 = vec![(c_fg045.clone(), "guoqudabashouba".len())];
        let req_fg045 = base_request(
            &lexicon,
            &lm,
            &personal,
            "guoqudabashouba",
            &b_fg045,
            &rows_fg045,
        );
        let (ranked_fg045, _, _) = stage1_collect_and_score(
            &req_fg045,
            &[(0, &rows_fg045[0].0)],
            "",
            "",
            0.0,
            false,
            false,
            6,
            &StructuredContextSlots::default(),
        )
        .unwrap();
        assert!(
            !ranked_fg045[0].chimera_penalized,
            "过去|搭把手|吧 must be immune to S4.2 tail backoff penalty"
        );

        let c_erhua = lexicon
            .compose_exact_path(
                &["聊天".into(), "儿".into()],
                &["liao tian".into(), "er".into()],
            )
            .unwrap()
            .unwrap();
        let b_erhua = CandidateResolution {
            consumed_input_bytes: "liaotianer".len(),
            candidates: vec![c_erhua.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_erhua = vec![(c_erhua, "liaotianer".len())];
        let req_erhua = base_request(
            &lexicon,
            &lm,
            &personal,
            "liaotianer",
            &b_erhua,
            &rows_erhua,
        );
        let (ranked_erhua, _, _) = stage1_collect_and_score(
            &req_erhua,
            &[(0, &rows_erhua[0].0)],
            "",
            "",
            0.0,
            false,
            false,
            3,
            &StructuredContextSlots::default(),
        )
        .unwrap();
        assert!(
            !ranked_erhua[0].chimera_penalized,
            "聊天|儿 must be immune to S4.2 tail backoff penalty"
        );

        // 2. Non-glue low-weight 3-char idiom (`搭把手`, even when weight < 1_500.0!) MUST NOT
        // allow lower-coverage fragmentation (`过去|搭把手|吧` cov=5 vs `过去|搭|罢手|吧` cov=4)
        assert!(!is_function_glue_long_term("搭把手"));
        assert!(is_function_glue_long_term("拿点东西"));
        assert!(is_function_glue_long_term("模版吧"));
        let c_fg045_bad = lexicon
            .compose_exact_path(
                &["过去".into(), "搭".into(), "罢手".into(), "吧".into()],
                &["guo qu".into(), "da".into(), "ba shou".into(), "ba".into()],
            )
            .unwrap()
            .unwrap();
        let fg045_cands = vec![
            RankedCandidate {
                candidate: c_fg045,
                source: CandidateSource::Primary,
                primary_rank: Some(0),
                lexical_score: 0.0,
                char_lp: -10.0,
                unknown_chars: false,
                covered_syllables: 5,
                stage1_score: -10.0,
                struct_bonus: 0.0,
                neural_score: -30.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -49.116,
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
            RankedCandidate {
                candidate: c_fg045_bad,
                source: CandidateSource::Substitution,
                primary_rank: None,
                lexical_score: 0.0,
                char_lp: -10.0,
                unknown_chars: false,
                covered_syllables: 4, // lower coverage than rank0 (5)
                stage1_score: -10.0,
                struct_bonus: 0.0,
                neural_score: -27.5, // neural_delta = +2.5 >= 1.8
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -47.552, // lead = +1.564
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
        ];
        for sample_w in [800.0_f32, 3_200.0_f32] {
            let mut hints_fg045 = Stage1Hints::default();
            hints_fg045.low_weight_long_terms.insert(
                "过去搭把手吧".to_owned(),
                vec![("搭把手".to_owned(), sample_w)],
            );
            assert_eq!(
                select_top_candidate_with_soft_carry_and_hints(
                    &req_fg045,
                    &fg045_cands,
                    &HashMap::new(),
                    "",
                    false,
                    0.0,
                    6,
                    &StructuredContextSlots::default(),
                    &hints_fg045,
                ),
                0,
                "non-glue 搭把手 (weight={sample_w}) must not allow lower-coverage 过去搭罢手吧 to win"
            );
        }

        // 3. Mid-low tier [1_500, 8_000) requires lead >= 0.45 at equal coverage (blocks 0.30 noise, allows 0.50 `给新同事做记录`)
        let c_xts_r0 = lexicon
            .compose_exact_path(
                &["给".into(), "心同时".into(), "做记录".into()],
                &["gei".into(), "xin tong shi".into(), "zuo ji lu".into()],
            )
            .unwrap()
            .unwrap();
        let c_xts_good = lexicon
            .compose_exact_path(
                &["给".into(), "新同事".into(), "做记录".into()],
                &["gei".into(), "xin tong shi".into(), "zuo ji lu".into()],
            )
            .unwrap()
            .unwrap();
        let b_xts = CandidateResolution {
            consumed_input_bytes: "geixintongshizuojilu".len(),
            candidates: vec![c_xts_r0.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_xts = vec![(c_xts_r0.clone(), "geixintongshizuojilu".len())];
        let req_xts = base_request(
            &lexicon,
            &lm,
            &personal,
            "geixintongshizuojilu",
            &b_xts,
            &rows_xts,
        );
        let mut xts_cands = vec![
            RankedCandidate {
                candidate: c_xts_r0,
                source: CandidateSource::Primary,
                primary_rank: Some(0),
                lexical_score: 0.0,
                char_lp: -12.0,
                unknown_chars: false,
                covered_syllables: 6,
                stage1_score: -12.0,
                struct_bonus: 0.0,
                neural_score: -25.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -49.50,
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
            RankedCandidate {
                candidate: c_xts_good,
                source: CandidateSource::Substitution,
                primary_rank: None,
                lexical_score: 0.0,
                char_lp: -12.0,
                unknown_chars: false,
                covered_syllables: 6,
                stage1_score: -12.0,
                struct_bonus: 0.0,
                neural_score: -23.0, // neural_delta = +2.0 >= 1.8
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -49.20, // lead = +0.30 (< 0.45)
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
            spoken_total_bonus: 0.0,
            },
        ];
        let mut hints_xts = Stage1Hints::default();
        hints_xts.low_weight_long_terms.insert(
            "给心同时做记录".to_owned(),
            vec![("心同时".to_owned(), 5_745.0)],
        );
        assert_eq!(
            select_top_candidate_with_soft_carry_and_hints(
                &req_xts,
                &xts_cands,
                &HashMap::new(),
                "",
                false,
                0.0,
                7,
                &StructuredContextSlots::default(),
                &hints_xts,
            ),
            0,
            "mid-low [1500,8000) tier must block tiny noise lead=0.30 < 0.45"
        );
        xts_cands[1].final_score = -49.00; // lead = +0.50 >= 0.45
        assert_eq!(
            select_top_candidate_with_soft_carry_and_hints(
                &req_xts,
                &xts_cands,
                &HashMap::new(),
                "",
                false,
                0.0,
                7,
                &StructuredContextSlots::default(),
                &hints_xts,
            ),
            1,
            "mid-low [1500,8000) tier must allow equal-coverage 给新同事做记录 at lead=0.50 >= 0.45"
        );
    }

    #[test]
    fn neon_round1_review_regression_guards() {
        // 1. P2 #6c / C5: `is_function_glue_long_term` only flags trailing modal clitics, excluding
        // `'呵'`, ABB reduplicated adjective tails (`笑呵呵`, `乐呵呵`, `笑哈哈`), and mid-word
        // lexical morphemes (`细心呵护`, `摇旗呐喊`, `啦啦队`).
        assert!(!is_function_glue_long_term("细心呵护"));
        assert!(!is_function_glue_long_term("摇旗呐喊"));
        assert!(!is_function_glue_long_term("啦啦队"));
        assert!(!is_function_glue_long_term("笑呵呵"));
        assert!(!is_function_glue_long_term("乐呵呵"));
        assert!(!is_function_glue_long_term("笑哈哈"));
        assert!(is_function_glue_long_term("罢手吧"));
        assert!(is_function_glue_long_term("模版吧"));

        // 2. P1 #2 / C2 (`ba_lexical_cancel` >= 9_500.0 & excludes `把式/把门`), P1 #4 / C4,
        // P2 #6d / C5 (`empirical_erhua_adhesion_bonus` zero net penalty when F3 == 0.0),
        // P2 #5 / C5 (`held_by_dictionary` blocks comma/soft carry leak into `< 3`-syl exact words).
        let entries = vec![
            SourceEntry { term: "把".into(), pinyin: "ba".into(), weight: 200_000.0 },
            SourceEntry { term: "事".into(), pinyin: "shi".into(), weight: 150_000.0 },
            SourceEntry { term: "巴士".into(), pinyin: "ba shi".into(), weight: 80_000.0 },
            SourceEntry { term: "把式".into(), pinyin: "ba shi".into(), weight: 4_790.0 },
            SourceEntry { term: "把门".into(), pinyin: "ba men".into(), weight: 36_200.0 },
            SourceEntry { term: "把握".into(), pinyin: "ba wo".into(), weight: 90_000.0 },
            SourceEntry { term: "把我".into(), pinyin: "ba wo".into(), weight: 100_000.0 },
            SourceEntry { term: "处理".into(), pinyin: "chu li".into(), weight: 120_000.0 },
            SourceEntry { term: "好".into(), pinyin: "hao".into(), weight: 200_000.0 },
            SourceEntry { term: "说明白".into(), pinyin: "shuo ming bai".into(), weight: 30_000.0 },
            SourceEntry { term: "钱".into(), pinyin: "qian".into(), weight: 100_000.0 },
            SourceEntry { term: "在".into(), pinyin: "zai".into(), weight: 300_000.0 },
            SourceEntry { term: "潜在".into(), pinyin: "qian zai".into(), weight: 150_000.0 },
            SourceEntry { term: "包里".into(), pinyin: "bao li".into(), weight: 50_000.0 },
            SourceEntry { term: "协会".into(), pinyin: "xie hui".into(), weight: 90_000.0 },
            SourceEntry { term: "儿".into(), pinyin: "er".into(), weight: 20_000.0 },
            SourceEntry { term: "且".into(), pinyin: "qie".into(), weight: 40_000.0 },
            SourceEntry { term: "而且".into(), pinyin: "er qie".into(), weight: 200_000.0 },
            SourceEntry { term: "果然".into(), pinyin: "guo ran".into(), weight: 180_000.0 },
            SourceEntry { term: "果燃".into(), pinyin: "guo ran".into(), weight: 12_000.0 },
        ];
        let bytes = encode(&entries).unwrap();
        let lex = Lexicon::from_bytes(bytes).unwrap();
        let lm = build_mini_lm(
            &[
                ("钱", 0.01),
                ("在", 0.05),
                ("包里", 0.005),
                ("潜在", 0.02),
                ("苹果", 0.01),
                ("果然", 0.01),
                ("果燃", 0.001),
            ],
            &[
                ('把', 0.01),
                ('事', 0.01),
                ('处', 0.01),
                ('理', 0.01),
                ('好', 0.02),
                ('说', 0.01),
                ('明', 0.01),
                ('白', 0.01),
                ('钱', 0.01),
                ('在', 0.04),
                ('潜', 0.005),
                ('包', 0.01),
                ('里', 0.02),
                ('苹', 0.005),
                ('果', 0.01),
                ('然', 0.01),
                ('燃', 0.001),
            ],
            &[],
            &[(14, 15, 0.05), (14, 16, 0.85)],
            &[],
        );

        // P1 #2 / C2: `把|事|处理|好` must NOT have `ba_lexical_cancel` triggered by `巴士` or low-weight `把式` (4790 < 9500) or glued nominal `把门`
        let mut ba_cache = HashMap::new();
        assert!(
            trusted_ba_headed_two_syl_top_weight_cached(&lex, "ba shi", 9_500.0, &mut ba_cache)
                .unwrap()
                .is_none(),
            "巴士 and low-weight 把式(4790) must never trigger ba_lexical_cancel"
        );
        assert!(
            trusted_ba_headed_two_syl_top_weight_cached(&lex, "ba men", 9_500.0, &mut ba_cache)
                .unwrap()
                .is_none(),
            "glued nominal object 把门 must never trigger ba_lexical_cancel"
        );
        assert!(
            trusted_ba_headed_two_syl_top_weight_cached(&lex, "ba wo", 9_500.0, &mut ba_cache)
                .unwrap()
                .is_some(),
            "把握 (>=9500, 把-headed, non-pronoun) legitimately triggers ba_lexical_cancel"
        );
        // `把|事|说明白` does NOT earn F2b (`白` is not a disposal resultative tail)
        assert!(!has_f2b_ba_disposal_at(
            &["把", "事", "说明白"],
            &["ba", "shi", "shuo ming bai"],
            0,
        ));
        assert!(has_f2b_ba_disposal_at(
            &["把", "事", "处理", "好"],
            &["ba", "shi", "chu li", "hao"],
            0,
        ));

        // P1 #4: Non-spatial `潜在` must get 0.0 bonus and must NOT penalize `钱|在|包里`
        let mut zai_cache = HashMap::new();
        let qianzai_bonus = verb_pivot_pmi_calibration(
            &lex,
            &lm,
            &["潜在".into(), "包里".into()],
            &["qian zai".into(), "bao li".into()],
            &mut zai_cache,
        )
        .unwrap();
        assert_eq!(qianzai_bonus, 0.0, "non-spatial adjective 潜在 must receive 0.0");
        let qian_zai_bonus = verb_pivot_pmi_calibration(
            &lex,
            &lm,
            &["钱".into(), "在".into(), "包里".into()],
            &["qian".into(), "zai".into(), "bao li".into()],
            &mut zai_cache,
        )
        .unwrap();
        assert!(
            qian_zai_bonus >= 0.0,
            "钱|在|包里 must NOT be penalized by non-spatial homophone 潜在, got {qian_zai_bonus}"
        );

        // P2 #6d: `协会|儿|且` (`valid_stem_for_cross_word_erhua == false`, F3 == 0.0) must return 0.0
        let mut erhua_cache = HashMap::new();
        let mut er_comp_cache = HashMap::new();
        let erhua_b = empirical_erhua_adhesion_bonus(
            &lex,
            &["协会".into(), "儿".into(), "且".into()],
            &["xie hui".into(), "er".into(), "qie".into()],
            &mut erhua_cache,
            &mut er_comp_cache,
        )
        .unwrap();
        assert_eq!(
            erhua_b, 0.0,
            "empirical_erhua_adhesion_bonus must not apply -1.2 when F3 did not fire"
        );

        // P2 #5: `< 3`-syllable held_by_dictionary exact word must get identical char_lp with/without comma
        let raw_2 = "guoran";
        let c_gr = lex
            .compose_exact_path(&["果然".into()], &["guo ran".into()])
            .unwrap()
            .unwrap();
        let c_gr2 = lex
            .compose_exact_path(&["果燃".into()], &["guo ran".into()])
            .unwrap()
            .unwrap();
        let base_2 = CandidateResolution {
            consumed_input_bytes: raw_2.len(),
            candidates: vec![c_gr.clone(), c_gr2.clone()],
            kind: CandidateResolutionKind::Exact,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows_2 = vec![(c_gr, raw_2.len()), (c_gr2, raw_2.len())];
        let personal = HashSet::new();
        let complete_2: Vec<(usize, &Candidate)> = rows_2
            .iter()
            .enumerate()
            .map(|(i, (c, _))| (i, c))
            .collect();
        let req_plain = base_request(&lex, &lm, &personal, raw_2, &base_2, &rows_2);
        let mut req_comma = base_request(&lex, &lm, &personal, raw_2, &base_2, &rows_2);
        req_comma.context = "苹果，";
        let (r_plain, _, _) = stage1_collect_and_score(
            &req_plain,
            &complete_2,
            "",
            "",
            0.0,
            false,
            false,
            2,
            &StructuredContextSlots::default(),
        )
        .unwrap();
        let (r_comma, _, _) = stage1_collect_and_score(
            &req_comma,
            &complete_2,
            "苹果，",
            "",
            0.0,
            false,
            false,
            2,
            &StructuredContextSlots::default(),
        )
        .unwrap();
        assert!(
            (r_plain[1].char_lp - r_comma[1].char_lp).abs() < 1e-6,
            "held_by_dictionary <3-syl exact word must receive zero pre-comma char_lp bleed"
        );
    }

    #[test]
    fn s42_tail_backoff_exempts_separable_classifier_and_particle_tails() {
        // S4.2 must NOT falsely mark separable V+了+classifier|object (`道了个|歉$`) as a
        // chimera even when `ge qian` has an attested 2-char word (`搁浅`) and `'个'->'歉'`
        // has a high unattested char-bigram backoff.
        let entries = vec![
            SourceEntry { term: "道了个".into(), pinyin: "dao le ge".into(), weight: 4_000.0 },
            SourceEntry { term: "道了".into(), pinyin: "dao le".into(), weight: 2_500.0 },
            SourceEntry { term: "搁浅".into(), pinyin: "ge qian".into(), weight: 8_000.0 },
            SourceEntry { term: "道".into(), pinyin: "dao".into(), weight: 5_000.0 },
            SourceEntry { term: "了".into(), pinyin: "le".into(), weight: 9_000.0 },
            SourceEntry { term: "个".into(), pinyin: "ge".into(), weight: 8_000.0 },
            SourceEntry { term: "歉".into(), pinyin: "qian".into(), weight: 3_000.0 },
        ];
        let bytes = encode(&entries).unwrap();
        let lex = Lexicon::from_bytes(bytes).unwrap();
        let lm = build_mini_lm(
            &[("道了个", 0.002), ("道了", 0.002), ("搁浅", 0.005), ("歉", 0.001)],
            &[
                ('道', 0.004),
                ('了', 0.050),
                ('个', 0.040),
                ('歉', 0.0009),
                ('搁', 0.0005),
                ('浅', 0.0009),
            ],
            &[],
            &[(1, 2, 0.30), (2, 3, 0.65), (4, 5, 0.45)],
            &[],
        );
        let raw = "daolegeqian";
        let cand_sep = lex
            .compose_exact_path(
                &["道了个".into(), "歉".into()],
                &["dao le ge".into(), "qian".into()],
            )
            .unwrap()
            .unwrap();
        let cand_alt = lex
            .compose_exact_path(
                &["道了".into(), "搁浅".into()],
                &["dao le".into(), "ge qian".into()],
            )
            .unwrap()
            .unwrap();
        let baseline = CandidateResolution {
            consumed_input_bytes: raw.len(),
            candidates: vec![cand_sep.clone(), cand_alt.clone()],
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        };
        let rows = vec![(cand_sep, raw.len()), (cand_alt, raw.len())];
        let personal = HashSet::new();
        let req = base_request(&lex, &lm, &personal, raw, &baseline, &rows);
        let complete_rows: Vec<(usize, &Candidate)> = rows
            .iter()
            .enumerate()
            .map(|(i, (c, _))| (i, c))
            .collect();
        let (ranked, _, _) = stage1_collect_and_score(
            &req,
            &complete_rows,
            "",
            "",
            0.0,
            false,
            false,
            4,
            &StructuredContextSlots::default(),
        )
        .expect("stage1");
        let sep_rc = ranked
            .iter()
            .find(|rc| rc.candidate.term == "道了个歉")
            .expect("道了个歉");
        assert!(
            !sep_rc.chimera_penalized,
            "S4.2 must not penalize classifier-ending separable V+了+个|歉 tail"
        );
    }

    #[test]
    fn ba_disposal_span_coalescing_and_pool_score_segmentation_pairing() {
        let mut ba_cand = Candidate {
            stable_id: 101,
            term: "把事处理好".to_owned(),
            pinyin: "ba shi chu li hao".to_owned(),
            weight: 10.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 5,
            },
            terms: vec!["把".into(), "事".into(), "处理".into(), "好".into()],
            term_pinyin: vec!["ba".into(), "shi".into(), "chu li".into(), "hao".into()],
        };
        coalesce_cohesive_ba_disposal_spans(&mut ba_cand);
        assert_eq!(ba_cand.terms, vec!["把事", "处理", "好"]);
        assert_eq!(ba_cand.term_pinyin, vec!["ba shi", "chu li", "hao"]);
        assert_eq!(ba_cand.terms.concat(), ba_cand.term);
        assert_eq!(ba_cand.term_pinyin.join(" "), ba_cand.pinyin);

        // Non-disposal `把 + 事 + 还是` (`还是` is non-verbal adverbial) must NOT coalesce.
        let mut non_disposal = Candidate {
            stable_id: 102,
            term: "把事还是".to_owned(),
            pinyin: "ba shi hai shi".to_owned(),
            weight: 10.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 4,
            },
            terms: vec!["把".into(), "事".into(), "还是".into()],
            term_pinyin: vec!["ba".into(), "shi".into(), "hai shi".into()],
        };
        coalesce_cohesive_ba_disposal_spans(&mut non_disposal);
        assert_eq!(non_disposal.terms, vec!["把", "事", "还是"]);
    }

    #[test]
    fn long_input_pos0_trie_fork_guard_blocks_unshared_root_homophones_and_keeps_structural_heads()
    {
        let make_rc = |term: &str, terms: &[&str], s1: f32| RankedCandidate {
            candidate: Candidate {
                stable_id: 1,
                term: term.to_owned(),
                pinyin: "a b c d e f g".to_owned(),
                weight: s1,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 6,
                    total_syllables: 7,
                },
                terms: terms.iter().map(|s| (*s).to_owned()).collect(),
                term_pinyin: vec!["a b c d e f g".to_owned()],
            },
            source: CandidateSource::Guided,
            primary_rank: None,
            lexical_score: 20.0,
            char_lp: -25.0,
            unknown_chars: false,
            covered_syllables: 6,
            stage1_score: s1,
            struct_bonus: 0.0,
            neural_score: 0.0,
            neural_evaluated: false,
            neural_closure: None,
            neural_eos: None,
            neural_closure_bonus: 0.0,
            user_score: 0.0,
            subword_user_score: 0.0,
            final_score: s1,
            is_personal: false,
            has_whole_entry: false,
            chimera_penalized: false,
            spoken_total_bonus: 0.0,
        };
        let seen = HashSet::from(['天', '被']);
        let s1_top = 15.0_f32;

        // 1. Multi-char Pos-0 homophone (`甜甜...`, gap 4.0 <= 10.5) does not share root char '天'
        // and is not a structural head -> blocked from adding 7-8 unshared ONNX trie nodes.
        let unshared_two_char = make_rc("甜甜给我们画大饼", &["甜甜", "给", "我们", "画大饼"], 11.0);
        assert!(!allows_long_root_trie_fork(
            &unshared_two_char,
            &seen,
            s1_top,
            false
        ));

        // 2. Single-char Pos-0 homophone with large Stage-1 gap (`背公司...`, gap 8.5 > 7.0) -> blocked.
        let distant_one_char = make_rc("背公司炒鱿鱼了", &["背", "公司", "炒鱿鱼", "了"], 6.5);
        assert!(!allows_long_root_trie_fork(
            &distant_one_char,
            &seen,
            s1_top,
            false
        ));

        // 3. Shared root char (`天天...` mid-sentence fork, gap 9.5 <= 10.5) -> allowed freely.
        let shared_root = make_rc("天天给我们花大饼", &["天天", "给", "我们", "花", "大饼"], 5.5);
        assert!(allows_long_root_trie_fork(
            &shared_root,
            &seen,
            s1_top,
            false
        ));

        // 4. Genuine structural heads (`把/被` 1-char, `<V>在`, `那/哪/拿`) within gap <= 7.0 -> allowed.
        let close_ba = make_rc("把文件发给大家", &["把", "文件", "发给", "大家"], 9.5);
        assert!(allows_long_root_trie_fork(&close_ba, &seen, s1_top, false));
        let close_vzai = make_rc("放在桌子上面吧", &["放在", "桌子", "上面", "吧"], 9.0);
        assert!(allows_long_root_trie_fork(
            &close_vzai,
            &seen,
            s1_top,
            false
        ));
        let close_na = make_rc("那他一点办法没有", &["那他", "一点", "办法", "没有"], 8.5);
        assert!(allows_long_root_trie_fork(&close_na, &seen, s1_top, false));

        // 5. `rank0_chimera_penalized` unlocks Pos-0 rescue within gap <= 7.0.
        assert!(allows_long_root_trie_fork(
            &unshared_two_char,
            &seen,
            s1_top,
            true
        ));
    }

    #[test]
    fn phase2_l3_spoken_collocations_recall_vo_skip_formal_guards_and_tier2_zero_boost() {
        use crate::spoken_collocations::{
            PHRASE_FLAG_ALLOW_STAGE1_RECALL, PHRASE_FLAG_SUBSTR_SLANG_GUARD, RegisterTier,
            SeparableVoSourceRecord, SpokenCollocationsIndex, SpokenPhraseSourceRecord,
        };
        let entries = [
            ("别", "bie", 8000.0),
            ("光", "guang", 6000.0),
            ("画", "hua", 5000.0),
            ("饼", "bing", 5000.0),
            ("画饼", "hua bing", 600.0),
            ("滑冰", "hua bing", 60_000.0),
            ("这事", "zhe shi", 20_000.0),
            ("这", "zhe", 8000.0),
            ("事", "shi", 8000.0),
            ("甩", "shuai", 3000.0),
            ("锅", "guo", 3000.0),
            ("率", "shuai", 5000.0),
            ("国", "guo", 5000.0),
            ("帮", "bang", 7000.0),
            ("我", "wo", 9000.0),
            ("个", "ge", 9000.0),
            ("大", "da", 8000.0),
            ("忙", "mang", 4000.0),
            ("茫", "mang", 6000.0),
            ("操", "cao", 4000.0),
            ("蛋", "dan", 4000.0),
            ("草", "cao", 5000.0),
            ("单", "dan", 5000.0),
            ("草单", "cao dan", 8000.0),
            ("操蛋", "cao dan", 2000.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("别".into(), 0.03, 0.5),
                ("光".into(), 0.02, 0.5),
                ("画饼".into(), 0.005, 0.5),
                ("滑冰".into(), 0.04, 0.5),
                ("这事".into(), 0.04, 0.5),
                ("这".into(), 0.04, 0.5),
                ("事".into(), 0.04, 0.5),
                ("率".into(), 0.01, 0.5),
                ("国".into(), 0.01, 0.5),
                ("甩".into(), 0.005, 0.5),
                ("锅".into(), 0.005, 0.5),
                ("帮".into(), 0.03, 0.5),
                ("我".into(), 0.04, 0.5),
                ("个".into(), 0.04, 0.5),
                ("大".into(), 0.03, 0.5),
                ("忙".into(), 0.01, 0.5),
                ("茫".into(), 0.01, 0.5),
                ("草单".into(), 0.02, 0.5),
                ("操蛋".into(), 0.005, 0.5),
            ],
            chars: [
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('别', 0.03, 0.5),
                ('光', 0.02, 0.5),
                ('画', 0.02, 0.5),
                ('饼', 0.02, 0.5),
                ('滑', 0.03, 0.5),
                ('冰', 0.03, 0.5),
                ('这', 0.04, 0.5),
                ('事', 0.04, 0.5),
                ('甩', 0.02, 0.5),
                ('锅', 0.02, 0.5),
                ('率', 0.02, 0.5),
                ('国', 0.02, 0.5),
                ('帮', 0.03, 0.5),
                ('我', 0.04, 0.5),
                ('个', 0.04, 0.5),
                ('大', 0.03, 0.5),
                ('忙', 0.02, 0.5),
                ('茫', 0.02, 0.5),
                ('操', 0.01, 0.5),
                ('蛋', 0.01, 0.5),
                ('草', 0.02, 0.5),
                ('单', 0.02, 0.5),
            ]
            .to_vec(),
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let spoken = SpokenCollocationsIndex::from_synthetic_records(
            &[
                SpokenPhraseSourceRecord {
                    reading: "shuai guo".into(),
                    surface: "甩锅".into(),
                    register_tier: RegisterTier::ColloquialInformal,
                    flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                    llr_q20: 40, // +2.0 nats
                },
                SpokenPhraseSourceRecord {
                    reading: "hua bing".into(),
                    surface: "画饼".into(),
                    register_tier: RegisterTier::ColloquialInformal,
                    flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                    llr_q20: 32, // +1.6 nats
                },
                SpokenPhraseSourceRecord {
                    reading: "cao dan".into(),
                    surface: "操蛋".into(),
                    register_tier: RegisterTier::BluntEmotionalSlang,
                    flags: PHRASE_FLAG_SUBSTR_SLANG_GUARD,
                    llr_q20: 0,
                },
            ],
            &[SeparableVoSourceRecord {
                v_char: '帮',
                o_char: '忙',
                v_syl: "bang".into(),
                o_syl: "mang".into(),
                max_gap_syls: 4,
                register_tier: RegisterTier::Neutral,
                pmi_centinats: 180, // +1.8 nats
            }],
        )
        .unwrap();

        let personal = HashSet::new();
        let mut decoder = IncrementalDecoder::default();

        // 1. Missing whole word `甩锅` (`zheshishuaiguo`): Stage-1 recall + parity bonus rescues it
        // without mutating `whole_trusted`.
        let res_sg = decoder
            .resolve_with_policy(&lex, "zheshishuaiguo", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_sg: Vec<(Candidate, usize)> = res_sg
            .candidates
            .iter()
            .map(|c| (c.clone(), res_sg.consumed_input_bytes))
            .collect();
        let mut req_sg = base_request(&lex, &lm, &personal, "zheshishuaiguo", &res_sg, &rows_sg);
        req_sg.spoken_collocations = Some(&spoken);
        let out_sg = rank_and_format(req_sg).unwrap();
        assert_eq!(out_sg[0].0.term, "这事甩锅");

        // 2. Cold-start 2-syl `Exact` formal word `滑冰` (weight 60,000) is protected by
        // `held_by_dictionary` and cold-start formal halving -> never hijacked by `画饼`.
        let res_hb = decoder
            .resolve_with_policy(&lex, "huabing", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_hb: Vec<(Candidate, usize)> = res_hb
            .candidates
            .iter()
            .map(|c| (c.clone(), res_hb.consumed_input_bytes))
            .collect();
        let mut req_hb = base_request(&lex, &lm, &personal, "huabing", &res_hb, &rows_hb);
        req_hb.spoken_collocations = Some(&spoken);
        let out_hb = rank_and_format(req_hb).unwrap();
        assert_eq!(out_hb[0].0.term, "滑冰");

        // 3. Separable V...O recall & skip bonus rescues `帮我个大忙` over `帮我个大茫`.
        let res_vo = decoder
            .resolve_with_policy(&lex, "bangwogedamang", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_vo: Vec<(Candidate, usize)> = res_vo
            .candidates
            .iter()
            .map(|c| (c.clone(), res_vo.consumed_input_bytes))
            .collect();
        let mut req_vo = base_request(&lex, &lm, &personal, "bangwogedamang", &res_vo, &rows_vo);
        req_vo.spoken_collocations = Some(&spoken);
        let out_vo = rank_and_format(req_vo).unwrap();
        assert!(
            out_vo.iter().any(|(c, _)| c.term == "帮我个大忙"),
            "V...O recall must bring 帮我个大忙 into ranked candidates: {:?}",
            out_vo.iter().map(|(c, _)| &c.term).collect::<Vec<_>>()
        );

        // 4. Tier 2 (`操蛋`) receives ZERO boost over `草单` (`llr_q20 == 0`).
        let res_cd = decoder
            .resolve_with_policy(&lex, "caodan", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_cd: Vec<(Candidate, usize)> = res_cd
            .candidates
            .iter()
            .map(|c| (c.clone(), res_cd.consumed_input_bytes))
            .collect();
        let mut req_cd = base_request(&lex, &lm, &personal, "caodan", &res_cd, &rows_cd);
        req_cd.spoken_collocations = Some(&spoken);
        let out_cd = rank_and_format(req_cd).unwrap();
        assert_eq!(out_cd[0].0.term, "草单");
    }

    #[test]
    fn phase2_l3_fixes_rank0_3char_guard_multi_base_recall_vo_intact_and_low_weight_parity() {
        use crate::spoken_collocations::{
            PHRASE_FLAG_ALLOW_STAGE1_RECALL, RegisterTier, SeparableVoSourceRecord,
            SpokenCollocationsIndex, SpokenPhraseSourceRecord,
        };

        let entries = [
            // D7 guard: 3-char whole word `纳闷儿` vs 2-char colloquial `门儿`
            ("纳闷儿", "na men er", 18_000.0),
            ("哪", "na", 9_000.0),
            ("门儿", "men er", 12_000.0),
            ("了", "le", 20_000.0),
            // Multi-base recall: competing prefix families `初始` (rank0) vs `出事` (rank1) + low-weight `甩锅`
            ("初始", "chu shi", 14_000.0),
            ("出事", "chu shi", 13_500.0),
            ("就", "jiu", 18_000.0),
            ("知道", "zhi dao", 25_000.0),
            ("帅锅", "shuai guo", 6_000.0),
            ("甩锅", "shuai guo", 400.0),
            // V...O intact splice: `丢尽了` + `人`/`仁`, and `帮` + `个` + `大忙`/`大茫`
            ("丢尽了", "diu jin le", 8_000.0),
            ("丢", "diu", 4_000.0),
            ("进", "jin", 4_000.0),
            ("人", "ren", 12_000.0),
            ("仁", "ren", 14_000.0),
            ("帮", "bang", 7_000.0),
            ("个", "ge", 9_000.0),
            ("大忙", "da mang", 6_000.0),
            ("大茫", "da mang", 7_000.0),
            ("大", "da", 8_000.0),
            ("忙", "mang", 4_000.0),
            ("茫", "mang", 5_000.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("纳闷儿".into(), 0.02, 0.5),
                ("哪".into(), 0.02, 0.5),
                ("门儿".into(), 0.02, 0.5),
                ("了".into(), 0.04, 0.5),
                ("初始".into(), 0.02, 0.5),
                ("出事".into(), 0.02, 0.5),
                ("就".into(), 0.04, 0.5),
                ("知道".into(), 0.04, 0.5),
                ("帅锅".into(), 0.005, 0.5),
                ("甩锅".into(), 0.004, 0.5),
                ("丢尽了".into(), 0.02, 0.5),
                ("人".into(), 0.03, 0.5),
                ("仁".into(), 0.03, 0.5),
                ("帮".into(), 0.03, 0.5),
                ("个".into(), 0.04, 0.5),
                ("大忙".into(), 0.02, 0.5),
                ("大茫".into(), 0.02, 0.5),
            ],
            chars: [
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('纳', 0.02, 0.5),
                ('闷', 0.02, 0.5),
                ('儿', 0.03, 0.5),
                ('哪', 0.02, 0.5),
                ('门', 0.02, 0.5),
                ('了', 0.04, 0.5),
                ('初', 0.02, 0.5),
                ('始', 0.02, 0.5),
                ('出', 0.02, 0.5),
                ('事', 0.02, 0.5),
                ('就', 0.04, 0.5),
                ('知', 0.03, 0.5),
                ('道', 0.03, 0.5),
                ('帅', 0.01, 0.5),
                ('锅', 0.01, 0.5),
                ('甩', 0.01, 0.5),
                ('丢', 0.02, 0.5),
                ('尽', 0.02, 0.5),
                ('进', 0.02, 0.5),
                ('人', 0.03, 0.5),
                ('仁', 0.03, 0.5),
                ('帮', 0.03, 0.5),
                ('个', 0.04, 0.5),
                ('大', 0.03, 0.5),
                ('忙', 0.02, 0.5),
                ('茫', 0.02, 0.5),
            ]
            .to_vec(),
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let spoken = SpokenCollocationsIndex::from_synthetic_records(
            &[
                SpokenPhraseSourceRecord {
                    reading: "men er".into(),
                    surface: "门儿".into(),
                    register_tier: RegisterTier::ColloquialInformal,
                    flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                    llr_q20: 40, // +2.0 nats
                },
                SpokenPhraseSourceRecord {
                    reading: "shuai guo".into(),
                    surface: "甩锅".into(),
                    register_tier: RegisterTier::ColloquialInformal,
                    flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                    llr_q20: 40, // +2.0 nats
                },
            ],
            &[
                SeparableVoSourceRecord {
                    v_char: '丢',
                    o_char: '人',
                    v_syl: "diu".into(),
                    o_syl: "ren".into(),
                    max_gap_syls: 4,
                    register_tier: RegisterTier::Neutral,
                    pmi_centinats: 160,
                },
                SeparableVoSourceRecord {
                    v_char: '帮',
                    o_char: '忙',
                    v_syl: "bang".into(),
                    o_syl: "mang".into(),
                    max_gap_syls: 4,
                    register_tier: RegisterTier::Neutral,
                    pmi_centinats: 160,
                },
            ],
        )
        .unwrap();

        let personal = HashSet::new();
        let mut decoder = IncrementalDecoder::default();

        // 1. `rank0` 3-char whole word `纳闷儿` blocks 2-char `门儿` fragment bonus (`哪门儿了` never hijacks).
        let res_nm = decoder
            .resolve_with_policy(&lex, "namenerle", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_nm: Vec<(Candidate, usize)> = res_nm
            .candidates
            .iter()
            .map(|c| (c.clone(), res_nm.consumed_input_bytes))
            .collect();
        let mut req_nm = base_request(&lex, &lm, &personal, "namenerle", &res_nm, &rows_nm);
        req_nm.spoken_collocations = Some(&spoken);
        let complete_nm: Vec<(usize, &Candidate)> = rows_nm
            .iter()
            .enumerate()
            .map(|(i, (c, _))| (i, c))
            .collect();
        let (ranked_nm, _, _) = stage1_collect_and_score(
            &req_nm,
            &complete_nm,
            "",
            "",
            0.0,
            false,
            false,
            4,
            &Default::default(),
        )
        .unwrap();
        let na_men_er = ranked_nm.iter().find(|r| r.candidate.term == "纳闷儿了").unwrap();
        assert_eq!(na_men_er.spoken_total_bonus, 0.0);
        if let Some(na_fragment) = ranked_nm.iter().find(|r| r.candidate.term == "哪门儿了") {
            assert_eq!(
                na_fragment.spoken_total_bonus, 0.0,
                "2-char spoken fragment must not tear apart rank0 3-char whole word"
            );
        }
        let out_nm = rank_and_format(req_nm).unwrap();
        assert_eq!(out_nm[0].0.term, "纳闷儿了");

        // 2. Multi-base recall splices `甩锅` onto BOTH rank0 (`初始...`) AND rank1 (`出事...`),
        // and low-weight whole-word parity + priority_neural_terms elevate both into Stage-2 contention.
        let res_sg = decoder
            .resolve_with_policy(
                &lex,
                "chushijiuzhidaoshuaiguo",
                8,
                16,
                TolerancePolicy::disabled(),
            )
            .unwrap()
            .unwrap();
        let rows_sg: Vec<(Candidate, usize)> = res_sg
            .candidates
            .iter()
            .map(|c| (c.clone(), res_sg.consumed_input_bytes))
            .collect();
        let mut req_sg = base_request(
            &lex,
            &lm,
            &personal,
            "chushijiuzhidaoshuaiguo",
            &res_sg,
            &rows_sg,
        );
        req_sg.spoken_collocations = Some(&spoken);
        let complete_sg: Vec<(usize, &Candidate)> = rows_sg
            .iter()
            .enumerate()
            .map(|(i, (c, _))| (i, c))
            .collect();
        let (ranked_sg, _, hints_sg) = stage1_collect_and_score(
            &req_sg,
            &complete_sg,
            "",
            "",
            0.0,
            false,
            false,
            7,
            &Default::default(),
        )
        .unwrap();
        let c_chushi = ranked_sg.iter().find(|r| r.candidate.term == "初始就知道甩锅");
        let c_chushi_alt = ranked_sg.iter().find(|r| r.candidate.term == "出事就知道甩锅");
        assert!(c_chushi.is_some(), "rank0 base must splice 甩锅");
        assert!(c_chushi_alt.is_some(), "rank1 competing prefix base must also splice 甩锅");
        // Low-weight whole-word parity (`cand_w = 400 < 5_000`) adds > 1.5 nats on top of llr=2.0.
        assert!(
            c_chushi_alt.unwrap().spoken_total_bonus > 3.5,
            "expected llr + low-weight whole-word parity > 3.5, got {}",
            c_chushi_alt.unwrap().spoken_total_bonus
        );
        // With `SPOKEN_PRIORITY_NEURAL_MAX == 1` (`docs/171 §3.3.3(4)`), the top-1 spoken candidate
        // is guaranteed a Stage-2 neural slot while bounding latency overhead.
        assert_eq!(hints_sg.priority_neural_terms.len(), 1);
        assert!(hints_sg.priority_neural_terms.contains("初始就知道甩锅"));

        // 3. `splice_two_single_chars` preserves already-matched multi-char V (`丢尽了`) intact AND
        // preserves 2-char lexicon O (`大忙`) instead of shattering into 1+1 single chars.
        let mut wcache = HashMap::new();
        let base_diu = lex
            .compose_selectable_path_with_min_syls(
                &["丢尽了".into(), "仁".into()],
                &["diu jin le".into(), "ren".into()],
                4,
                1.0,
            )
            .unwrap()
            .unwrap();
        let (terms_diu, _) =
            splice_two_single_chars(&lex, &base_diu, 0, '丢', 3, '人', &mut wcache)
                .unwrap()
                .unwrap();
        assert_eq!(terms_diu, vec!["丢尽了".to_string(), "人".to_string()]);

        let base_bang = lex
            .compose_selectable_path_with_min_syls(
                &["帮".into(), "个".into(), "大茫".into()],
                &["bang".into(), "ge".into(), "da mang".into()],
                4,
                1.0,
            )
            .unwrap()
            .unwrap();
        let (terms_bang, _) =
            splice_two_single_chars(&lex, &base_bang, 0, '帮', 3, '忙', &mut wcache)
                .unwrap()
                .unwrap();
        assert_eq!(
            terms_bang,
            vec!["帮".to_string(), "个".to_string(), "大忙".to_string()]
        );
    }

    #[test]
    fn phase2_l3_round3_vo_subword_preserve_orphan_char_repair_and_frag_long_calibration() {
        use crate::spoken_collocations::{
            PHRASE_FLAG_ALLOW_STAGE1_RECALL, RegisterTier, SeparableVoSourceRecord,
            SpokenCollocationsIndex, SpokenPhraseSourceRecord,
        };

        let entries = [
            // 3-4 char V subword preservation: `叫什么 -> 较|什么`, `请不下来 -> 请|不下来`
            ("叫什么", "jiao shen me", 15_000.0),
            ("什么", "shen me", 40_000.0),
            ("较", "jiao", 3_000.0),
            ("真", "zhen", 12_000.0),
            ("请不下来", "qing bu xia lai", 10_000.0),
            ("不下来", "bu xia lai", 8_000.0),
            ("请", "qing", 9_000.0),
            ("家", "jia", 20_000.0),
            ("假", "jia", 8_000.0),
            // Cross-boundary orphan ghost-char repair: `别在折磨及 -> 别在这磨叽`
            ("别", "bie", 12_000.0),
            ("在", "zai", 35_000.0),
            ("折磨", "zhe mo", 16_000.0),
            ("折", "zhe", 4_000.0),
            ("这", "zhe", 45_000.0),
            ("着", "zhe", 30_000.0),
            ("及", "ji", 14_000.0),
            ("磨叽", "mo ji", 900.0),
            // 3-char fragmented rank0 low-collision idiom calibration: `整天在那模样攻` (rank0) vs `整天在那磨洋工`
            ("整天", "zheng tian", 12_000.0),
            ("那", "na", 30_000.0),
            ("模样", "mo yang", 900_000.0),
            ("攻", "gong", 900_000.0),
            ("磨洋工", "mo yang gong", 100.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("别".into(), 0.03, 0.5),
                ("在".into(), 0.04, 0.5),
                ("折磨".into(), 0.02, 0.5),
                ("这".into(), 0.04, 0.5),
                ("着".into(), 0.03, 0.5),
                ("及".into(), 0.01, 0.5),
                ("磨叽".into(), 0.01, 0.5),
                ("整天".into(), 0.02, 0.5),
                ("那".into(), 0.03, 0.5),
                ("模样".into(), 0.02, 0.5),
                ("攻".into(), 0.01, 0.5),
                ("磨洋工".into(), 0.01, 0.5),
            ],
            chars: [
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('别', 0.03, 0.5),
                ('在', 0.04, 0.5),
                ('折', 0.02, 0.5),
                ('磨', 0.02, 0.5),
                ('这', 0.04, 0.5),
                ('着', 0.03, 0.5),
                ('及', 0.01, 0.5),
                ('叽', 0.01, 0.5),
                ('整', 0.02, 0.5),
                ('天', 0.03, 0.5),
                ('那', 0.03, 0.5),
                ('模', 0.02, 0.5),
                ('样', 0.02, 0.5),
                ('攻', 0.01, 0.5),
                ('洋', 0.02, 0.5),
                ('工', 0.03, 0.5),
            ]
            .to_vec(),
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let spoken = SpokenCollocationsIndex::from_synthetic_records(
            &[
                SpokenPhraseSourceRecord {
                    reading: "mo ji".into(),
                    surface: "磨叽".into(),
                    register_tier: RegisterTier::ColloquialInformal,
                    flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                    llr_q20: 40, // +2.0
                },
                SpokenPhraseSourceRecord {
                    reading: "mo yang gong".into(),
                    surface: "磨洋工".into(),
                    register_tier: RegisterTier::ColloquialInformal,
                    flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                    llr_q20: 40, // +2.0 -> frag_long_safe scales to 4.4 + low-weight parity
                },
            ],
            &[
                SeparableVoSourceRecord {
                    v_char: '较',
                    o_char: '真',
                    v_syl: "jiao".into(),
                    o_syl: "zhen".into(),
                    max_gap_syls: 4,
                    register_tier: RegisterTier::Neutral,
                    pmi_centinats: 160,
                },
                SeparableVoSourceRecord {
                    v_char: '请',
                    o_char: '假',
                    v_syl: "qing".into(),
                    o_syl: "jia".into(),
                    max_gap_syls: 4,
                    register_tier: RegisterTier::Neutral,
                    pmi_centinats: 160,
                },
            ],
        )
        .unwrap();

        // 1. 3-char word `叫什么` changing only `k=0` (`叫 -> 较`) preserves `"什么"` as a whole word.
        let mut wcache = HashMap::new();
        let base_jsm = lex
            .compose_selectable_path_with_min_syls(
                &["叫什么".into(), "真".into()],
                &["jiao shen me".into(), "zhen".into()],
                4,
                1.0,
            )
            .unwrap()
            .unwrap();
        let (terms_jsm, _) =
            splice_two_single_chars(&lex, &base_jsm, 0, '较', 3, '真', &mut wcache)
                .unwrap()
                .unwrap();
        assert_eq!(
            terms_jsm,
            vec!["较".to_string(), "什么".to_string(), "真".to_string()]
        );

        // 2. 4-char word `请不下来` with matching `请` stays intact while `家 -> 假` changes.
        let base_qbxl = lex
            .compose_selectable_path_with_min_syls(
                &["请不下来".into(), "家".into()],
                &["qing bu xia lai".into(), "jia".into()],
                5,
                1.0,
            )
            .unwrap()
            .unwrap();
        let (terms_qbxl, _) =
            splice_two_single_chars(&lex, &base_qbxl, 0, '请', 4, '假', &mut wcache)
                .unwrap()
                .unwrap();
        assert_eq!(
            terms_qbxl,
            vec!["请不下来".to_string(), "假".to_string()]
        );

        // 3. Cross-boundary orphan repair: splicing `磨叽` onto `["别","在","折磨","及"]` tears
        // `"折磨"` at `start=3` and repairs orphan `'折'` -> `'这'`, recalling `"别在这磨叽"`.
        let base_zhemo = lex
            .compose_selectable_path_with_min_syls(
                &["别".into(), "在".into(), "折磨".into(), "及".into()],
                &["bie".into(), "zai".into(), "zhe mo".into(), "ji".into()],
                5,
                1.0,
            )
            .unwrap()
            .unwrap();
        let mut sc_cache = HashMap::new();
        let spliced = try_compose_spliced_span_candidates(
            &lex,
            &base_zhemo,
            3,
            5,
            &["磨叽".into()],
            &["mo ji".into()],
            5,
            &mut sc_cache,
        )
        .unwrap();
        assert!(
            spliced.iter().any(|c| c.term == "别在这磨叽"),
            "cross-boundary orphan repair must recall 别在这磨叽: {:?}",
            spliced.iter().map(|c| &c.term).collect::<Vec<_>>()
        );

        // 4. 3-char fragmented rank0 low-collision idiom (`磨洋工` vs `模样+攻`) earns calibrated
        // LLR (4.4) + low-weight whole-word parity (> 2.6) -> spoken_total_bonus > 6.5!
        let personal = HashSet::new();
        let mut decoder = IncrementalDecoder::default();
        let res_myg = decoder
            .resolve_with_policy(
                &lex,
                "zhengtianzainamoyanggong",
                8,
                16,
                TolerancePolicy::disabled(),
            )
            .unwrap()
            .unwrap();
        let rows_myg: Vec<(Candidate, usize)> = res_myg
            .candidates
            .iter()
            .map(|c| (c.clone(), res_myg.consumed_input_bytes))
            .collect();
        assert_eq!(
            rows_myg[0].0.term, "整天在那模样攻",
            "baseline rank0 must be fragmented 模样+攻"
        );
        let mut req_myg = base_request(
            &lex,
            &lm,
            &personal,
            "zhengtianzainamoyanggong",
            &res_myg,
            &rows_myg,
        );
        req_myg.spoken_collocations = Some(&spoken);
        let complete_myg: Vec<(usize, &Candidate)> = rows_myg
            .iter()
            .enumerate()
            .map(|(i, (c, _))| (i, c))
            .collect();
        let (ranked_myg, _, _) = stage1_collect_and_score(
            &req_myg,
            &complete_myg,
            "",
            "",
            0.0,
            false,
            false,
            7,
            &Default::default(),
        )
        .unwrap();
        let cand_myg = ranked_myg
            .iter()
            .find(|r| r.candidate.term == "整天在那磨洋工")
            .expect("磨洋工 must be recalled and scored");
        assert!(
            cand_myg.spoken_total_bonus > 6.5,
            "3-char fragmented rank0 low-collision idiom should earn > 6.5, got {}",
            cand_myg.spoken_total_bonus
        );
    }

    #[test]
    fn phase2_l3_round4_no_self_throttling_and_vo_swallowed_anchor_split_parity() {
        use crate::spoken_collocations::{
            PHRASE_FLAG_ALLOW_STAGE1_RECALL, RegisterTier, SeparableVoSourceRecord,
            SpokenCollocationsIndex, SpokenPhraseSourceRecord,
        };

        let entries = [
            // Self-throttling regression guard: `磨洋工` IS the sole top entry for `mo yang gong`
            // with weight 18_000 (>= 15_000), yet rank0 is fragmented `模样+攻`!
            ("整天", "zheng tian", 12_000.0),
            ("在", "zai", 35_000.0),
            ("那", "na", 30_000.0),
            ("模样", "mo yang", 9_000_000.0),
            ("攻", "gong", 9_000_000.0),
            ("磨洋工", "mo yang gong", 18_000.0),
            // External formal homophone guard: `滑冰` (60_000) vs `画饼` (600) MUST still throttle!
            ("滑冰", "hua bing", 60_000.0),
            ("画饼", "hua bing", 600.0),
            ("别", "bie", 12_000.0),
            ("光", "guang", 9_000.0),
            // V...O swallowed-anchor split parity: rank0 `["叫什么", "真"]` swallows V at pos 0.
            ("叫什么", "jiao shen me", 60_000.0),
            ("什么", "shen me", 40_000.0),
            ("较", "jiao", 3_000.0),
            ("真", "zhen", 20_000.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("整天".into(), 0.02, 0.5),
                ("在".into(), 0.04, 0.5),
                ("那".into(), 0.03, 0.5),
                ("模样".into(), 0.02, 0.5),
                ("攻".into(), 0.01, 0.5),
                ("磨洋工".into(), 0.01, 0.5),
                ("别".into(), 0.03, 0.5),
                ("光".into(), 0.02, 0.5),
                ("滑冰".into(), 0.04, 0.5),
                ("画饼".into(), 0.005, 0.5),
                ("叫什么".into(), 0.02, 0.5),
                ("什么".into(), 0.04, 0.5),
                ("较".into(), 0.01, 0.5),
                ("真".into(), 0.03, 0.5),
            ],
            chars: [
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('整', 0.02, 0.5),
                ('天', 0.03, 0.5),
                ('在', 0.04, 0.5),
                ('那', 0.03, 0.5),
                ('模', 0.02, 0.5),
                ('样', 0.02, 0.5),
                ('攻', 0.01, 0.5),
                ('磨', 0.02, 0.5),
                ('洋', 0.02, 0.5),
                ('工', 0.03, 0.5),
                ('别', 0.03, 0.5),
                ('光', 0.02, 0.5),
                ('滑', 0.03, 0.5),
                ('冰', 0.03, 0.5),
                ('画', 0.02, 0.5),
                ('饼', 0.02, 0.5),
                ('叫', 0.03, 0.5),
                ('什', 0.04, 0.5),
                ('么', 0.04, 0.5),
                ('较', 0.01, 0.5),
                ('真', 0.03, 0.5),
            ]
            .to_vec(),
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let spoken = SpokenCollocationsIndex::from_synthetic_records(
            &[
                SpokenPhraseSourceRecord {
                    reading: "mo yang gong".into(),
                    surface: "磨洋工".into(),
                    register_tier: RegisterTier::ColloquialInformal,
                    flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                    llr_q20: 40, // +2.0 -> frag_long_safe -> 5.5 + self low-w parity (35000/18000)
                },
                SpokenPhraseSourceRecord {
                    reading: "hua bing".into(),
                    surface: "画饼".into(),
                    register_tier: RegisterTier::ColloquialInformal,
                    flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                    llr_q20: 40, // +2.0 -> external 滑冰 60_000 throttles cold-start to <= 1.1
                },
            ],
            &[SeparableVoSourceRecord {
                v_char: '较',
                o_char: '真',
                v_syl: "jiao".into(),
                o_syl: "zhen".into(),
                max_gap_syls: 4,
                register_tier: RegisterTier::Neutral,
                pmi_centinats: 160, // 1.60 * 1.95 = 3.12 + 2.2 swallowed parity = 5.32
            }],
        )
        .unwrap();

        let personal = HashSet::new();
        let mut decoder = IncrementalDecoder::default();

        // 1. Self top-entry `磨洋工` (18_000 >= 15_000) is NOT self-throttled: `competing_formal_w == 0`
        // so `frag_long_safe` fires and yields > 5.9 nats!
        let res_myg = decoder
            .resolve_with_policy(
                &lex,
                "zhengtianzainamoyanggong",
                8,
                16,
                TolerancePolicy::disabled(),
            )
            .unwrap()
            .unwrap();
        let rows_myg: Vec<(Candidate, usize)> = res_myg
            .candidates
            .iter()
            .map(|c| (c.clone(), res_myg.consumed_input_bytes))
            .collect();
        assert_eq!(rows_myg[0].0.term, "整天在那模样攻");
        let mut req_myg = base_request(
            &lex,
            &lm,
            &personal,
            "zhengtianzainamoyanggong",
            &res_myg,
            &rows_myg,
        );
        req_myg.spoken_collocations = Some(&spoken);
        let complete_myg: Vec<(usize, &Candidate)> = rows_myg
            .iter()
            .enumerate()
            .map(|(i, (c, _))| (i, c))
            .collect();
        let (ranked_myg, _, _) = stage1_collect_and_score(
            &req_myg,
            &complete_myg,
            "",
            "",
            0.0,
            false,
            false,
            7,
            &Default::default(),
        )
        .unwrap();
        let cand_myg = ranked_myg
            .iter()
            .find(|r| r.candidate.term == "整天在那磨洋工")
            .expect("磨洋工 recalled");
        assert!(
            cand_myg.spoken_total_bonus > 5.9,
            "self top entry must not self-throttle; expected > 5.9, got {}",
            cand_myg.spoken_total_bonus
        );

        // 2. External high-weight formal homophone (`滑冰 60_000`) STILL throttles cold-start `画饼`
        // to `<= 1.1` (0 parity).
        let res_hb = decoder
            .resolve_with_policy(&lex, "bieguanghuabing", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_hb: Vec<(Candidate, usize)> = res_hb
            .candidates
            .iter()
            .map(|c| (c.clone(), res_hb.consumed_input_bytes))
            .collect();
        let mut req_hb = base_request(&lex, &lm, &personal, "bieguanghuabing", &res_hb, &rows_hb);
        req_hb.spoken_collocations = Some(&spoken);
        let complete_hb: Vec<(usize, &Candidate)> = rows_hb
            .iter()
            .enumerate()
            .map(|(i, (c, _))| (i, c))
            .collect();
        let (ranked_hb, _, _) = stage1_collect_and_score(
            &req_hb,
            &complete_hb,
            "",
            "",
            0.0,
            false,
            false,
            4,
            &Default::default(),
        )
        .unwrap();
        let cand_hb = ranked_hb
            .iter()
            .find(|r| r.candidate.term == "别光画饼")
            .expect("别光画饼 recalled");
        assert!(
            cand_hb.spoken_total_bonus <= 1.101,
            "external formal homophone 60_000 must still halve cold-start 2-char phrase to <= 1.1, got {}",
            cand_hb.spoken_total_bonus
        );

        // 3. Separable V...O swallowed-anchor split parity: `rank0 = ["叫什么", "真"]` swallows pos 0,
        // so `["较", "什么", "真"]` receives `vo_skip_bonus (3.12) + swallowed_parity (2.20) = 5.32`!
        let res_jsm = decoder
            .resolve_with_policy(&lex, "jiaoshenmezhen", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_jsm: Vec<(Candidate, usize)> = res_jsm
            .candidates
            .iter()
            .map(|c| (c.clone(), res_jsm.consumed_input_bytes))
            .collect();
        assert_eq!(rows_jsm[0].0.term, "叫什么真");
        let mut req_jsm = base_request(&lex, &lm, &personal, "jiaoshenmezhen", &res_jsm, &rows_jsm);
        req_jsm.spoken_collocations = Some(&spoken);
        let complete_jsm: Vec<(usize, &Candidate)> = rows_jsm
            .iter()
            .enumerate()
            .map(|(i, (c, _))| (i, c))
            .collect();
        let (ranked_jsm, _, _) = stage1_collect_and_score(
            &req_jsm,
            &complete_jsm,
            "",
            "",
            0.0,
            false,
            false,
            4,
            &Default::default(),
        )
        .unwrap();
        let cand_jsm = ranked_jsm
            .iter()
            .find(|r| r.candidate.term == "较什么真")
            .expect("较什么真 recalled");
        assert!(
            cand_jsm.spoken_total_bonus > 5.0,
            "swallowed V anchor split parity + explicit V...O bonus should exceed 5.0, got {}",
            cand_jsm.spoken_total_bonus
        );
    }

    #[test]
    fn phase2_l3_round5_diujinleren_same_anchor_guard_and_shared_prefix_no_extra_chimera() {
        use crate::spoken_collocations::{
            PHRASE_FLAG_ALLOW_STAGE1_RECALL, RegisterTier, SeparableVoSourceRecord,
            SpokenCollocationsIndex, SpokenPhraseSourceRecord,
        };

        let entries = [
            // `丢尽了人` (`rank0`) vs `丢进了人`: same V char `'丢'` MUST NOT get swallowed parity!
            ("丢尽了", "diu jin le", 25_000.0),
            ("丢", "diu", 4_000.0),
            ("进", "jin", 4_000.0),
            ("了", "le", 20_000.0),
            ("人", "ren", 20_000.0),
            // Shared prefix chimera (`在+那` repelling singletons with 2-syl `在哪` competing):
            // `整天在那模样攻` (`rank0`) carries chimera_penalty > 0; `整天在那磨洋工` inherits
            // `rank0`'s exact chimera_penalty (`no_extra_chimera == true`).
            ("整天", "zheng tian", 12_000.0),
            ("在哪", "zai na", 500.0),
            ("在", "zai", 350_000.0),
            ("那", "na", 300_000.0),
            ("模样", "mo yang", 9_000_000.0),
            ("攻", "gong", 9_000_000.0),
            ("磨洋工", "mo yang gong", 18_000.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("丢尽了".into(), 0.02, 0.5),
                ("丢".into(), 0.01, 0.5),
                ("进".into(), 0.01, 0.5),
                ("了".into(), 0.04, 0.5),
                ("人".into(), 0.03, 0.5),
                ("整天".into(), 0.02, 0.5),
                ("在哪".into(), 0.02, 0.5),
                ("在".into(), 0.04, 0.5),
                ("那".into(), 0.03, 0.5),
                ("模样".into(), 0.02, 0.5),
                ("攻".into(), 0.01, 0.5),
                ("磨洋工".into(), 0.01, 0.5),
            ],
            chars: [
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('丢', 0.02, 0.5),
                ('尽', 0.02, 0.5),
                ('进', 0.02, 0.5),
                ('了', 0.04, 0.5),
                ('人', 0.03, 0.5),
                ('整', 0.02, 0.5),
                ('天', 0.03, 0.5),
                ('在', 0.04, 0.5),
                ('哪', 0.02, 0.5),
                ('那', 0.03, 0.5),
                ('模', 0.02, 0.5),
                ('样', 0.02, 0.5),
                ('攻', 0.01, 0.5),
                ('磨', 0.02, 0.5),
                ('洋', 0.02, 0.5),
                ('工', 0.03, 0.5),
            ]
            .to_vec(),
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let spoken = SpokenCollocationsIndex::from_synthetic_records(
            &[SpokenPhraseSourceRecord {
                reading: "mo yang gong".into(),
                surface: "磨洋工".into(),
                register_tier: RegisterTier::ColloquialInformal,
                flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                llr_q20: 40,
            }],
            &[SeparableVoSourceRecord {
                v_char: '丢',
                o_char: '人',
                v_syl: "diu".into(),
                o_syl: "ren".into(),
                max_gap_syls: 4,
                register_tier: RegisterTier::Neutral,
                pmi_centinats: 150, // 1.50 * 1.95 = 2.925
            }],
        )
        .unwrap();

        let personal = HashSet::new();
        let mut decoder = IncrementalDecoder::default();

        // 1. `丢尽了人` vs `丢进了人`: because `rank0` already has `'丢'` at pos 0, `丢进了人`
        // must NOT receive swallowed-anchor split parity (+2.2); both receive equal 2.925!
        let res_diu = decoder
            .resolve_with_policy(&lex, "diujinleren", 8, 16, TolerancePolicy::disabled())
            .unwrap()
            .unwrap();
        let rows_diu: Vec<(Candidate, usize)> = res_diu
            .candidates
            .iter()
            .map(|c| (c.clone(), res_diu.consumed_input_bytes))
            .collect();
        assert_eq!(rows_diu[0].0.term, "丢尽了人");
        let mut req_diu = base_request(&lex, &lm, &personal, "diujinleren", &res_diu, &rows_diu);
        req_diu.spoken_collocations = Some(&spoken);
        let complete_diu: Vec<(usize, &Candidate)> = rows_diu
            .iter()
            .enumerate()
            .map(|(i, (c, _))| (i, c))
            .collect();
        let (ranked_diu, _, _) = stage1_collect_and_score(
            &req_diu,
            &complete_diu,
            "",
            "",
            0.0,
            false,
            false,
            4,
            &Default::default(),
        )
        .unwrap();
        let r_jin = ranked_diu
            .iter()
            .find(|r| r.candidate.term == "丢尽了人")
            .unwrap();
        let r_into = ranked_diu
            .iter()
            .find(|r| r.candidate.term == "丢进了人")
            .unwrap();
        assert!(
            (r_jin.spoken_total_bonus - r_into.spoken_total_bonus).abs() < 1e-4,
            "same-char anchor must earn identical V...O bonus (no false +2.2): 丢尽了人={} vs 丢进了人={}",
            r_jin.spoken_total_bonus,
            r_into.spoken_total_bonus
        );
        let out_diu = rank_and_format(req_diu).unwrap();
        assert_eq!(out_diu[0].0.term, "丢尽了人");

        // 2. Shared-prefix `no_extra_chimera`: `rank0 = ["整天", "在", "那", "模样", "攻"]` and
        // `["整天", "在哪", "模样", "攻"]` (putting pos 2 into `two_syl_word_starts`, so `在+那`
        // incurs `repelling_singleton_pair_deficit > 0` on BOTH `rank0` and `整天在那磨洋工`).
        let c_r0 = lex
            .compose_selectable_path_with_min_syls(
                &[
                    "整天".into(),
                    "在".into(),
                    "那".into(),
                    "模样".into(),
                    "攻".into(),
                ],
                &[
                    "zheng tian".into(),
                    "zai".into(),
                    "na".into(),
                    "mo yang".into(),
                    "gong".into(),
                ],
                7,
                1.0,
            )
            .unwrap()
            .unwrap();
        let c_r1 = lex
            .compose_selectable_path_with_min_syls(
                &["整天".into(), "在哪".into(), "模样".into(), "攻".into()],
                &[
                    "zheng tian".into(),
                    "zai na".into(),
                    "mo yang".into(),
                    "gong".into(),
                ],
                7,
                1.0,
            )
            .unwrap()
            .unwrap();
        let res_myg = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "zhengtianzainamoyanggong".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_r0.clone(), c_r1.clone()],
        };
        let rows_myg = vec![
            (c_r0, "zhengtianzainamoyanggong".len()),
            (c_r1, "zhengtianzainamoyanggong".len()),
        ];
        let mut req_myg = base_request(
            &lex,
            &lm,
            &personal,
            "zhengtianzainamoyanggong",
            &res_myg,
            &rows_myg,
        );
        req_myg.spoken_collocations = Some(&spoken);
        let complete_myg: Vec<(usize, &Candidate)> = rows_myg
            .iter()
            .enumerate()
            .map(|(i, (c, _))| (i, c))
            .collect();
        let (ranked_myg, _, _) = stage1_collect_and_score(
            &req_myg,
            &complete_myg,
            "",
            "",
            0.0,
            false,
            false,
            7,
            &Default::default(),
        )
        .unwrap();
        assert!(
            ranked_myg[0].chimera_penalized,
            "rank0 must carry shared-prefix chimera penalty for this test"
        );
        let r_myg = ranked_myg
            .iter()
            .find(|r| r.candidate.term == "整天在那磨洋工")
            .expect("磨洋工 recalled");
        assert!(r_myg.chimera_penalized);
        assert!(
            r_myg.spoken_total_bonus > 5.9,
            "shared-prefix chimera must still unlock frag_long_safe (>5.9), got {}",
            r_myg.spoken_total_bonus
        );
    }

    #[test]
    fn phase2_l3_round7_symmetric_frag_long_safe_preserves_sibling_tie_and_protects_rank0_idiom() {
        use crate::spoken_collocations::{
            PHRASE_FLAG_ALLOW_STAGE1_RECALL, RegisterTier, SpokenCollocationsIndex,
            SpokenPhraseSourceRecord,
        };
        let entries = [
            ("算了吧", "suan le ba", 8_000.0),
            ("她", "ta", 30_000.0),
            ("他", "ta", 30_000.0),
            ("刚", "gang", 20_000.0),
            ("下班", "xia ban", 25_000.0),
            ("整天", "zheng tian", 18_000.0),
            ("在", "zai", 40_000.0),
            ("那", "na", 35_000.0),
            ("磨洋工", "mo yang gong", 8_000.0),
            ("墨阳宫", "mo yang gong", 10_000.0),
            ("模样", "mo yang", 12_000.0),
            ("攻", "gong", 6_000.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("算了吧".into(), 0.01, 0.5),
                ("她".into(), 0.03, 0.5),
                ("他".into(), 0.03, 0.5),
                ("刚".into(), 0.02, 0.5),
                ("下班".into(), 0.02, 0.5),
                ("整天".into(), 0.02, 0.5),
                ("在".into(), 0.04, 0.5),
                ("那".into(), 0.03, 0.5),
                ("磨洋工".into(), 0.01, 0.5),
                ("模样".into(), 0.02, 0.5),
                ("攻".into(), 0.01, 0.5),
            ],
            chars: [
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('算', 0.02, 0.5),
                ('了', 0.04, 0.5),
                ('吧', 0.03, 0.5),
                ('她', 0.03, 0.5),
                ('他', 0.03, 0.5),
                ('刚', 0.02, 0.5),
                ('下', 0.03, 0.5),
                ('班', 0.02, 0.5),
                ('整', 0.02, 0.5),
                ('天', 0.03, 0.5),
                ('在', 0.04, 0.5),
                ('那', 0.03, 0.5),
                ('磨', 0.02, 0.5),
                ('洋', 0.02, 0.5),
                ('工', 0.03, 0.5),
                ('模', 0.02, 0.5),
                ('样', 0.02, 0.5),
                ('攻', 0.01, 0.5),
            ]
            .to_vec(),
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let spoken = SpokenCollocationsIndex::from_synthetic_records(
            &[
                SpokenPhraseSourceRecord {
                    reading: "suan le ba".into(),
                    surface: "算了吧".into(),
                    register_tier: RegisterTier::ColloquialInformal,
                    flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                    llr_q20: 40,
                },
                SpokenPhraseSourceRecord {
                    reading: "mo yang gong".into(),
                    surface: "磨洋工".into(),
                    register_tier: RegisterTier::ColloquialInformal,
                    flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                    llr_q20: 40,
                },
            ],
            &[],
        )
        .unwrap();
        let personal = HashSet::new();

        // 1. Sibling symmetry (`FG_059` guard): when both `rank0` (`算了吧她刚下班`) and a sibling
        // (`算了吧他刚下班`) share the exact same 3-char CNIMESC1 span `算了吧`, their spoken bonuses
        // MUST be bit-for-bit identical (zero artificial bias against Stage-2 neural selection).
        let s_r0 = lex
            .compose_selectable_path_with_min_syls(
                &["算了吧".into(), "她".into(), "刚".into(), "下班".into()],
                &[
                    "suan le ba".into(),
                    "ta".into(),
                    "gang".into(),
                    "xia ban".into(),
                ],
                7,
                1.0,
            )
            .unwrap()
            .unwrap();
        let s_sib = lex
            .compose_selectable_path_with_min_syls(
                &["算了吧".into(), "他".into(), "刚".into(), "下班".into()],
                &[
                    "suan le ba".into(),
                    "ta".into(),
                    "gang".into(),
                    "xia ban".into(),
                ],
                7,
                1.0,
            )
            .unwrap()
            .unwrap();
        let res_slb = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "suanlebatagangxiaban".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![s_r0.clone(), s_sib.clone()],
        };
        let rows_slb = vec![
            (s_r0, "suanlebatagangxiaban".len()),
            (s_sib, "suanlebatagangxiaban".len()),
        ];
        let mut req_slb = base_request(
            &lex,
            &lm,
            &personal,
            "suanlebatagangxiaban",
            &res_slb,
            &rows_slb,
        );
        req_slb.spoken_collocations = Some(&spoken);
        let complete_slb: Vec<(usize, &Candidate)> = rows_slb
            .iter()
            .enumerate()
            .map(|(i, (c, _))| (i, c))
            .collect();
        let (ranked_slb, _, _) = stage1_collect_and_score(
            &req_slb,
            &complete_slb,
            "",
            "",
            0.0,
            false,
            false,
            7,
            &Default::default(),
        )
        .unwrap();
        let r_slb0 = ranked_slb
            .iter()
            .find(|r| r.candidate.term == "算了吧她刚下班")
            .unwrap();
        let r_slb1 = ranked_slb
            .iter()
            .find(|r| r.candidate.term == "算了吧他刚下班")
            .unwrap();
        assert!(
            r_slb0.spoken_total_bonus > 6.5
                && (r_slb0.spoken_total_bonus - r_slb1.spoken_total_bonus).abs() < 1e-6,
            "shared 3-char CNIMESC1 span must score symmetrically on rank0 ({}) and sibling ({})",
            r_slb0.spoken_total_bonus,
            r_slb1.spoken_total_bonus
        );

        // 2. `rank0` 3-char idiom protection (`D3a`): `整天在那磨洋工` unlocks symmetric frag_long_safe
        // (>6.5) while fragmented `整天在那模样攻` receives 0.0!
        let c_r0 = lex
            .compose_selectable_path_with_min_syls(
                &["整天".into(), "在".into(), "那".into(), "磨洋工".into()],
                &[
                    "zheng tian".into(),
                    "zai".into(),
                    "na".into(),
                    "mo yang gong".into(),
                ],
                7,
                1.0,
            )
            .unwrap()
            .unwrap();
        let c_frag = lex
            .compose_selectable_path_with_min_syls(
                &[
                    "整天".into(),
                    "在".into(),
                    "那".into(),
                    "模样".into(),
                    "攻".into(),
                ],
                &[
                    "zheng tian".into(),
                    "zai".into(),
                    "na".into(),
                    "mo yang".into(),
                    "gong".into(),
                ],
                7,
                1.0,
            )
            .unwrap()
            .unwrap();
        let res = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "zhengtianzainamoyanggong".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_r0.clone(), c_frag.clone()],
        };
        let rows = vec![
            (c_r0, "zhengtianzainamoyanggong".len()),
            (c_frag, "zhengtianzainamoyanggong".len()),
        ];
        let mut req = base_request(
            &lex,
            &lm,
            &personal,
            "zhengtianzainamoyanggong",
            &res,
            &rows,
        );
        req.spoken_collocations = Some(&spoken);
        let complete: Vec<(usize, &Candidate)> = rows
            .iter()
            .enumerate()
            .map(|(i, (c, _))| (i, c))
            .collect();
        let (ranked, _, _) = stage1_collect_and_score(
            &req,
            &complete,
            "",
            "",
            0.0,
            false,
            false,
            7,
            &Default::default(),
        )
        .unwrap();
        let r0 = ranked
            .iter()
            .find(|r| r.candidate.term == "整天在那磨洋工")
            .unwrap();
        let r_frag = ranked
            .iter()
            .find(|r| r.candidate.term == "整天在那模样攻")
            .unwrap();
        assert_eq!(r0.primary_rank, Some(0));
        assert!(
            r0.spoken_total_bonus > 6.5,
            "rank0 containing >=3-char CNIMESC1 idiom with competing_formal_w < 15_000 must unlock frag_long_safe (>6.5), got {}",
            r0.spoken_total_bonus
        );
        assert_eq!(r_frag.spoken_total_bonus, 0.0);
        let out = rank_and_format(req).unwrap();
        assert_eq!(out[0].0.term, "整天在那磨洋工");

        // 3. Non-fragmented `rank0` with DIFFERENT 3-char surface (`墨阳宫` != `磨洋工`):
        // challenger `磨洋工` must NOT unlock `frag_long_safe` (stays at `llr * 1.45 = 2.90 <= 3.2`).
        let c_diff_r0 = lex
            .compose_selectable_path_with_min_syls(
                &["整天".into(), "在".into(), "那".into(), "墨阳宫".into()],
                &[
                    "zheng tian".into(),
                    "zai".into(),
                    "na".into(),
                    "mo yang gong".into(),
                ],
                7,
                1.0,
            )
            .unwrap()
            .unwrap();
        let c_diff_alt = lex
            .compose_selectable_path_with_min_syls(
                &["整天".into(), "在".into(), "那".into(), "磨洋工".into()],
                &[
                    "zheng tian".into(),
                    "zai".into(),
                    "na".into(),
                    "mo yang gong".into(),
                ],
                7,
                1.0,
            )
            .unwrap()
            .unwrap();
        let res_diff = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "zhengtianzainamoyanggong".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_diff_r0.clone(), c_diff_alt.clone()],
        };
        let rows_diff = vec![
            (c_diff_r0, "zhengtianzainamoyanggong".len()),
            (c_diff_alt, "zhengtianzainamoyanggong".len()),
        ];
        let mut req_diff = base_request(
            &lex,
            &lm,
            &personal,
            "zhengtianzainamoyanggong",
            &res_diff,
            &rows_diff,
        );
        req_diff.spoken_collocations = Some(&spoken);
        let complete_diff = vec![(0, &rows_diff[0].0), (1, &rows_diff[1].0)];
        let (ranked_diff, _, _) = stage1_collect_and_score(
            &req_diff,
            &complete_diff,
            "",
            "",
            0.0,
            false,
            false,
            7,
            &Default::default(),
        )
        .unwrap();
        let r_diff_alt = ranked_diff
            .iter()
            .find(|r| r.candidate.term == "整天在那磨洋工")
            .unwrap();
        assert!(
            (r_diff_alt.spoken_total_bonus - 2.90).abs() < 1e-3,
            "non-fragmented different-surface rank0 must keep challenger at standard 1.45x (2.90), got {}",
            r_diff_alt.spoken_total_bonus
        );
    }

    #[test]
    fn phase2_l3_round7_vo_one_sided_3plus_swallow_parity_and_2char_same_char_guards() {
        use crate::spoken_collocations::{
            RegisterTier, SeparableVoSourceRecord, SpokenCollocationsIndex,
        };
        let entries = [
            ("叫什么", "jiao shen me", 25_000.0),
            ("什么", "shen me", 60_000.0),
            ("较", "jiao", 3_000.0),
            ("真", "zhen", 20_000.0),
            ("请不下", "qing bu xia", 18_000.0),
            ("来家", "lai jia", 16_000.0),
            ("来", "lai", 40_000.0),
            ("假", "jia", 12_000.0),
            ("丢尽了", "diu jin le", 18_000.0),
            ("丢", "diu", 8_000.0),
            ("进了", "jin le", 14_000.0),
            ("人", "ren", 40_000.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("叫什么".into(), 0.02, 0.5),
                ("什么".into(), 0.05, 0.5),
                ("较".into(), 0.01, 0.5),
                ("真".into(), 0.03, 0.5),
                ("请不下".into(), 0.02, 0.5),
                ("来家".into(), 0.02, 0.5),
                ("来".into(), 0.04, 0.5),
                ("假".into(), 0.02, 0.5),
                ("丢尽了".into(), 0.02, 0.5),
                ("丢".into(), 0.01, 0.5),
                ("进了".into(), 0.02, 0.5),
                ("人".into(), 0.04, 0.5),
            ],
            chars: [
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('叫', 0.02, 0.5),
                ('什', 0.04, 0.5),
                ('么', 0.04, 0.5),
                ('较', 0.01, 0.5),
                ('真', 0.03, 0.5),
                ('请', 0.03, 0.5),
                ('不', 0.05, 0.5),
                ('下', 0.03, 0.5),
                ('来', 0.04, 0.5),
                ('家', 0.03, 0.5),
                ('假', 0.02, 0.5),
                ('丢', 0.02, 0.5),
                ('尽', 0.02, 0.5),
                ('进', 0.02, 0.5),
                ('了', 0.04, 0.5),
                ('人', 0.04, 0.5),
            ]
            .to_vec(),
            word_bigrams: vec![(8, 9, 0.2, 0.5)],
            word_trigrams: vec![],
            char_bigrams: vec![(10, 12, 0.2, 0.5)],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let spoken = SpokenCollocationsIndex::from_synthetic_records(
            &[],
            &[
                SeparableVoSourceRecord {
                    v_char: '较',
                    o_char: '真',
                    v_syl: "jiao".into(),
                    o_syl: "zhen".into(),
                    max_gap_syls: 4,
                    register_tier: RegisterTier::Neutral,
                    pmi_centinats: 160, // 1.60 * 1.95 = 3.12
                },
                SeparableVoSourceRecord {
                    v_char: '请',
                    o_char: '假',
                    v_syl: "qing".into(),
                    o_syl: "jia".into(),
                    max_gap_syls: 4,
                    register_tier: RegisterTier::Neutral,
                    pmi_centinats: 150, // 1.50 * 1.95 = 2.925
                },
                SeparableVoSourceRecord {
                    v_char: '丢',
                    o_char: '人',
                    v_syl: "diu".into(),
                    o_syl: "ren".into(),
                    max_gap_syls: 4,
                    register_tier: RegisterTier::Neutral,
                    pmi_centinats: 150, // 1.50 * 1.95 = 2.925
                },
            ],
        )
        .unwrap();
        let personal = HashSet::new();

        // 1. 3-char one-sided anchored swallowed wrong-char anchor (`["叫什么", "真"]` -> `["较", "什么", "真"]`,
        // where `'真'` is already matched in `rank0`): receives `+6.0` split parity (`3.12 + 6.00 = 9.12`)!
        let jsm_r0 = lex
            .compose_selectable_path_with_min_syls(
                &["叫什么".into(), "真".into()],
                &["jiao shen me".into(), "zhen".into()],
                4,
                1.0,
            )
            .unwrap()
            .unwrap();
        let res_jsm = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "jiaoshenmezhen".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![jsm_r0.clone()],
        };
        let rows_jsm = vec![(jsm_r0, "jiaoshenmezhen".len())];
        let mut req_jsm = base_request(&lex, &lm, &personal, "jiaoshenmezhen", &res_jsm, &rows_jsm);
        req_jsm.spoken_collocations = Some(&spoken);
        let complete_jsm = vec![(0, &rows_jsm[0].0)];
        let (ranked_jsm, _, _) = stage1_collect_and_score(
            &req_jsm,
            &complete_jsm,
            "",
            "",
            0.0,
            false,
            false,
            4,
            &Default::default(),
        )
        .unwrap();
        let r_jiao = ranked_jsm
            .iter()
            .find(|r| r.candidate.term == "较什么真")
            .expect("较什么真 recalled");
        assert!(
            (r_jiao.spoken_total_bonus - (1.60 * 3.1 + 6.00)).abs() < 1e-3,
            "3-char one-sided anchored swallowed wrong anchor must receive strong VO (4.96) + 6.00 = 10.96, got {}",
            r_jiao.spoken_total_bonus
        );

        // 2. 2-char swallowed wrong-char anchor (`["请不下", "来家"]` -> `["请不下", "来", "假"]`):
        // stays strictly on Round 5 `+2.2` split parity (`2.925 + 2.20 = 5.125`, never +6.0/+3.6)!
        let qing_r0 = lex
            .compose_selectable_path_with_min_syls(
                &["请不下".into(), "来家".into()],
                &["qing bu xia".into(), "lai jia".into()],
                5,
                1.0,
            )
            .unwrap()
            .unwrap();
        let res_qing = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "qingbuxialaijia".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![qing_r0.clone()],
        };
        let rows_qing = vec![(qing_r0, "qingbuxialaijia".len())];
        let mut req_qing =
            base_request(&lex, &lm, &personal, "qingbuxialaijia", &res_qing, &rows_qing);
        req_qing.spoken_collocations = Some(&spoken);
        let complete_qing = vec![(0, &rows_qing[0].0)];
        let (ranked_qing, _, _) = stage1_collect_and_score(
            &req_qing,
            &complete_qing,
            "",
            "",
            0.0,
            false,
            false,
            5,
            &Default::default(),
        )
        .unwrap();
        let r_qing_jia = ranked_qing
            .iter()
            .find(|r| r.candidate.term == "请不下来假")
            .expect("请不下来假 recalled");
        assert!(
            (r_qing_jia.spoken_total_bonus - (1.50 * 3.1 + 2.20)).abs() < 1e-3,
            "2-char swallowed wrong anchor must stay strictly on Round 5 +2.2 split parity (total 6.85), got {}",
            r_qing_jia.spoken_total_bonus
        );

        // 3. Same-char anchor (`["丢尽了", "人"]` vs `["丢", "进了", "人"]`): split parity stays 0.0!
        let diu_r0 = lex
            .compose_selectable_path_with_min_syls(
                &["丢尽了".into(), "人".into()],
                &["diu jin le".into(), "ren".into()],
                4,
                1.0,
            )
            .unwrap()
            .unwrap();
        let diu_alt = lex
            .compose_selectable_path_with_min_syls(
                &["丢".into(), "进了".into(), "人".into()],
                &["diu".into(), "jin le".into(), "ren".into()],
                4,
                1.0,
            )
            .unwrap()
            .unwrap();
        let res_diu = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "diujinleren".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![diu_r0.clone(), diu_alt.clone()],
        };
        let rows_diu = vec![
            (diu_r0, "diujinleren".len()),
            (diu_alt, "diujinleren".len()),
        ];
        let mut req_diu = base_request(&lex, &lm, &personal, "diujinleren", &res_diu, &rows_diu);
        req_diu.spoken_collocations = Some(&spoken);
        let complete_diu = vec![(0, &rows_diu[0].0), (1, &rows_diu[1].0)];
        let (ranked_diu, _, _) = stage1_collect_and_score(
            &req_diu,
            &complete_diu,
            "",
            "",
            0.0,
            false,
            false,
            4,
            &Default::default(),
        )
        .unwrap();
        let r_diu_r0 = ranked_diu
            .iter()
            .find(|r| r.candidate.term == "丢尽了人")
            .unwrap();
        let r_diu_alt = ranked_diu
            .iter()
            .find(|r| r.candidate.term == "丢进了人")
            .unwrap();
        assert!(
            (r_diu_r0.spoken_total_bonus - 1.50 * 3.1).abs() < 1e-3
                && (r_diu_alt.spoken_total_bonus - 1.50 * 3.1).abs() < 1e-3,
            "same-char anchor must receive 0.0 split parity: 丢尽了人={} vs 丢进了人={}",
            r_diu_r0.spoken_total_bonus,
            r_diu_alt.spoken_total_bonus
        );
    }

    #[test]
    fn phase2_l3_round8_tier2_slang_sentence_gets_zero_l3_boost_even_with_tier1_idiom() {
        use crate::spoken_collocations::{
            PHRASE_FLAG_ALLOW_STAGE1_RECALL, PHRASE_FLAG_SUBSTR_SLANG_GUARD, RegisterTier,
            SpokenCollocationsIndex, SpokenPhraseSourceRecord,
        };
        let entries = [
            ("真", "zhen", 30_000.0),
            ("操蛋", "cao dan", 25_000.0),
            ("算了吧", "suan le ba", 8_000.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("真".into(), 0.03, 0.5),
                ("操蛋".into(), 0.02, 0.5),
                ("算了吧".into(), 0.01, 0.5),
            ],
            chars: [
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('真', 0.03, 0.5),
                ('操', 0.02, 0.5),
                ('蛋', 0.02, 0.5),
                ('算', 0.02, 0.5),
                ('了', 0.04, 0.5),
                ('吧', 0.03, 0.5),
            ]
            .to_vec(),
            word_bigrams: vec![],
            word_trigrams: vec![],
            char_bigrams: vec![],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let spoken = SpokenCollocationsIndex::from_synthetic_records(
            &[
                SpokenPhraseSourceRecord {
                    reading: "suan le ba".into(),
                    surface: "算了吧".into(),
                    register_tier: RegisterTier::ColloquialInformal,
                    flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                    llr_q20: 40,
                },
                SpokenPhraseSourceRecord {
                    reading: "cao dan".into(),
                    surface: "操蛋".into(),
                    register_tier: RegisterTier::BluntEmotionalSlang,
                    flags: PHRASE_FLAG_SUBSTR_SLANG_GUARD,
                    llr_q20: 0,
                },
            ],
            &[],
        )
        .unwrap();
        let personal = HashSet::new();
        let cand = lex
            .compose_selectable_path_with_min_syls(
                &["算了吧".into(), "真".into(), "操蛋".into()],
                &["suan le ba".into(), "zhen".into(), "cao dan".into()],
                6,
                1.0,
            )
            .unwrap()
            .unwrap();
        let res = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "suanlebazhencaodan".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![cand.clone()],
        };
        let rows = vec![(cand, "suanlebazhencaodan".len())];
        let req_off = base_request(&lex, &lm, &personal, "suanlebazhencaodan", &res, &rows);
        let mut req = base_request(&lex, &lm, &personal, "suanlebazhencaodan", &res, &rows);
        req.spoken_collocations = Some(&spoken);
        let complete = vec![(0, &rows[0].0)];
        let (ranked_off, _, hints_off) = stage1_collect_and_score(
            &req_off,
            &complete,
            "",
            "",
            0.0,
            false,
            false,
            6,
            &Default::default(),
        )
        .unwrap();
        let (ranked, _, hints) = stage1_collect_and_score(
            &req,
            &complete,
            "",
            "",
            0.0,
            false,
            false,
            6,
            &Default::default(),
        )
        .unwrap();
        let r_slang_off = ranked_off
            .iter()
            .find(|r| r.candidate.term == "算了吧真操蛋")
            .unwrap();
        let r_slang = ranked
            .iter()
            .find(|r| r.candidate.term == "算了吧真操蛋")
            .expect("passive full-pinyin decoding must still preserve candidate");
        assert_eq!(
            r_slang.spoken_total_bonus, 0.0,
            "sentence containing Tier-2 slang must receive strictly 0.0 L3 bonus even when co-occurring with Tier-1 phrase"
        );
        assert!(
            (r_slang.stage1_score - r_slang_off.stage1_score).abs() < 1e-6,
            "Tier-2 slang sentence must have identical Stage-1 score ON ({}) vs OFF ({})",
            r_slang.stage1_score,
            r_slang_off.stage1_score
        );
        assert_eq!(hints.priority_neural_terms, hints_off.priority_neural_terms);
        let out = rank_and_format(req).unwrap();
        assert_eq!(
            out[0].0.term, "算了吧真操蛋",
            "passive full-pinyin decoding must remain uncensored"
        );
    }

    #[test]
    fn pronunciation_consistency_penalty_suppresses_crosstalk_and_protects_dual_reading_words() {
        let entries: Vec<SourceEntry> = [
            // Polyphonic single characters (trusted)
            ("石", "shi", 400_000.0),
            ("石", "dan", 20_000.0),
            ("昊", "hao", 30_000.0),
            ("单", "dan", 350_000.0),
            ("号", "hao", 500_000.0),
            ("单号", "dan hao", 40_000.0),
            ("石昊", "shi hao", 240.8),
            ("行", "xing", 800_000.0),
            ("行", "hang", 300_000.0),
            ("动", "dong", 500_000.0),
            ("行动", "xing dong", 500_544.0),
            ("航", "hang", 150_000.0),
            ("航动", "hang dong", 5_000.0),
            ("行东", "hang dong", 980.0),
            ("模", "mo", 200_000.0),
            ("模", "mu", 120_000.0),
            ("糊", "hu", 80_000.0),
            ("模糊", "mo hu", 120_000.0),
            ("牧户", "mu hu", 8_000.0),
            ("模板", "mu ban", 331_000.0),
            ("模板", "mo ban", 60_000.0),
            ("板", "ban", 250_000.0),
            ("血", "xue", 350_000.0),
            ("血", "xie", 80_000.0),
            ("液", "ye", 120_000.0),
            ("血液", "xue ye", 326_800.0),
            ("血液", "xie ye", 22_800.0),
            ("鞋业", "xie ye", 26_000.0),
            ("角", "jue", 150_000.0),
            ("角", "jiao", 300_000.0),
            ("色", "se", 300_000.0),
            ("角色", "jue se", 500_000.0),
            ("角色", "jiao se", 66_800.0),
            ("说", "shuo", 900_000.0),
            ("说", "shui", 40_000.0),
            ("服", "fu", 300_000.0),
            ("说服", "shuo fu", 109_000.0),
            ("说服", "shui fu", 23_400.0),
            ("对", "dui", 600_000.0),
            ("称", "cheng", 300_000.0),
            ("称", "chen", 120_000.0),
            ("对称", "dui chen", 89_704.0),
        ]
        .into_iter()
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        })
        .collect();
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = build_mini_lm(
            &[
                ("石昊", 0.05),
                ("行动", 0.15),
                ("模糊", 0.10),
                ("血液", 0.15),
                ("单号", 0.02),
                ("牧户", 0.005),
                ("鞋业", 0.01),
            ],
            &[
                ('石', 0.05),
                ('昊', 0.05),
                ('单', 0.05),
                ('号', 0.05),
                ('行', 0.05),
                ('动', 0.05),
                ('东', 0.02),
                ('模', 0.05),
                ('糊', 0.05),
                ('木', 0.02),
                ('牧', 0.02),
                ('户', 0.02),
                ('血', 0.05),
                ('液', 0.05),
                ('鞋', 0.02),
                ('业', 0.02),
            ],
            &[],
            &[
                (0, 1, 0.8),  // 石 -> 昊
                (4, 5, 0.8),  // 行 -> 动
                (6, 7, 0.8),  // 模 -> 糊
                (11, 12, 0.8), // 血 -> 液
            ],
            &[],
        );
        let personal = HashSet::new();

        // 1. Cross-term chimera (`danhao -> 石|昊`) penetrates `held_by_dictionary`
        //    and is excluded from Page 1.
        let c_danhao = Candidate {
            stable_id: 101,
            term: "单号".into(),
            pinyin: "dan hao".into(),
            weight: 40_000.0,
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 2,
            },
            terms: vec!["单号".into()],
            term_pinyin: vec!["dan hao".into()],
        };
        let c_shihao_composed = Candidate {
            stable_id: 102,
            term: "石昊".into(),
            pinyin: "dan hao".into(),
            weight: 6.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 0,
                total_syllables: 2,
            },
            terms: vec!["石".into(), "昊".into()],
            term_pinyin: vec!["dan".into(), "hao".into()],
        };
        let res_dh = CandidateResolution {
            kind: CandidateResolutionKind::Exact,
            consumed_input_bytes: "danhao".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_danhao.clone()],
        };
        let rows_dh = vec![(c_danhao, "danhao".len())];
        let recall_dh = vec![c_shihao_composed];
        let mut req_dh = base_request(&lex, &lm, &personal, "danhao", &res_dh, &rows_dh);
        req_dh.recall_candidates = &recall_dh;
        // Empty context / no user_data (also verifies SensitiveBaseOnly static isolation)
        let out_dh = rank_and_format(req_dh).unwrap();
        assert_eq!(out_dh[0].0.term, "单号");
        assert!(
            out_dh.iter().take(5).all(|(c, _)| c.term != "石昊"),
            "cross-reading chimera `石|昊` must be excluded from danhao Page 1, got: {:?}",
            out_dh.iter().map(|(c, _)| &c.term).collect::<Vec<_>>()
        );

        // 2. Type B whole-word secondary reading (`xieye -> 血液`, 326.8k/22.8k = 14.34 >= 10)
        //    is penalized cleanly without chimera flag, while dual-reading words (<10x) get 0.0.
        let mut weight_cache = HashMap::new();
        let mut peek_cache = HashMap::new();
        let mut pron_cache = HashMap::new();
        let (xieye_pen, xieye_chim) = pronunciation_consistency_penalty_for_window(
            &lex,
            "血液",
            "xie ye",
            false,
            &mut weight_cache,
            &mut peek_cache,
            &mut pron_cache,
        )
        .unwrap();
        assert!(xieye_pen > 2.0 && !xieye_chim, "got ({xieye_pen}, {xieye_chim})");

        for (w, r) in [("角色", "jiao se"), ("模板", "mo ban"), ("说服", "shui fu")] {
            let (pen, chim) = pronunciation_consistency_penalty_for_window(
                &lex,
                w,
                r,
                false,
                &mut weight_cache,
                &mut peek_cache,
                &mut pron_cache,
            )
            .unwrap();
            assert_eq!((pen, chim), (0.0, false), "dual-reading word {w} ({r}) must have zero penalty");
        }

        // Near-fuzzy nasal pair (`对|称` under `dui cheng` vs `dui chen`, FG_091) must NOT be
        // flagged as a cross-reading chimera, whereas disjoint pairs (`石|昊`, `行|动`) stay blocked.
        let (dc_pen, dc_chim) = pronunciation_consistency_penalty_for_window(
            &lex,
            "对称",
            "dui cheng",
            true,
            &mut weight_cache,
            &mut peek_cache,
            &mut pron_cache,
        )
        .unwrap();
        assert_eq!(
            (dc_pen, dc_chim),
            (0.0, false),
            "near-fuzzy nasal contrast `dui cheng` vs `dui chen` must not trigger chimera veto"
        );

        // 3. SA-02 RecallOnly rank0 fallback guard: `模|糊` (`chimera_penalized=true`) cannot hijack `#1`
        //    when rank0 is low-score RecallOnly `木户` and Trusted `牧户` exists.
        let c_muhu_ro = Candidate {
            stable_id: 201,
            term: "木户".into(),
            pinyin: "mu hu".into(),
            weight: 100.0,
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::RecallOnly,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 2,
            },
            terms: vec!["木户".into()],
            term_pinyin: vec!["mu hu".into()],
        };
        let c_muhu_tr = Candidate {
            stable_id: 202,
            term: "牧户".into(),
            pinyin: "mu hu".into(),
            weight: 8_000.0,
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 2,
            },
            terms: vec!["牧户".into()],
            term_pinyin: vec!["mu hu".into()],
        };
        let c_mohu_chim = Candidate {
            stable_id: 203,
            term: "模糊".into(),
            pinyin: "mu hu".into(),
            weight: 12.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 0,
                total_syllables: 2,
            },
            terms: vec!["模".into(), "糊".into()],
            term_pinyin: vec!["mu".into(), "hu".into()],
        };
        let res_mh = CandidateResolution {
            kind: CandidateResolutionKind::Exact,
            consumed_input_bytes: "muhu".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_muhu_ro.clone(), c_muhu_tr.clone()],
        };
        let rows_mh = vec![(c_muhu_ro, 4), (c_muhu_tr, 4)];
        let recall_mh = vec![c_mohu_chim];
        let mut ephemeral = HashMap::new();
        ephemeral.insert(201_u64, 5.0_f32);
        let mut req_mh = base_request(&lex, &lm, &personal, "muhu", &res_mh, &rows_mh);
        req_mh.recall_candidates = &recall_mh;
        req_mh.ephemeral_penalties = Some(&ephemeral);
        let out_mh = rank_and_format(req_mh).unwrap();
        assert_eq!(out_mh[0].0.term, "牧户");
        assert!(out_mh.iter().take(3).all(|(c, _)| c.term != "模糊"));

        // 4. Strong context (`马上 + hangdong`): phonetically impossible cross-reading `行|动`
        //    must NEVER overthrow valid `行东` even when LM strongly favors `行动`.
        let c_hd_valid = Candidate {
            stable_id: 210,
            term: "行东".into(),
            pinyin: "hang dong".into(),
            weight: 980.0,
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 2,
            },
            terms: vec!["行东".into()],
            term_pinyin: vec!["hang dong".into()],
        };
        let c_hd_chim = Candidate {
            stable_id: 211,
            term: "行动".into(),
            pinyin: "hang dong".into(),
            weight: 18.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 0,
                total_syllables: 2,
            },
            terms: vec!["行".into(), "动".into()],
            term_pinyin: vec!["hang".into(), "dong".into()],
        };
        let res_hd = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "hangdong".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_hd_chim.clone(), c_hd_valid.clone()],
        };
        let rows_hd = vec![(c_hd_chim, 8), (c_hd_valid, 8)];
        let mut req_hd = base_request(&lex, &lm, &personal, "hangdong", &res_hd, &rows_hd);
        req_hd.context = "马上";
        let out_hd = rank_and_format(req_hd).unwrap();
        assert_eq!(out_hd[0].0.term, "行东");
        assert!(out_hd.iter().take(5).all(|(c, _)| c.term != "行动"));
    }

    #[test]
    fn stage3_window_hygiene_filters_recall_only_overflow_weak_prefixes_and_fragmented_tails() {
        let entries: Vec<SourceEntry> = [
            ("这", "zhe", 1_000_000.0),
            ("个", "ge", 1_000_000.0),
            ("这个", "zhe ge", 12_000_000.0),
            ("这歌", "zhe ge", 2_000.0),
            ("这哥", "zhe ge", 5_000.0),
            ("候选词", "hou xuan ci", 50_000.0),
            ("施", "shi", 200_000.0),
            ("实", "shi", 200_000.0),
            ("实施", "shi shi", 500_000.0),
            ("实时", "shi shi", 400_000.0),
            ("时事", "shi shi", 200_000.0),
            ("指标", "zhi biao", 100_000.0),
            ("明", "ming", 200_000.0),
            ("输入", "shu ru", 300_000.0),
            ("准确率", "zhun que lv", 80_000.0),
            ("输", "shu", 150_000.0),
        ]
        .into_iter()
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        })
        .collect();
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = build_mini_lm(
            &[("这个", 0.1), ("候选词", 0.05), ("输入", 0.05), ("准确率", 0.05)],
            &[
                ('这', 0.1),
                ('个', 0.1),
                ('输', 0.05),
                ('入', 0.05),
                ('明', 0.05),
                ('天', 0.05),
                ('会', 0.05),
                ('一', 0.05),
                ('了', 0.05),
                ('很', 0.05),
                ('尬', 0.02),
                ('哼', 0.02),
                ('啊', 0.05),
            ],
            &[],
            &[],
            &[],
        );
        let personal = HashSet::new();

        // 1. Prefix confidence gate: `zhegehouxuanci` keeps literal `这个` ahead of singles and
        //    defers weak `这歌`/`这哥` behind leading single `这`.
        let top_zg = Candidate {
            stable_id: 301,
            term: "这个候选词".into(),
            pinyin: "zhe ge hou xuan ci".into(),
            weight: 10.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 5,
                total_syllables: 5,
            },
            terms: vec!["这个".into(), "候选词".into()],
            term_pinyin: vec!["zhe ge".into(), "hou xuan ci".into()],
        };
        let p_zhege = Candidate {
            stable_id: 302,
            term: "这个".into(),
            pinyin: "zhe ge".into(),
            weight: 12_000_000.0,
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 2,
            },
            terms: vec!["这个".into()],
            term_pinyin: vec!["zhe ge".into()],
        };
        let p_zhege_song = Candidate {
            stable_id: 303,
            term: "这歌".into(),
            pinyin: "zhe ge".into(),
            weight: 2_000.0,
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 2,
            },
            terms: vec!["这歌".into()],
            term_pinyin: vec!["zhe ge".into()],
        };
        let p_zhege_bro = Candidate {
            stable_id: 304,
            term: "这哥".into(),
            pinyin: "zhe ge".into(),
            weight: 5_000.0,
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 2,
            },
            terms: vec!["这哥".into()],
            term_pinyin: vec!["zhe ge".into()],
        };
        let res_zg = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "zhegehouxuanci".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![top_zg.clone()],
        };
        let rows_zg = vec![
            (top_zg.clone(), "zhegehouxuanci".len()),
            (p_zhege, 5),
            (p_zhege_song, 5),
            (p_zhege_bro, 5),
        ];
        let req_zg = base_request(&lex, &lm, &personal, "zhegehouxuanci", &res_zg, &rows_zg);
        let ranked_zg = vec![RankedCandidate {
            candidate: top_zg,
            source: CandidateSource::Primary,
            primary_rank: Some(0),
            lexical_score: 10.0,
            char_lp: -5.0,
            unknown_chars: false,
            covered_syllables: 5,
            stage1_score: 10.0,
            struct_bonus: 0.0,
            neural_score: 0.0,
            neural_evaluated: false,
            neural_closure: None,
            neural_eos: None,
            neural_closure_bonus: 0.0,
            user_score: 0.0,
            subword_user_score: 0.0,
            final_score: 10.0,
            is_personal: false,
            has_whole_entry: false,
            chimera_penalized: false,
            spoken_total_bonus: 0.0,
        }];
        let out_zg = stage3_format_window(&req_zg, ranked_zg, &HashMap::new(), 0, 5).unwrap();
        let pos_zhege = out_zg.iter().position(|(c, _)| c.term == "这个").unwrap();
        let pos_zhe = out_zg.iter().position(|(c, _)| c.term == "这").unwrap();
        assert!(pos_zhege < pos_zhe);
        assert!(
            out_zg[..pos_zhe].iter().all(|(c, _)| c.term != "这歌" && c.term != "这哥"),
            "weak non-literal prefixes must not crowd Page 1 ahead of leading single `这`, got: {:?}",
            out_zg.iter().map(|(c, _)| &c.term).collect::<Vec<_>>()
        );

        // 2. Fragmented tail filter Sub-case A (`明天|有|重要的|会议` vs `明天|有|重要的|会|一`)
        //    and Sub-case B (`输入|准确率|很|尬` vs `输入|准确率|哼|啊`).
        let make_rc = |id: u64, term: &str, pinyin: &str, terms: &[&str], cov: usize, score: f32| {
            RankedCandidate {
                candidate: Candidate {
                    stable_id: id,
                    term: term.into(),
                    pinyin: pinyin.into(),
                    weight: score,
                    score_kind: CandidateScoreKind::DecoderLogScore,
                    source_role: LexiconLayerRole::Trusted,
                    lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                        covered_syllables: cov,
                        total_syllables: pinyin.split_ascii_whitespace().count(),
                    },
                    terms: terms.iter().map(|s| (*s).to_owned()).collect(),
                    term_pinyin: vec![pinyin.into()],
                },
                source: CandidateSource::Primary,
                primary_rank: None,
                lexical_score: score,
                char_lp: -5.0,
                unknown_chars: false,
                covered_syllables: cov,
                stage1_score: score,
                struct_bonus: 0.0,
                neural_score: 0.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: score,
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
                spoken_total_bonus: 0.0,
            }
        };

        let mut top_mt = make_rc(
            401,
            "明天有重要的会议",
            "ming tian you zhong yao de hui yi",
            &["明天", "有", "重要的", "会议"],
            7,
            15.0,
        );
        top_mt.primary_rank = Some(0);
        let frag_mt = make_rc(
            402,
            "明天有重要的会一",
            "ming tian you zhong yao de hui yi",
            &["明天", "有", "重要的", "会", "一"],
            5,
            11.0, // gap = 4.0 > 3.5
        );
        let modal_mt = make_rc(
            403,
            "明天有重要的会了",
            "ming tian you zhong yao de hui le",
            &["明天", "有", "重要的", "会", "了"],
            5,
            11.2, // modal tail `了` protected from Sub-case A
        );
        let res_mt = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "mingtianyouzhongyaodehuiyi".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![top_mt.candidate.clone()],
        };
        let rows_mt = vec![(top_mt.candidate.clone(), "mingtianyouzhongyaodehuiyi".len())];
        let req_mt = base_request(&lex, &lm, &personal, "mingtianyouzhongyaodehuiyi", &res_mt, &rows_mt);
        let out_mt = stage3_format_window(
            &req_mt,
            vec![top_mt, frag_mt, modal_mt],
            &HashMap::new(),
            0,
            8,
        )
        .unwrap();
        assert!(
            out_mt.iter().all(|(c, _)| c.term != "明天有重要的会一"),
            "non-modal 1+1 tail fragmentation must be dropped"
        );

        let top_sr = make_rc(
            501,
            "输入准确率很尬",
            "shu ru zhun que lv hen ga",
            &["输入", "准确率", "很", "尬"],
            5,
            12.0,
        );
        let mut frag_sr1 = make_rc(
            502,
            "输入准确率哼啊",
            "shu ru zhun que lv heng a",
            &["输入", "准确率", "哼", "啊"],
            5,
            11.5,
        );
        frag_sr1.primary_rank = Some(0);
        let frag_sr2 = make_rc(
            503,
            "输入准确率恒啊",
            "shu ru zhun que lv heng a",
            &["输入", "准确率", "恒", "啊"],
            5,
            11.0,
        );
        let res_sr = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "shuruzhunquelvhenga".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![top_sr.candidate.clone()],
        };
        let rows_sr = vec![(top_sr.candidate.clone(), "shuruzhunquelvhenga".len())];
        let req_sr = base_request(&lex, &lm, &personal, "shuruzhunquelvhenga", &res_sr, &rows_sr);
        let out_sr = stage3_format_window(
            &req_sr,
            vec![top_sr, frag_sr1, frag_sr2],
            &HashMap::new(),
            0,
            7,
        )
        .unwrap();
        assert_eq!(out_sr[0].0.term, "输入准确率很尬");
        assert!(
            out_sr.iter().all(|(c, _)| c.term != "输入准确率哼啊" && c.term != "输入准确率恒啊"),
            "redundant 1+1 uncovered tail variants must be filtered when top already ends in 1+1 uncovered singles"
        );

        // 3. `top_ends_multi` (`输入|准确率|很尬` under `hen ga`) drops cross-pinyin `1+1`
        //    tail `输入|准确率|哼|啊` (even with negative gap when held by fragmentation margin)
        //    and `恒|啊`.
        let mut top_sr_multi = make_rc(
            511,
            "输入准确率很尬",
            "shu ru zhun que lv hen ga",
            &["输入", "准确率", "很尬"],
            7,
            12.0,
        );
        top_sr_multi.primary_rank = Some(0);
        let frag_sr_m1 = make_rc(
            512,
            "输入准确率哼啊",
            "shu ru zhun que lv heng a",
            &["输入", "准确率", "哼", "啊"],
            5,
            13.1, // negative gap = -1.1 when top_sr_multi held #1 via fragmentation margin
        );
        let frag_sr_m2 = make_rc(
            513,
            "输入准确率恒啊",
            "shu ru zhun que lv heng a",
            &["输入", "准确率", "恒", "啊"],
            5,
            11.1,
        );
        let out_sr_multi = stage3_format_window(
            &req_sr,
            vec![top_sr_multi, frag_sr_m1, frag_sr_m2],
            &HashMap::new(),
            0,
            7,
        )
        .unwrap();
        assert_eq!(out_sr_multi[0].0.term, "输入准确率很尬");
        assert!(
            out_sr_multi
                .iter()
                .all(|(c, _)| c.term != "输入准确率哼啊" && c.term != "输入准确率恒啊"),
            "cross-pinyin 1+1 exclamation tail `哼|啊`/`恒|啊` must be dropped behind 2-char word `很尬`"
        );

        // 4. High-trust primary whole word (`智驾`, weight=58_000, primary_rank=2) survives even
        //    when OOV in LM causes `gap > word_window (16.0)`.
        let mut zj_top = make_rc(601, "指甲", "zhi jia", &["指甲"], 2, 20.0);
        zj_top.primary_rank = Some(0);
        zj_top.has_whole_entry = true;
        zj_top.candidate.weight = 95_450.0;
        let mut zj_oov = make_rc(602, "智驾", "zhi jia", &["智驾"], 2, -2.0); // gap = 22.0 > 16.0
        zj_oov.primary_rank = Some(2);
        zj_oov.has_whole_entry = true;
        zj_oov.candidate.weight = 58_000.0;
        let res_zj = CandidateResolution {
            kind: CandidateResolutionKind::Exact,
            consumed_input_bytes: 6,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![zj_top.candidate.clone(), zj_oov.candidate.clone()],
        };
        let rows_zj = vec![(zj_top.candidate.clone(), 6), (zj_oov.candidate.clone(), 6)];
        let req_zj = base_request(&lex, &lm, &personal, "zhijia", &res_zj, &rows_zj);
        let mut wt_zj = HashMap::new();
        wt_zj.insert("指甲".to_owned(), true);
        wt_zj.insert("智驾".to_owned(), true);
        let out_zj = stage3_format_window(&req_zj, vec![zj_top, zj_oov], &wt_zj, 0, 2).unwrap();
        assert!(
            out_zj.iter().any(|(c, _)| c.term == "智驾"),
            "high-trust primary whole word `智驾` must not be dropped by word_window=16.0"
        );
    }

    #[test]
    fn insert_pool_cand_enforces_sa07_canonical_trusted_whole_word_invariant() {
        let entries = vec![
            SourceEntry { term: "放".into(), pinyin: "fang".into(), weight: 2_500_000.0 },
            SourceEntry { term: "好".into(), pinyin: "hao".into(), weight: 4_800_000.0 },
            SourceEntry { term: "放好".into(), pinyin: "fang hao".into(), weight: 25_000.0 },
            SourceEntry { term: "分".into(), pinyin: "fen".into(), weight: 2_000_000.0 },
            SourceEntry { term: "分好".into(), pinyin: "fen hao".into(), weight: 25_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();

        let make_whole = |term: &str, pinyin: &str, weight: f32, role: LexiconLayerRole| Candidate {
            stable_id: 1,
            term: term.to_owned(),
            pinyin: pinyin.to_owned(),
            weight,
            score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
            source_role: role,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 2,
            },
            terms: vec![term.to_owned()],
            term_pinyin: vec![pinyin.to_owned()],
        };
        let make_split = |t0: &str, p0: &str, t1: &str, p1: &str| Candidate {
            stable_id: 2,
            term: format!("{t0}{t1}"),
            pinyin: format!("{p0} {p1}"),
            weight: 11.66,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 0,
                total_syllables: 2,
            },
            terms: vec![t0.to_owned(), t1.to_owned()],
            term_pinyin: vec![p0.to_owned(), p1.to_owned()],
        };

        // Case 1: Trusted whole word arrives first; higher-scoring 1+1 split must NOT overwrite it.
        let mut pool = Vec::new();
        let mut idx_map = HashMap::new();
        let mut cache = HashMap::new();
        insert_pool_cand(
            &lex,
            "fanghao",
            2,
            &mut pool,
            &mut idx_map,
            &mut cache,
            make_whole("放好", "fang hao", 25_000.0, LexiconLayerRole::Trusted),
            CandidateSource::Primary,
            Some(1),
        )
        .unwrap();
        let trusted_lex_score = pool[0].3;
        insert_pool_cand(
            &lex,
            "fanghao",
            2,
            &mut pool,
            &mut idx_map,
            &mut cache,
            make_split("放", "fang", "好", "hao"),
            CandidateSource::Substitution,
            None,
        )
        .unwrap();
        assert_eq!(pool[0].0.terms, vec!["放好"]);
        assert!(pool[0].4, "trusted whole entry keeps has_whole_entry = true");
        assert!((pool[0].3 - trusted_lex_score).abs() < 1e-4);

        // Case 2: 1+1 split arrives first; later Trusted whole word reclaims canonical representation.
        let mut pool2 = Vec::new();
        let mut idx_map2 = HashMap::new();
        insert_pool_cand(
            &lex,
            "fenhao",
            2,
            &mut pool2,
            &mut idx_map2,
            &mut cache,
            make_split("分", "fen", "好", "hao"),
            CandidateSource::Primary,
            Some(1),
        )
        .unwrap();
        assert_eq!(pool2[0].0.terms, vec!["分", "好"]);
        assert!(!pool2[0].4);
        insert_pool_cand(
            &lex,
            "fenhao",
            2,
            &mut pool2,
            &mut idx_map2,
            &mut cache,
            make_whole("分好", "fen hao", 25_000.0, LexiconLayerRole::Trusted),
            CandidateSource::Recall,
            None,
        )
        .unwrap();
        assert_eq!(pool2[0].0.terms, vec!["分好"]);
        assert!(pool2[0].4);
        assert_eq!(pool2[0].1, CandidateSource::Primary);
        assert_eq!(pool2[0].2, Some(1));

        // Case 3: RecallOnly whole word overtaken by 1+1 split must NOT leak `has_whole_entry=true`
        //         or `covered_syllables=2` to the winning split representation.
        let mut pool3 = Vec::new();
        let mut idx_map3 = HashMap::new();
        insert_pool_cand(
            &lex,
            "fanghao",
            2,
            &mut pool3,
            &mut idx_map3,
            &mut cache,
            make_whole("放好", "fang hao", 200.0, LexiconLayerRole::RecallOnly),
            CandidateSource::Recall,
            None,
        )
        .unwrap();
        // Force lower score on the RecallOnly whole entry before the split arrives.
        pool3[0].3 = 5.3;
        insert_pool_cand(
            &lex,
            "fanghao",
            2,
            &mut pool3,
            &mut idx_map3,
            &mut cache,
            make_split("放", "fang", "好", "hao"),
            CandidateSource::Substitution,
            None,
        )
        .unwrap();
        assert_eq!(pool3[0].0.terms, vec!["放", "好"]);
        assert!(!pool3[0].4, "split replacing RecallOnly whole must not inherit has_whole_entry");
        assert_eq!(pool3[0].0.lexical_coverage.covered_syllables, 0);
    }

    #[test]
    fn sa07b_cross_commit_disposal_prior_gates_np_length_completion_and_non_verb_heads() {
        // Positive: `把/将 + 1..=6 Han NP` without completion marker + productive `V好`.
        assert!(has_cross_commit_disposal_np("把任务"));
        assert!(has_cross_commit_disposal_np("请将会议材料"));
        assert!(has_cross_commit_disposal_np("刚才，把东西"));
        assert!((cross_commit_disposal_resultative_bonus("分好") - 1.80).abs() < 1e-5);
        assert!((cross_commit_disposal_resultative_bonus("放好") - 1.80).abs() < 1e-5);

        // Negative guards:
        // 1. 0-char NP (`"把"` immediately followed by `fenhao` -> must not hijack `"把分号..."`).
        assert!(!has_cross_commit_disposal_np("把"));
        assert!(!has_cross_commit_disposal_np("请把"));
        // 2. NP > 6 Han chars or broken by punctuation.
        assert!(!has_cross_commit_disposal_np("把这个非常复杂的任务清单"));
        assert!(!has_cross_commit_disposal_np("把任务，继续"));
        // 3. Already-completed clause containing `'好'|'完'|'了'|'过'|'掉'`.
        assert!(!has_cross_commit_disposal_np("把任务完成了"));
        assert!(!has_cross_commit_disposal_np("把东西放好"));
        assert!(!has_cross_commit_disposal_np("把文件删掉"));
        // 4. Non-disposal contexts and `SensitiveBaseOnly` empty context.
        assert!(!has_cross_commit_disposal_np("代码每行末尾都要加"));
        assert!(!has_cross_commit_disposal_np("酒店前台登记"));
        assert!(!has_cross_commit_disposal_np(""));
        // 5. Non-`好` words & adverb/adjective/noun `X好` heads must stay 0.0.
        assert_eq!(cross_commit_disposal_resultative_bonus("分号"), 0.0);
        assert_eq!(cross_commit_disposal_resultative_bonus("房号"), 0.0);
        assert_eq!(cross_commit_disposal_resultative_bonus("正好"), 0.0);
        assert_eq!(cross_commit_disposal_resultative_bonus("美好"), 0.0);
        assert_eq!(cross_commit_disposal_resultative_bonus("大好"), 0.0);
        assert_eq!(cross_commit_disposal_resultative_bonus("分好了"), 0.0);
    }

    #[test]
    fn pron_penalty_minor_reading_gate_protects_primary_readings_and_right_ctx_blocks_chimera() {
        let entries = vec![
            SourceEntry { term: "的".into(), pinyin: "de".into(), weight: 5_000_000.0 },
            SourceEntry { term: "行".into(), pinyin: "xing".into(), weight: 1_200_000.0 },
            SourceEntry { term: "行".into(), pinyin: "hang".into(), weight: 400_000.0 },
            SourceEntry { term: "的行".into(), pinyin: "de hang".into(), weight: 236.5 },
            SourceEntry { term: "石".into(), pinyin: "shi".into(), weight: 600_000.0 },
            SourceEntry { term: "石".into(), pinyin: "dan".into(), weight: 1_800.0 },
            SourceEntry { term: "昊".into(), pinyin: "hao".into(), weight: 50_000.0 },
            SourceEntry { term: "石昊".into(), pinyin: "shi hao".into(), weight: 240.8 },
            SourceEntry { term: "行东".into(), pinyin: "hang dong".into(), weight: 2_000.0 },
            SourceEntry { term: "动".into(), pinyin: "dong".into(), weight: 800_000.0 },
            SourceEntry { term: "行动".into(), pinyin: "xing dong".into(), weight: 120_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let mut wc = HashMap::new();
        let mut pc = HashMap::new();
        let mut prc = HashMap::new();

        // 1. Primary-reading `的|行` (`de xing`) must NOT be penalized by low-weight `de hang -> 的行 (236.5)`.
        let (pen_dx, chim_dx) = pronunciation_consistency_penalty_for_window(
            &lex, "的行", "de xing", true, &mut wc, &mut pc, &mut prc,
        )
        .unwrap();
        assert_eq!(pen_dx, 0.0, "primary reading `de xing` must not be false-flagged");
        assert!(!chim_dx);

        // 2. Minor-reading `石|昊` (`dan hao`, `dan=1800 < 0.25 * shi=600k`) IS still blocked by `shi hao -> 石昊 (240.8)`.
        let (pen_sh, chim_sh) = pronunciation_consistency_penalty_for_window(
            &lex, "石昊", "dan hao", true, &mut wc, &mut pc, &mut prc,
        )
        .unwrap();
        assert!(pen_sh >= 5.0 && chim_sh, "minor-reading `dan hao -> 石|昊` must stay blocked");

        // 3. `apply_document_right_context` must NOT resurrect a `pron_chimera` (`行|动` under `hang dong`)
        //    even when right context (`起来`) strongly favors `行动起来`.
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("行动".into(), 0.08, 0.5),
                ("行东".into(), 0.001, 0.5),
                ("起来".into(), 0.08, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('行', 0.05, 0.5),
                ('动', 0.05, 0.5),
                ('东', 0.01, 0.5),
                ('起', 0.05, 0.5),
                ('来', 0.05, 0.5),
            ],
            word_bigrams: vec![(2, 4, 0.9, 0.5)],
            word_trigrams: vec![],
            char_bigrams: vec![(3, 5, 0.9, 0.5), (5, 6, 0.9, 0.5)],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let personal = HashSet::new();
        let clean = Candidate {
            stable_id: 1,
            term: "行东".into(),
            pinyin: "hang dong".into(),
            weight: 2_000.0,
            score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 2,
            },
            terms: vec!["行东".into()],
            term_pinyin: vec!["hang dong".into()],
        };
        let chimera = Candidate {
            stable_id: 2,
            term: "行动".into(),
            pinyin: "hang dong".into(),
            weight: 10.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 0,
                total_syllables: 2,
            },
            terms: vec!["行".into(), "动".into()],
            term_pinyin: vec!["hang".into(), "dong".into()],
        };
        let baseline = CandidateResolution {
            kind: CandidateResolutionKind::Exact,
            consumed_input_bytes: 8,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![clean.clone(), chimera.clone()],
        };
        let rows = vec![(clean.clone(), 8), (chimera.clone(), 8)];
        let mut req = base_request(&lex, &lm, &personal, "hangdong", &baseline, &rows);
        req.document_right_context = "起来";
        let ranked = vec![
            RankedCandidate {
                candidate: clean,
                source: CandidateSource::Primary,
                primary_rank: Some(0),
                lexical_score: 7.6,
                char_lp: -12.0,
                unknown_chars: false,
                covered_syllables: 2,
                stage1_score: -5.0,
                struct_bonus: 0.0,
                neural_score: 0.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: -5.0,
                is_personal: false,
                has_whole_entry: true,
                chimera_penalized: false,
                spoken_total_bonus: 0.0,
            },
            RankedCandidate {
                candidate: chimera,
                source: CandidateSource::Primary,
                primary_rank: Some(1),
                lexical_score: 10.0,
                char_lp: -6.0,
                unknown_chars: false,
                covered_syllables: 0,
                stage1_score: 2.0,
                struct_bonus: 0.0,
                neural_score: 0.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
            subword_user_score: 0.0,
                final_score: 2.0,
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: true,
                spoken_total_bonus: 0.0,
            },
        ];
        let hints = Stage1Hints {
            pron_chimeras: vec![false, true],
            ..Default::default()
        };
        let mut wt = HashMap::new();
        wt.insert("行东".into(), true);
        let winner = apply_document_right_context(
            &req, &ranked, &wt, "", "", 2, 0, &hints,
        );
        assert_eq!(winner, 0, "right context must not resurrect a pron_chimera candidate");
    }

    #[test]
    fn negation_locative_shang_and_temporal_zuowan_guards_and_protections() {
        let entries = vec![
            SourceEntry { term: "可".into(), pinyin: "ke".into(), weight: 300_000.0 },
            SourceEntry { term: "我".into(), pinyin: "wo".into(), weight: 800_000.0 },
            SourceEntry { term: "没".into(), pinyin: "mei".into(), weight: 500_000.0 },
            SourceEntry { term: "街".into(), pinyin: "jie".into(), weight: 200_000.0 },
            SourceEntry { term: "接".into(), pinyin: "jie".into(), weight: 180_000.0 },
            SourceEntry { term: "差".into(), pinyin: "cha".into(), weight: 180_000.0 },
            SourceEntry { term: "插".into(), pinyin: "cha".into(), weight: 120_000.0 },
            SourceEntry { term: "上".into(), pinyin: "shang".into(), weight: 600_000.0 },
            SourceEntry { term: "台".into(), pinyin: "tai".into(), weight: 120_000.0 },
            SourceEntry { term: "街上".into(), pinyin: "jie shang".into(), weight: 180_000.0 },
            SourceEntry { term: "接上".into(), pinyin: "jie shang".into(), weight: 35_000.0 },
            SourceEntry { term: "插上".into(), pinyin: "cha shang".into(), weight: 30_000.0 },
            SourceEntry { term: "上台".into(), pinyin: "shang tai".into(), weight: 40_000.0 },
            SourceEntry { term: "班上".into(), pinyin: "ban shang".into(), weight: 7_777.0 },
            SourceEntry { term: "课上".into(), pinyin: "ke shang".into(), weight: 49_770.0 },
            SourceEntry { term: "办上".into(), pinyin: "ban shang".into(), weight: 20_000.0 },
            SourceEntry { term: "刻上".into(), pinyin: "ke shang".into(), weight: 20_000.0 },
            SourceEntry { term: "做完".into(), pinyin: "zuo wan".into(), weight: 80_000.0 },
            SourceEntry { term: "昨晚".into(), pinyin: "zuo wan".into(), weight: 60_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let make_cand = |term: &str, py: &str| Candidate {
            stable_id: 1,
            term: term.into(),
            pinyin: py.into(),
            weight: 10.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: py.split_ascii_whitespace().count(),
                total_syllables: py.split_ascii_whitespace().count(),
            },
            terms: vec![term.into()],
            term_pinyin: vec![py.into()],
        };
        let mut vc = HashMap::new();
        let mut wc = HashMap::new();

        // Blocked ungrammatical chimeras:
        let (p1, c1) = negation_locative_shang_penalty(
            &lex,
            &make_cand("可我没街上", "ke wo mei jie shang"),
            &mut vc,
            &mut wc,
        )
        .unwrap();
        assert!(p1 >= 10.0 && c1, "可我没街上 must be heavily penalized");
        let (p2, c2) = negation_locative_shang_penalty(
            &lex,
            &make_cand("没差上", "mei cha shang"),
            &mut vc,
            &mut wc,
        )
        .unwrap();
        assert!(p2 >= 4.0 && c2, "unattested 没差上 vs 插上 must be penalized");

        // Protected valid expressions:
        assert_eq!(
            negation_locative_shang_penalty(
                &lex,
                &make_cand("可我没接上", "ke wo mei jie shang"),
                &mut vc,
                &mut wc,
            )
            .unwrap(),
            (0.0, false)
        );
        assert_eq!(
            negation_locative_shang_penalty(
                &lex,
                &make_cand("街上没", "jie shang mei"),
                &mut vc,
                &mut wc,
            )
            .unwrap(),
            (0.0, false)
        );
        assert_eq!(
            negation_locative_shang_penalty(
                &lex,
                &make_cand("没街上台", "mei jie shang tai"),
                &mut vc,
                &mut wc,
            )
            .unwrap(),
            (0.0, false)
        );
        // VO-inverted `没+N+上` (`没班上`/`没课上`) must NOT be treated as locative chimeras!
        assert_eq!(
            negation_locative_shang_penalty(
                &lex,
                &make_cand("我没班上", "wo mei ban shang"),
                &mut vc,
                &mut wc,
            )
            .unwrap(),
            (0.0, false)
        );
        assert_eq!(
            negation_locative_shang_penalty(
                &lex,
                &make_cand("没课上", "mei ke shang"),
                &mut vc,
                &mut wc,
            )
            .unwrap(),
            (0.0, false)
        );

        // Generalized past-temporal vs `V完` prospective clash & past-tense/iterative guards:
        let mut wan_cache = HashMap::new();
        for clash in [
            ("你昨晚再去", "ni zuo wan zai qu"),
            ("你昨晚一起出发就行", "ni zuo wan yi qi chu fa jiu xing"),
            ("你昨晚一起出发", "ni zuo wan yi qi chu fa"),
            ("我们昨晚一起出发", "wo men zuo wan yi qi chu fa"),
            ("这个计划你昨晚一起出发", "zhe ge ji hua ni zuo wan yi qi chu fa"),
            ("他昨晚一起去", "ta zuo wan yi qi qu"),
            ("昨晚一起出发", "zuo wan yi qi chu fa"),
        ] {
            assert!(
                past_temporal_prospective_clash_penalty(&lex, &make_cand(clash.0, clash.1), &mut wan_cache)
                    .unwrap()
                    .1,
                "prospective clash `{}` must be penalized",
                clash.0
            );
        }
        for guard in [
            ("你昨晚去哪了", "ni zuo wan qu na le"),
            ("你昨晚几点睡", "ni zuo wan ji dian shui"),
            ("你昨晚吃了什么", "ni zuo wan chi le shen me"),
            ("昨晚下雨了", "zuo wan xia yu le"),
            ("昨晚再次爆炸", "zuo wan zai ci bao zha"),
            ("昨晚", "zuo wan"),
        ] {
            assert_eq!(
                past_temporal_prospective_clash_penalty(&lex, &make_cand(guard.0, guard.1), &mut wan_cache)
                    .unwrap(),
                (0.0, false),
                "past-tense / iterative guard `{}` must not be penalized",
                guard.0
            );
        }
    }

    #[test]
    fn gei_conjunction_and_cross_context_verb_zai_and_placeholder_decomposition_guards() {
        let entries = vec![
            SourceEntry { term: "给".into(), pinyin: "gei".into(), weight: 500_000.0 },
            SourceEntry { term: "同事".into(), pinyin: "tong shi".into(), weight: 120_000.0 },
            SourceEntry { term: "同时".into(), pinyin: "tong shi".into(), weight: 300_000.0 },
            SourceEntry { term: "做".into(), pinyin: "zuo".into(), weight: 100_000.0 },
            SourceEntry { term: "记录".into(), pinyin: "ji lu".into(), weight: 20_000.0 },
            SourceEntry { term: "做记录".into(), pinyin: "zuo ji lu".into(), weight: 15_000.0 },
            SourceEntry { term: "起".into(), pinyin: "qi".into(), weight: 250_000.0 },
            SourceEntry { term: "骑".into(), pinyin: "qi".into(), weight: 60_000.0 },
            SourceEntry { term: "在".into(), pinyin: "zai".into(), weight: 900_000.0 },
            SourceEntry { term: "骑在".into(), pinyin: "qi zai".into(), weight: 15_000.0 },
            SourceEntry { term: "骏马".into(), pinyin: "jun ma".into(), weight: 120_000.0 },
            SourceEntry { term: "背上".into(), pinyin: "bei shang".into(), weight: 80_000.0 },
            SourceEntry { term: "新".into(), pinyin: "xin".into(), weight: 2_200_000.0 },
            SourceEntry { term: "输入法".into(), pinyin: "shu ru fa".into(), weight: 120_000.0 },
            SourceEntry { term: "新输入法".into(), pinyin: "xin shu ru fa".into(), weight: 100.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("给".into(), 0.05, 0.5),
                ("同事".into(), 0.03, 0.5),
                ("同时".into(), 0.06, 0.5),
                ("做记录".into(), 0.01, 0.5),
                ("我想".into(), 0.04, 0.5),
                ("骑在".into(), 0.01, 0.5),
                ("骏马".into(), 0.03, 0.5),
                ("背上".into(), 0.02, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('给', 0.05, 0.5),
                ('同', 0.05, 0.5),
                ('事', 0.05, 0.5),
                ('时', 0.06, 0.5),
                ('做', 0.03, 0.5),
                ('记', 0.04, 0.5),
                ('录', 0.02, 0.5),
                ('我', 0.06, 0.5),
                ('想', 0.05, 0.5),
                ('起', 0.05, 0.5),
                ('骑', 0.02, 0.5),
                ('在', 0.08, 0.5),
                ('骏', 0.04, 0.5),
                ('马', 0.03, 0.5),
                ('背', 0.04, 0.5),
                ('上', 0.06, 0.5),
            ],
            word_bigrams: vec![],
            word_trigrams: vec![],
            // Strong `想->起` cross-context theft (`10 -> 11`), normal `骑->在` (`12 -> 13`),
            // and strong `给->同` + `同->时` so `给同时` would win without the syntax guard.
            char_bigrams: vec![
                (2, 3, 0.30, 0.4),
                (3, 4, 0.40, 0.3),
                (3, 5, 0.55, 0.3),
                (10, 11, 0.85, 0.1),
                (11, 13, 0.04, 0.6),
                (12, 13, 0.65, 0.2),
                (13, 14, 0.25, 0.4),
                (14, 15, 0.70, 0.2),
                (15, 16, 0.20, 0.4),
                (16, 17, 0.75, 0.2),
            ],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let personal = HashSet::new();

        // 1. `geitongshi`: `给同事` must rank #1 and `给同时` must not survive!
        let gei_tongshi = Candidate {
            stable_id: 11,
            term: "给同事".into(),
            pinyin: "gei tong shi".into(),
            weight: 10.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 3,
            },
            terms: vec!["给".into(), "同事".into()],
            term_pinyin: vec!["gei".into(), "tong shi".into()],
        };
        let gei_tongshi_conj = Candidate {
            stable_id: 12,
            term: "给同时".into(),
            pinyin: "gei tong shi".into(),
            weight: 11.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 3,
            },
            terms: vec!["给".into(), "同时".into()],
            term_pinyin: vec!["gei".into(), "tong shi".into()],
        };
        let base_gei = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 10,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![gei_tongshi_conj.clone(), gei_tongshi.clone()],
        };
        let rows_gei = vec![(gei_tongshi_conj, 10), (gei_tongshi, 10)];
        let out_gei = rank_and_format(base_request(
            &lex,
            &lm,
            &personal,
            "geitongshi",
            &base_gei,
            &rows_gei,
        ))
        .unwrap();
        assert_eq!(out_gei[0].0.term, "给同事", "out_gei={out_gei:?}");
        assert!(
            !out_gei.iter().any(|(c, _)| c.term == "给同时"),
            "`给同时$` must be suppressed from candidates: {out_gei:?}"
        );

        // 1b. Sentence-medial `geitongshizuojilu` WITHOUT neural model (Android/local path):
        //     `给同事做记录` must rank #1 and `给同时做记录` must be suppressed even with `neural: None`.
        let gei_zuo_good = Candidate {
            stable_id: 13,
            term: "给同事做记录".into(),
            pinyin: "gei tong shi zuo ji lu".into(),
            weight: 10.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 5,
                total_syllables: 6,
            },
            terms: vec!["给".into(), "同事".into(), "做记录".into()],
            term_pinyin: vec!["gei".into(), "tong shi".into(), "zuo ji lu".into()],
        };
        let gei_zuo_bad = Candidate {
            stable_id: 14,
            term: "给同时做记录".into(),
            pinyin: "gei tong shi zuo ji lu".into(),
            weight: 11.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 5,
                total_syllables: 6,
            },
            terms: vec!["给".into(), "同时".into(), "做记录".into()],
            term_pinyin: vec!["gei".into(), "tong shi".into(), "zuo ji lu".into()],
        };
        let base_gei_zuo = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 17,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![gei_zuo_bad.clone(), gei_zuo_good.clone()],
        };
        let rows_gei_zuo = vec![(gei_zuo_bad, 17), (gei_zuo_good, 17)];
        let out_gei_zuo = rank_and_format(base_request(
            &lex,
            &lm,
            &personal,
            "geitongshizuojilu",
            &base_gei_zuo,
            &rows_gei_zuo,
        ))
        .unwrap();
        assert_eq!(
            out_gei_zuo[0].0.term, "给同事做记录",
            "out_gei_zuo={out_gei_zuo:?}"
        );
        assert!(
            !out_gei_zuo.iter().any(|(c, _)| c.term == "给同时做记录"),
            "medial `给同时做记录` must be suppressed even without neural LM: {out_gei_zuo:?}"
        );

        // 2. Cross-context `"我想"` + `qizaijunmabeishang`: `骑在骏马背上` must beat `起在骏马背上`
        //    (canceling cross-context `想->起` theft), AND SAFE-001 empty context must also rank `骑在骏马背上` #1.
        let qi_bad = Candidate {
            stable_id: 21,
            term: "起在骏马背上".into(),
            pinyin: "qi zai jun ma bei shang".into(),
            weight: 12.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 4,
                total_syllables: 6,
            },
            terms: vec!["起".into(), "在".into(), "骏马".into(), "背上".into()],
            term_pinyin: vec![
                "qi".into(),
                "zai".into(),
                "jun ma".into(),
                "bei shang".into(),
            ],
        };
        let qi_good = Candidate {
            stable_id: 22,
            term: "骑在骏马背上".into(),
            pinyin: "qi zai jun ma bei shang".into(),
            weight: 11.5,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 6,
                total_syllables: 6,
            },
            terms: vec!["骑在".into(), "骏马".into(), "背上".into()],
            term_pinyin: vec!["qi zai".into(), "jun ma".into(), "bei shang".into()],
        };
        let base_qi = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 18,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![qi_bad.clone(), qi_good.clone()],
        };
        let rows_qi = vec![(qi_bad, 18), (qi_good, 18)];
        let mut req_ctx = base_request(
            &lex,
            &lm,
            &personal,
            "qizaijunmabeishang",
            &base_qi,
            &rows_qi,
        );
        req_ctx.context = "我想";
        let out_qi_ctx = rank_and_format(req_ctx).unwrap();
        assert_eq!(out_qi_ctx[0].0.term, "骑在骏马背上", "out_qi_ctx={out_qi_ctx:?}");

        // SAFE-001 (empty context, no user_data):
        let out_qi_safe = rank_and_format(base_request(
            &lex,
            &lm,
            &personal,
            "qizaijunmabeishang",
            &base_qi,
            &rows_qi,
        ))
        .unwrap();
        assert_eq!(out_qi_safe[0].0.term, "骑在骏马背上", "out_qi_safe={out_qi_safe:?}");

        // 3. SA-07 `>=3`-syl placeholder whole entry (`新输入法 w=100`) yields to multi-word `新|输入法`.
        let mut pool = Vec::new();
        let mut idx_map = HashMap::new();
        let mut wc = HashMap::new();
        let whole_zombie = Candidate {
            stable_id: 31,
            term: "新输入法".into(),
            pinyin: "xin shu ru fa".into(),
            weight: 100.0,
            score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 4,
                total_syllables: 4,
            },
            terms: vec!["新输入法".into()],
            term_pinyin: vec!["xin shu ru fa".into()],
        };
        let split_better = Candidate {
            stable_id: 31,
            term: "新输入法".into(),
            pinyin: "xin shu ru fa".into(),
            weight: 22.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 3,
                total_syllables: 4,
            },
            terms: vec!["新".into(), "输入法".into()],
            term_pinyin: vec!["xin".into(), "shu ru fa".into()],
        };
        insert_pool_cand(
            &lex,
            "xinshurufa",
            4,
            &mut pool,
            &mut idx_map,
            &mut wc,
            whole_zombie,
            CandidateSource::Primary,
            Some(0),
        )
        .unwrap();
        insert_pool_cand(
            &lex,
            "xinshurufa",
            4,
            &mut pool,
            &mut idx_map,
            &mut wc,
            split_better,
            CandidateSource::Recall,
            None,
        )
        .unwrap();
        assert_eq!(
            pool[0].0.terms,
            vec!["新", "输入法"],
            "stronger multi-word decomposition must replace low-weight 4-syl placeholder"
        );
    }

    #[test]
    fn c1_2_bound_singleton_merge_uses_true_merged_lex_and_protects_free_pairs() {
        let lex_bytes = ime_lexicon::encode_layered(&[
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "本".into(),
                    pinyin: "ben".into(),
                    weight: 400_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "级".into(),
                    pinyin: "ji".into(),
                    weight: 200_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "本级".into(),
                    pinyin: "ben ji".into(),
                    weight: 7_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "客户端".into(),
                    pinyin: "ke hu duan".into(),
                    weight: 120_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "对".into(),
                    pinyin: "dui".into(),
                    weight: 400_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "有".into(),
                    pinyin: "you".into(),
                    weight: 500_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "对有".into(),
                    pinyin: "dui you".into(),
                    weight: 7_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "决定".into(),
                    pinyin: "jue ding".into(),
                    weight: 300_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
        ])
        .unwrap();
        let lex = Lexicon::from_bytes(lex_bytes).unwrap();

        // Bound pair `本|级` merges into trusted 2-char `本级` with true merged lexical score
        // (must NOT borrow split `本|级`'s inflated single-char score).
        let split_benji = Candidate {
            stable_id: 101,
            term: "本级客户端".into(),
            pinyin: "ben ji ke hu duan".into(),
            weight: 28.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 3,
                total_syllables: 5,
            },
            terms: vec!["本".into(), "级".into(), "客户端".into()],
            term_pinyin: vec!["ben".into(), "ji".into(), "ke hu duan".into()],
        };
        let merged_benji = Candidate {
            stable_id: 101,
            term: "本级客户端".into(),
            pinyin: "ben ji ke hu duan".into(),
            weight: 18.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 5,
                total_syllables: 5,
            },
            terms: vec!["本级".into(), "客户端".into()],
            term_pinyin: vec!["ben ji".into(), "ke hu duan".into()],
        };
        let mut pool = Vec::new();
        let mut idx_map = HashMap::new();
        let mut wc = HashMap::new();
        insert_pool_cand(
            &lex,
            "benjikehuduan",
            5,
            &mut pool,
            &mut idx_map,
            &mut wc,
            split_benji.clone(),
            CandidateSource::Primary,
            Some(0),
        )
        .unwrap();
        let split_lex = pool[0].3;
        insert_pool_cand(
            &lex,
            "benjikehuduan",
            5,
            &mut pool,
            &mut idx_map,
            &mut wc,
            merged_benji.clone(),
            CandidateSource::Recall,
            None,
        )
        .unwrap();
        let expected_merged_lex = lex
            .path_lexical_score(&merged_benji.terms, &merged_benji.term_pinyin, 5)
            .unwrap()
            .unwrap();
        assert_eq!(pool[0].0.terms, vec!["本级", "客户端"]);
        assert!(
            (pool[0].3 - expected_merged_lex).abs() < 1e-4,
            "must use true merged_lex={expected_merged_lex}, not inflated split_lex={split_lex} (got {})",
            pool[0].3
        );
        assert_eq!(pool[0].2, Some(0));

        // Reverse insertion order (`merged` first, `split` second) must yield the exact same
        // canonical merged representation and true `merged_lex` (never borrowing `split_lex`).
        let mut pool_rev = Vec::new();
        let mut idx_map_rev = HashMap::new();
        let mut wc_rev = HashMap::new();
        insert_pool_cand(
            &lex,
            "benjikehuduan",
            5,
            &mut pool_rev,
            &mut idx_map_rev,
            &mut wc_rev,
            merged_benji.clone(),
            CandidateSource::Recall,
            None,
        )
        .unwrap();
        insert_pool_cand(
            &lex,
            "benjikehuduan",
            5,
            &mut pool_rev,
            &mut idx_map_rev,
            &mut wc_rev,
            split_benji.clone(),
            CandidateSource::Primary,
            Some(0),
        )
        .unwrap();
        assert_eq!(pool_rev[0].0.terms, vec!["本级", "客户端"]);
        assert!(
            (pool_rev[0].3 - expected_merged_lex).abs() < 1e-4,
            "reverse order must also keep true merged_lex={expected_merged_lex}, got {}",
            pool_rev[0].3
        );
        assert_eq!(pool_rev[0].2, Some(0));

        // Non-bound free pair `对|有` (A1/A2 guard): `merges_bound_singletons_into_trusted_2c`
        // must return `false`, keeping `对|有` from masquerading as a bound 2-char merge.
        let split_duiyou = Candidate {
            stable_id: 102,
            term: "对有决定".into(),
            pinyin: "dui you jue ding".into(),
            weight: 26.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 4,
            },
            terms: vec!["对".into(), "有".into(), "决定".into()],
            term_pinyin: vec!["dui".into(), "you".into(), "jue ding".into()],
        };
        let merged_duiyou = Candidate {
            stable_id: 102,
            term: "对有决定".into(),
            pinyin: "dui you jue ding".into(),
            weight: 16.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 4,
                total_syllables: 4,
            },
            terms: vec!["对有".into(), "决定".into()],
            term_pinyin: vec!["dui you".into(), "jue ding".into()],
        };
        assert!(
            !merges_bound_singletons_into_trusted_2c(&merged_duiyou, &split_duiyou, &lex).unwrap(),
            "free pair 对|有 must NOT trigger bound-singleton merge"
        );
    }

    #[test]
    fn s4_bounded_subword_personalization_guardrails_and_counter_context() {
        let lex_bytes = ime_lexicon::encode_layered(&[
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "本机".into(),
                    pinyin: "ben ji".into(),
                    weight: 22_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "本级".into(),
                    pinyin: "ben ji".into(),
                    weight: 22_500.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "本季".into(),
                    pinyin: "ben ji".into(),
                    weight: 4_000.0,
                },
                role: LexiconLayerRole::RecallOnly,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "客户端".into(),
                    pinyin: "ke hu duan".into(),
                    weight: 120_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "参数".into(),
                    pinyin: "can shu".into(),
                    weight: 200_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "人民政府".into(),
                    pinyin: "ren min zheng fu".into(),
                    weight: 250_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "我的".into(),
                    pinyin: "wo de".into(),
                    weight: 900_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: SourceEntry {
                    term: "卧底".into(),
                    pinyin: "wo di".into(),
                    weight: 50_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
        ])
        .unwrap();
        let lex = Lexicon::from_bytes(lex_bytes).unwrap();
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("本机".into(), 0.02, 0.5),
                ("本级".into(), 0.02, 0.5),
                ("本季".into(), 0.01, 0.5),
                ("客户端".into(), 0.03, 0.5),
                ("参数".into(), 0.03, 0.5),
                ("上报".into(), 0.03, 0.5),
                ("人民政府".into(), 0.03, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('本', 0.04, 0.5),
                ('机', 0.04, 0.5),
                ('级', 0.04, 0.5),
                ('季', 0.02, 0.5),
                ('客', 0.03, 0.5),
                ('户', 0.03, 0.5),
                ('端', 0.03, 0.5),
                ('参', 0.03, 0.5),
                ('数', 0.04, 0.5),
                ('上', 0.05, 0.5),
                ('报', 0.04, 0.5),
                ('人', 0.06, 0.5),
                ('民', 0.05, 0.5),
                ('政', 0.04, 0.5),
                ('府', 0.04, 0.5),
            ],
            word_bigrams: vec![
                // Strong counter-context: 上报 -> 本级 -> 人民政府
                (7, 3, 0.70, 0.2),
                (3, 8, 0.75, 0.2),
                (2, 8, 0.002, 0.5),
            ],
            word_trigrams: vec![(7, 3, 8, 0.85)],
            char_bigrams: vec![
                (2, 3, 0.30, 0.4),
                (2, 4, 0.30, 0.4),
                (3, 6, 0.25, 0.4),
                (4, 6, 0.25, 0.4),
                (6, 7, 0.50, 0.3),
                (7, 8, 0.50, 0.3),
                (8, 9, 0.30, 0.4),
                (9, 10, 0.45, 0.3),
                (11, 12, 0.60, 0.2),
                (12, 2, 0.50, 0.3),
                (4, 13, 0.65, 0.2),
                (3, 13, 0.01, 0.6),
                (13, 14, 0.70, 0.2),
                (14, 15, 0.65, 0.2),
                (15, 16, 0.70, 0.2),
            ],
            char_trigrams: vec![],
        })
        .unwrap();
        let lm = HybridLanguageModel::from_bytes(lm_bytes).unwrap();
        let personal = HashSet::new();

        // Function/pronoun filter sanity check.
        assert!(is_subword_personalizable_2c("本机", "ben ji"));
        assert!(is_subword_personalizable_2c("本级", "ben ji"));
        assert!(!is_subword_personalizable_2c("我的", "wo de"));
        assert!(!is_subword_personalizable_2c("因为", "yin wei"));
        assert!(!is_subword_personalizable_2c("这个", "zhe ge"));
        assert!(!is_subword_personalizable_2c("一个", "yi ge"));

        let mk_sent = |id: u64, head: &str, role: LexiconLayerRole, tail: (&str, &str)| Candidate {
            stable_id: id,
            term: format!("{head}{}", tail.0),
            pinyin: format!("ben ji {}", tail.1),
            weight: 10.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: role,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2 + tail.1.split_ascii_whitespace().count(),
                total_syllables: 2 + tail.1.split_ascii_whitespace().count(),
            },
            terms: vec![head.into(), tail.0.into()],
            term_pinyin: vec!["ben ji".into(), tail.1.into()],
        };

        let c_benji_grade = Candidate {
            stable_id: 201,
            term: "本级客户端参数".into(),
            pinyin: "ben ji ke hu duan can shu".into(),
            weight: 10.2,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 7,
                total_syllables: 7,
            },
            terms: vec!["本级".into(), "客户端".into(), "参数".into()],
            term_pinyin: vec!["ben ji".into(), "ke hu duan".into(), "can shu".into()],
        };
        let c_benji_host = Candidate {
            stable_id: 202,
            term: "本机客户端参数".into(),
            pinyin: "ben ji ke hu duan can shu".into(),
            weight: 10.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 7,
                total_syllables: 7,
            },
            terms: vec!["本机".into(), "客户端".into(), "参数".into()],
            term_pinyin: vec!["ben ji".into(), "ke hu duan".into(), "can shu".into()],
        };
        let c_benji_season_ro = Candidate {
            stable_id: 203,
            term: "本季客户端参数".into(),
            pinyin: "ben ji ke hu duan can shu".into(),
            weight: 9.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::RecallOnly,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 7,
                total_syllables: 7,
            },
            terms: vec!["本季".into(), "客户端".into(), "参数".into()],
            term_pinyin: vec!["ben ji".into(), "ke hu duan".into(), "can shu".into()],
        };

        let base = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "benjikehuduancanshu".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![
                c_benji_grade.clone(),
                c_benji_host.clone(),
                c_benji_season_ro.clone(),
            ],
        };
        let rows = vec![
            (c_benji_grade.clone(), "benjikehuduancanshu".len()),
            (c_benji_host.clone(), "benjikehuduancanshu".len()),
            (c_benji_season_ro.clone(), "benjikehuduancanshu".len()),
        ];

        let mk_ranked = |cand: &Candidate, rank: Option<usize>| RankedCandidate {
            candidate: cand.clone(),
            source: CandidateSource::Primary,
            primary_rank: rank,
            lexical_score: 0.0,
            char_lp: 0.0,
            unknown_chars: false,
            covered_syllables: cand.lexical_coverage.covered_syllables,
            stage1_score: 0.0,
            struct_bonus: 0.0,
            neural_score: 0.0,
            neural_evaluated: false,
            neural_closure: None,
            neural_eos: None,
            neural_closure_bonus: 0.0,
            user_score: 0.0,
            subword_user_score: 0.0,
            final_score: 0.0,
            is_personal: false,
            has_whole_entry: false,
            chimera_penalized: false,
            spoken_total_bonus: 0.0,
        };
        let ranked_pool = vec![
            mk_ranked(&c_benji_grade, Some(0)),
            mk_ranked(&c_benji_host, Some(1)),
            mk_ranked(&c_benji_season_ro, Some(2)),
        ];

        let id_host = ime_lexicon::stable_candidate_id("本机", "ben ji");
        let id_grade = ime_lexicon::stable_candidate_id("本级", "ben ji");
        let id_season = ime_lexicon::stable_candidate_id("本季", "ben ji");
        let hints = Stage1Hints::default();

        // Guardrail 1: Cold-start zero-drift (empty UserData == None).
        let empty_ud = ime_user_data::UserData::default();
        let req_none = base_request(&lex, &lm, &personal, "benjikehuduancanshu", &base, &rows);
        let mut req_empty = base_request(&lex, &lm, &personal, "benjikehuduancanshu", &base, &rows);
        req_empty.user_data = Some(&empty_ud);
        req_empty.time_bucket = 100;
        assert_eq!(
            compute_bounded_subword_scores(&req_empty, &ranked_pool, 7, false, &hints),
            vec![0.0, 0.0, 0.0]
        );
        let out_none = rank_and_format(req_none).unwrap();
        let out_empty = rank_and_format(req_empty).unwrap();
        assert_eq!(out_none[0].0.term, out_empty[0].0.term);
        assert_eq!(out_none[0].0.term, "本级客户端参数", "cold-start baseline starts at 本级");

        // Guardrail 2: Single-slip immunity (1 choice in M3a OR M3b strictly == 0.000).
        let mut ud_one_slip = ime_user_data::UserData::default();
        ud_one_slip.record_subword_choice(id_host, 100, false);
        let mut req_slip = base_request(&lex, &lm, &personal, "benjikehuduancanshu", &base, &rows);
        req_slip.user_data = Some(&ud_one_slip);
        req_slip.time_bucket = 100;
        assert_eq!(
            compute_bounded_subword_scores(&req_slip, &ranked_pool, 7, false, &hints),
            vec![0.0, 0.0, 0.0],
            "single M3b slip must yield 0.000"
        );
        let mut ud_one_m3a = ime_user_data::UserData::default();
        ud_one_m3a.record_candidate_choice(id_host, true, 100, false);
        let mut req_slip_m3a =
            base_request(&lex, &lm, &personal, "benjikehuduancanshu", &base, &rows);
        req_slip_m3a.user_data = Some(&ud_one_m3a);
        req_slip_m3a.time_bucket = 100;
        assert_eq!(
            compute_bounded_subword_scores(&req_slip_m3a, &ranked_pool, 7, false, &hints),
            vec![0.0, 0.0, 0.0],
            "single M3a slip must yield 0.000"
        );

        // Guardrail 2b + 6: 2 deliberate choices activate bounded boost on Trusted `本机`
        // and flip near-tie same-frame rival, while RecallOnly `本季` remains 0.0 even with 10 clicks.
        let mut ud_two = ime_user_data::UserData::default();
        ud_two.record_subword_choice(id_host, 100, false);
        ud_two.record_subword_choice(id_host, 100, false);
        for _ in 0..10 {
            ud_two.record_subword_choice(id_season, 100, false);
        }
        let mut req_two = base_request(&lex, &lm, &personal, "benjikehuduancanshu", &base, &rows);
        req_two.user_data = Some(&ud_two);
        req_two.time_bucket = 100;
        let scores_two = compute_bounded_subword_scores(&req_two, &ranked_pool, 7, false, &hints);
        assert_eq!(scores_two[0], 0.0);
        assert!(
            (scores_two[1] - 0.55 * (2.8_f32).ln()).abs() < 1e-4,
            "expected ~0.566 on 2 choices, got {}",
            scores_two[1]
        );
        assert_eq!(scores_two[2], 0.0, "RecallOnly 2-char word must never be boosted");
        let out_two = rank_and_format(req_two).unwrap();
        assert_eq!(
            out_two[0].0.term, "本机客户端参数",
            "2 deliberate subword choices should promote near-tie same-frame 本机客户端参数"
        );

        // Guardrail 4: Dual-high-freq anti-oscillation (`6 vs 5` -> 0.000 for both).
        let mut ud_dual = ime_user_data::UserData::default();
        for _ in 0..6 {
            ud_dual.record_candidate_choice(id_host, true, 100, false);
        }
        for _ in 0..5 {
            ud_dual.record_candidate_choice(id_grade, true, 100, false);
        }
        let mut req_dual =
            base_request(&lex, &lm, &personal, "benjikehuduancanshu", &base, &rows);
        req_dual.user_data = Some(&ud_dual);
        req_dual.time_bucket = 100;
        assert_eq!(
            compute_bounded_subword_scores(&req_dual, &ranked_pool, 7, false, &hints),
            vec![0.0, 0.0, 0.0],
            "dual high-freq 6 vs 5 must zero out to prevent oscillation"
        );

        // Guardrail 5: Strong counter-context un-overridable even after 20x learning of `本机`.
        let mut ud_heavy = ime_user_data::UserData::default();
        for _ in 0..20 {
            ud_heavy.record_subword_choice(id_host, 100, false);
            ud_heavy.record_candidate_choice(id_host, false, 100, false);
        }
        let c_gov_grade = mk_sent(301, "本级", LexiconLayerRole::Trusted, ("人民政府", "ren min zheng fu"));
        let c_gov_host = mk_sent(302, "本机", LexiconLayerRole::Trusted, ("人民政府", "ren min zheng fu"));
        let base_gov = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "benjirenminzhengfu".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_gov_grade.clone(), c_gov_host.clone()],
        };
        let rows_gov = vec![
            (c_gov_grade.clone(), "benjirenminzhengfu".len()),
            (c_gov_host.clone(), "benjirenminzhengfu".len()),
        ];
        let mut req_gov = base_request(&lex, &lm, &personal, "benjirenminzhengfu", &base_gov, &rows_gov);
        req_gov.context = "上报";
        req_gov.user_data = Some(&ud_heavy);
        req_gov.time_bucket = 100;
        let gov_ranked = vec![mk_ranked(&c_gov_grade, Some(0)), mk_ranked(&c_gov_host, Some(1))];
        let gov_scores = compute_bounded_subword_scores(&req_gov, &gov_ranked, 6, false, &hints);
        assert!(
            (gov_scores[1] - req_gov.weights.subword_slot_cap).abs() < 1e-4,
            "20x learning must stay strictly capped at subword_slot_cap=0.95, got {}",
            gov_scores[1]
        );
        let out_gov = rank_and_format(req_gov).unwrap();
        assert_eq!(
            out_gov[0].0.term, "本级人民政府",
            "20x learning of 本机 must NEVER overturn strong counter-context 上报+本级人民政府"
        );

        // Android / no-neural static threshold check (A7): with `neural: None` and `user_data: None`,
        // `same_frame_rival_margin` must NOT relax static promotion_margin.
        let mut c0 = mk_ranked(&c_benji_grade, Some(0));
        let mut c1 = mk_ranked(&c_benji_host, Some(1));
        c0.final_score = -10.0;
        c1.final_score = -9.0; // +1.00 lead: above same_frame_rival_margin (0.85) but below promotion_margin (1.6)
        c0.neural_score = 0.0;
        c1.neural_score = 0.0; // Android neural=None
        let req_android = base_request(&lex, &lm, &personal, "benjikehuduancanshu", &base, &rows);
        let picked = select_top_candidate_with_soft_carry_and_hints(
            &req_android,
            &[c0, c1],
            &HashMap::new(),
            "",
            false,
            0.0,
            7,
            &StructuredContextSlots::default(),
            &hints,
        );
        assert_eq!(
            picked, 0,
            "without neural confirmation (Android neural=None) or subword personalization, +1.00 lead must not flip rank0"
        );

        // Differing 3-syllable slot with a shared 2-char slot must NOT trigger the 0.25
        // subword_user_delta relaxation even if `subword_user_delta > 0.25`.
        let mut c3_a = mk_ranked(&c_benji_host, Some(0));
        let mut c3_b = mk_ranked(&c_benji_host, Some(1));
        c3_a.candidate.term = "本机客户端参数".into();
        c3_a.candidate.terms = vec!["本机".into(), "客户端".into(), "参数".into()];
        c3_b.candidate.term = "本机客护端参数".into();
        c3_b.candidate.terms = vec!["本机".into(), "客护端".into(), "参数".into()];
        c3_a.final_score = -10.0;
        c3_b.final_score = -9.5; // +0.50 lead: would flip under 0.25 margin, must NOT flip under 1.60
        c3_a.subword_user_score = 0.0;
        c3_b.subword_user_score = 0.55;
        let picked_3syl = select_top_candidate_with_soft_carry_and_hints(
            &req_android,
            &[c3_a, c3_b],
            &HashMap::new(),
            "",
            false,
            0.0,
            7,
            &StructuredContextSlots::default(),
            &hints,
        );
        assert_eq!(
            picked_3syl, 0,
            "3-syllable differing slot must not relax promotion margin via 2-char subword_user_delta"
        );
    }

    #[test]
    fn batch1_right_boundary_closure_routing_anti_modal_hijack_and_stage3_rank0_retention() {
        // 1. Right-boundary closure mode routing matches training-time boundary rules.
        assert_eq!(neural_closure_mode(""), NeuralClosureMode::EosOrSep);
        assert_eq!(neural_closure_mode("   \t\u{3000}"), NeuralClosureMode::EosOrSep);
        assert_eq!(neural_closure_mode("。"), NeuralClosureMode::Eos);
        assert_eq!(neural_closure_mode(" ？"), NeuralClosureMode::Eos);
        assert_eq!(neural_closure_mode("\n"), NeuralClosureMode::Eos);
        assert_eq!(neural_closure_mode("，后续"), NeuralClosureMode::Sep);
        assert_eq!(neural_closure_mode("：说明"), NeuralClosureMode::Sep);
        assert_eq!(neural_closure_mode("”"), NeuralClosureMode::Sep);
        assert_eq!(neural_closure_mode("\"，行吗"), NeuralClosureMode::Sep);
        assert_eq!(neural_closure_mode("（明天上线）"), NeuralClosureMode::Sep);
        assert_eq!(neural_closure_mode("问题解决"), NeuralClosureMode::None);
        assert_eq!(neural_closure_mode(" 问题解决"), NeuralClosureMode::None);
        assert_eq!(neural_closure_mode("API改一下"), NeuralClosureMode::None);
        assert_eq!(neural_closure_mode(" API改一下"), NeuralClosureMode::None);
        assert_eq!(neural_closure_mode("100个"), NeuralClosureMode::None);
        assert_eq!(neural_closure_mode("《规范》改一下"), NeuralClosureMode::None);
        assert_eq!(neural_closure_mode("“接口”改一下"), NeuralClosureMode::None);
        assert_eq!(neural_closure_mode("`API`改一下"), NeuralClosureMode::None);
        assert_eq!(neural_closure_mode("\"API\"改一下"), NeuralClosureMode::None);
        assert_eq!(neural_closure_mode(" 'test'"), NeuralClosureMode::None);

        // 2. Prefix-sharing helper edge cases (UTF-8 Han, k=0, equal strings, short strings).
        assert!(shares_n_minus_k_char_prefix("这里不能选用词", "这里不能选用此", 1));
        assert!(!shares_n_minus_k_char_prefix("这里不能选用词", "这里不能选用词", 1));
        assert!(!shares_n_minus_k_char_prefix("这里不能选用词", "这里不能选用此", 0));
        assert!(shares_n_minus_k_char_prefix("按这个步骤改吧", "按这个步骤该把", 2));
        assert!(!shares_n_minus_k_char_prefix("词", "此", 1));

        let (lex, lm) = test_lexicon_and_lm();
        let personal = HashSet::new();
        let hints = Stage1Hints::default();

        let mk_rc = |id: u64,
                     term: &str,
                     pinyin: &str,
                     terms: &[&str],
                     term_pinyin: &[&str],
                     cov: usize,
                     rank: Option<usize>,
                     source: CandidateSource| {
            let cand = Candidate {
                stable_id: id,
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight: 1000.0,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: cov,
                    total_syllables: pinyin.split_ascii_whitespace().count(),
                },
                terms: terms.iter().map(|s| (*s).to_owned()).collect(),
                term_pinyin: term_pinyin.iter().map(|s| (*s).to_owned()).collect(),
            };
            RankedCandidate {
                candidate: cand,
                source,
                primary_rank: rank,
                lexical_score: 0.0,
                char_lp: -20.0,
                unknown_chars: false,
                covered_syllables: cov,
                stage1_score: -10.0,
                struct_bonus: 0.0,
                neural_score: -30.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
                subword_user_score: 0.0,
                final_score: -10.0,
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
                spoken_total_bonus: 0.0,
            }
        };

        // 3. Catastrophic tail closure (`lse=-5.60`, `Δlse=+3.78`) relaxes promotion margin for
        //    same `n-1` prefix sibling (`这里不能选用此` vs `这里不能选用词`).
        let mut r0_ci = mk_rc(
            1,
            "这里不能选用此",
            "zhe li bu neng xuan yong ci",
            &["这里", "不能", "选用", "此"],
            &["zhe li", "bu neng", "xuan yong", "ci"],
            6,
            Some(0),
            CandidateSource::Primary,
        );
        let mut r1_ci = mk_rc(
            2,
            "这里不能选用词",
            "zhe li bu neng xuan yong ci",
            &["这里", "不能", "选用", "词"],
            &["zhe li", "bu neng", "xuan yong", "ci"],
            6,
            None,
            CandidateSource::Substitution,
        );
        r0_ci.neural_score = -40.0;
        r0_ci.neural_closure = Some(-5.60);
        r0_ci.neural_eos = Some(-6.74);
        r0_ci.final_score = -40.88;
        r1_ci.neural_score = -38.0;
        r1_ci.neural_closure = Some(-1.82);
        r1_ci.neural_eos = Some(-3.47);
        r1_ci.final_score = -40.78; // +0.10 lead clears 0.05 catastrophic-tail margin
        let base_ci = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "zhelibunengxuanyongci".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![r0_ci.candidate.clone()],
        };
        let rows_ci = vec![(r0_ci.candidate.clone(), "zhelibunengxuanyongci".len())];
        let req_ci = base_request(&lex, &lm, &personal, "zhelibunengxuanyongci", &base_ci, &rows_ci);
        let picked_ci = select_top_candidate_with_soft_carry_and_hints(
            &req_ci,
            &[r0_ci, r1_ci],
            &HashMap::new(),
            "",
            false,
            0.0,
            7,
            &StructuredContextSlots::default(),
            &hints,
        );
        assert_eq!(picked_ci, 1, "catastrophic tail closure must promote 这里不能选用词");

        // 4. Modal rescue over non-closing 2-char glue (`按这个步骤该把` vs `按这个步骤改吧`)
        //    succeeds even when `按这个步骤改吧` came from Guided/Substitution (consistent `dominates_primary`).
        let mut r0_ba = mk_rc(
            3,
            "按这个步骤该把",
            "an zhe ge bu zhou gai ba",
            &["按", "这个", "步骤", "该把"],
            &["an", "zhe ge", "bu zhou", "gai ba"],
            6,
            Some(0),
            CandidateSource::Primary,
        );
        let mut r1_ba = mk_rc(
            4,
            "按这个步骤改吧",
            "an zhe ge bu zhou gai ba",
            &["按", "这个", "步骤", "改", "吧"],
            &["an", "zhe ge", "bu zhou", "gai", "ba"],
            4,
            None,
            CandidateSource::Guided,
        );
        r0_ba.neural_score = -34.0;
        r0_ba.neural_closure = Some(-3.18);
        r0_ba.neural_eos = Some(-6.59);
        r0_ba.neural_closure_bonus = -1.70;
        r0_ba.final_score = -35.50;
        r1_ba.neural_score = -31.5;
        r1_ba.neural_closure = Some(-0.05);
        r1_ba.neural_eos = Some(-0.56);
        r1_ba.neural_closure_bonus = 0.0;
        r1_ba.final_score = -34.80; // +0.70 lead clears 0.35 modal rescue margin & dominates_primary
        let base_ba = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "anzhegebuzhougaiba".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![r0_ba.candidate.clone()],
        };
        let rows_ba = vec![(r0_ba.candidate.clone(), "anzhegebuzhougaiba".len())];
        let req_ba = base_request(&lex, &lm, &personal, "anzhegebuzhougaiba", &base_ba, &rows_ba);
        let picked_ba = select_top_candidate_with_soft_carry_and_hints(
            &req_ba,
            &[r0_ba, r1_ba],
            &HashMap::new(),
            "",
            false,
            0.0,
            7,
            &StructuredContextSlots::default(),
            &hints,
        );
        assert_eq!(picked_ba, 1, "non-closing 该把 tail must yield to 改吧");

        // 5. Anti-modal-hijack guard: modal clitic (`看待|吗`) MUST NOT hijack healthy Trusted
        //    multi-char tail (`看|代码`) purely via modal closure inflation.
        let mut r0_dm = mk_rc(
            5,
            "看代码",
            "kan dai ma",
            &["看", "代码"],
            &["kan", "dai ma"],
            2,
            Some(0),
            CandidateSource::Primary,
        );
        let mut r1_dm = mk_rc(
            6,
            "看待吗",
            "kan dai ma",
            &["看待", "吗"],
            &["kan dai", "ma"],
            2,
            Some(1),
            CandidateSource::Primary,
        );
        r0_dm.neural_score = -19.5;
        r0_dm.neural_closure = Some(-2.78); // healthy multi-char word (> -3.0)
        r0_dm.neural_eos = Some(-4.62); // healthy eos (> -5.5)
        r0_dm.neural_closure_bonus = -1.60;
        r0_dm.final_score = -20.0;
        r1_dm.neural_score = -19.0;
        r1_dm.neural_closure = Some(-0.24);
        r1_dm.neural_eos = Some(-1.78);
        r1_dm.neural_closure_bonus = 0.0;
        r1_dm.final_score = -18.2; // +1.80 lead ONLY because of +1.84 closure advantage!
        let base_dm = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "kandaima".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![r0_dm.candidate.clone(), r1_dm.candidate.clone()],
        };
        let rows_dm = vec![
            (r0_dm.candidate.clone(), "kandaima".len()),
            (r1_dm.candidate.clone(), "kandaima".len()),
        ];
        let req_dm = base_request(&lex, &lm, &personal, "kandaima", &base_dm, &rows_dm);
        let picked_dm = select_top_candidate_with_soft_carry_and_hints(
            &req_dm,
            &[r0_dm, r1_dm],
            &HashMap::new(),
            "",
            false,
            0.0,
            3,
            &StructuredContextSlots::default(),
            &hints,
        );
        assert_eq!(
            picked_dm, 0,
            "modal clitic 看待吗 must NEVER hijack healthy Trusted multi-char tail 看代码 via closure"
        );

        // 6. Same multi-char final term guard (`任务|效果` vs `人无|效果`): closure noise must not
        //    overthrow rank0 when both end in the exact same multi-char term.
        let mut r0_rw = mk_rc(
            7,
            "任务效果",
            "ren wu xiao guo",
            &["任务", "效果"],
            &["ren wu", "xiao guo"],
            4,
            Some(0),
            CandidateSource::Primary,
        );
        let mut r1_rw = mk_rc(
            8,
            "人无效果",
            "ren wu xiao guo",
            &["人无", "效果"],
            &["ren wu", "xiao guo"],
            4,
            Some(1),
            CandidateSource::Primary,
        );
        r0_rw.neural_closure = Some(-3.20);
        r0_rw.neural_closure_bonus = -1.80;
        r0_rw.final_score = -20.0;
        r1_rw.neural_closure = Some(-1.40);
        r1_rw.neural_closure_bonus = 0.0;
        r1_rw.final_score = -18.3; // +1.70 lead ONLY from closure noise on identical tail 效果
        let base_rw = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "renwuxiaoguo".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![r0_rw.candidate.clone(), r1_rw.candidate.clone()],
        };
        let rows_rw = vec![
            (r0_rw.candidate.clone(), "renwuxiaoguo".len()),
            (r1_rw.candidate.clone(), "renwuxiaoguo".len()),
        ];
        let req_rw = base_request(&lex, &lm, &personal, "renwuxiaoguo", &base_rw, &rows_rw);
        let picked_rw = select_top_candidate_with_soft_carry_and_hints(
            &req_rw,
            &[r0_rw.clone(), r1_rw.clone()],
            &HashMap::new(),
            "",
            false,
            0.0,
            4,
            &StructuredContextSlots::default(),
            &hints,
        );
        assert_eq!(
            picked_rw, 0,
            "closure noise on identical multi-char tail 效果 must not flip 任务效果 -> 人无效果"
        );

        // 6b. Same structural-particle final char (`挑大梁|了` vs `挑|打量了`): closure noise on
        //     identical trailing `'了'` must not flip earlier words.
        let mut r0_tdl = mk_rc(
            9,
            "果然出来挑大梁了",
            "guo ran chu lai tiao da liang le",
            &["果然", "出来", "挑大梁", "了"],
            &["guo ran", "chu lai", "tiao da liang", "le"],
            7,
            Some(0),
            CandidateSource::Primary,
        );
        let mut r1_tdl = mk_rc(
            10,
            "果然出来挑打量了",
            "guo ran chu lai tiao da liang le",
            &["果然", "出来", "挑", "打量了"],
            &["guo ran", "chu lai", "tiao", "da liang le"],
            7,
            None,
            CandidateSource::Guided,
        );
        r0_tdl.neural_closure = Some(-2.40);
        r0_tdl.neural_closure_bonus = -0.50;
        r0_tdl.final_score = -47.93;
        r1_tdl.neural_closure = Some(-1.40);
        r1_tdl.neural_closure_bonus = 0.0;
        r1_tdl.final_score = -47.50; // +0.43 lead purely from +0.575 closure delta on shared tail 了
        let base_tdl = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "guoranchulaitiaodaliangle".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![r0_tdl.candidate.clone()],
        };
        let rows_tdl = vec![(r0_tdl.candidate.clone(), "guoranchulaitiaodaliangle".len())];
        let req_tdl = base_request(&lex, &lm, &personal, "guoranchulaitiaodaliangle", &base_tdl, &rows_tdl);
        let picked_tdl = select_top_candidate_with_soft_carry_and_hints(
            &req_tdl,
            &[r0_tdl, r1_tdl],
            &HashMap::new(),
            "",
            false,
            0.0,
            8,
            &StructuredContextSlots::default(),
            &hints,
        );
        assert_eq!(
            picked_tdl, 0,
            "closure noise on shared trailing particle 了 must not flip 果然出来挑大梁了 -> 果然出来挑打量了"
        );

        // 6c. Chimera rank0 anti-shield: closure bias must not let a chimera-flagged rank0
        //     (`拔丝地瓜能拉斯`, chi=true) defeat a clean sibling (`拔丝地瓜能拉丝`, chi=false) that
        //     decisively wins on both neural prefix and closure-free total score.
        let mut r0_bs = mk_rc(
            11,
            "拔丝地瓜能拉斯",
            "ba si di gua neng la si",
            &["拔丝地瓜", "能拉", "斯"],
            &["ba si di gua", "neng la", "si"],
            6,
            Some(0),
            CandidateSource::Primary,
        );
        let mut r1_bs = mk_rc(
            12,
            "拔丝地瓜能拉丝",
            "ba si di gua neng la si",
            &["拔丝地瓜", "能拉", "丝"],
            &["ba si di gua", "neng la", "si"],
            6,
            Some(1),
            CandidateSource::Primary,
        );
        r0_bs.chimera_penalized = true;
        r0_bs.neural_score = -48.91;
        r0_bs.neural_closure = Some(-1.42);
        r0_bs.neural_eos = Some(-2.08);
        r0_bs.neural_closure_bonus = -0.03;
        r0_bs.final_score = -54.23;
        r1_bs.chimera_penalized = false;
        r1_bs.neural_score = -49.79; // prefix=-45.62 (+3.26 better than r0 prefix -48.88!)
        r1_bs.neural_closure = Some(-4.09);
        r1_bs.neural_eos = Some(-4.34);
        r1_bs.neural_closure_bonus = -4.17;
        r1_bs.final_score = -57.55; // no-closure final = -52.75 (+1.45 better than r0 -54.20!)
        let base_bs = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "basidiguanenglasi".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![r0_bs.candidate.clone(), r1_bs.candidate.clone()],
        };
        let rows_bs = vec![
            (r0_bs.candidate.clone(), "basidiguanenglasi".len()),
            (r1_bs.candidate.clone(), "basidiguanenglasi".len()),
        ];
        let req_bs = base_request(&lex, &lm, &personal, "basidiguanenglasi", &base_bs, &rows_bs);
        let picked_bs = select_top_candidate_with_soft_carry_and_hints(
            &req_bs,
            &[r0_bs, r1_bs],
            &HashMap::new(),
            "刚出锅的时候，",
            false,
            1.0,
            7,
            &StructuredContextSlots::default(),
            &hints,
        );
        assert_eq!(
            picked_bs, 1,
            "closure noise on chimera rank0 拔丝地瓜能拉斯 must not block clean prefix winner 拔丝地瓜能拉丝"
        );

        // 7. Stage 3 retains a clean full-coverage displaced Decoded rank0 within 10.5 nats.
        let mut displaced_r0 = r0_rw;
        let mut winning_r1 = r1_rw;
        displaced_r0.final_score = -28.0; // 8.0 nats behind top (> fallback_window 6.0, <= 10.5)
        winning_r1.final_score = -20.0;
        let win = stage3_format_window(
            &req_rw,
            vec![displaced_r0, winning_r1],
            &HashMap::new(),
            1,
            4,
        )
        .expect("stage3_format_window");
        assert!(
            win.iter().any(|(c, _)| c.term == "任务效果"),
            "Stage 3 must retain clean full-coverage displaced rank0 within 10.5 nats, got {:?}",
            win.iter().map(|(c, _)| c.term.as_str()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn batch1_audit_fixes_tail_sib_plan_floor_sep_scale_soft_nw_and_tail_symmetry() {
        let mk_rc = |id: u64,
                     term: &str,
                     pinyin: &str,
                     terms: &[&str],
                     term_pinyin: &[&str],
                     cov: usize,
                     rank: Option<usize>,
                     source: CandidateSource,
                     s1: f32| {
            RankedCandidate {
                candidate: Candidate {
                    stable_id: id,
                    term: term.to_owned(),
                    pinyin: pinyin.to_owned(),
                    weight: 1000.0,
                    score_kind: CandidateScoreKind::DecoderLogScore,
                    source_role: LexiconLayerRole::Trusted,
                    lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                        covered_syllables: cov,
                        total_syllables: pinyin.split_ascii_whitespace().count(),
                    },
                    terms: terms.iter().map(|s| (*s).to_owned()).collect(),
                    term_pinyin: term_pinyin.iter().map(|s| (*s).to_owned()).collect(),
                },
                source,
                primary_rank: rank,
                lexical_score: 20.0,
                char_lp: -25.0,
                unknown_chars: false,
                covered_syllables: cov,
                stage1_score: s1,
                struct_bonus: 0.0,
                neural_score: -30.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
                subword_user_score: 0.0,
                final_score: -10.0,
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
                spoken_total_bonus: 0.0,
            }
        };

        // 1. All-shared-(n-1)-prefix candidate pool: `plan_neural_tree_candidates` must NOT return
        //    `None` before collecting `tail_sibs`, and `compute_neural_floor` must fall back to
        //    the minimum across all `accepted` scores when `base_chosen_len < 2` or `< 2` base
        //    candidates fit under `edge_budget`.
        #[cfg(feature = "ort")]
        {
            let tail_pool: Vec<RankedCandidate> = ["此", "词", "次", "刺", "辞", "瓷"]
                .iter()
                .enumerate()
                .map(|(i, ch)| {
                    mk_rc(
                        100 + i as u64,
                        &format!("这里不能选用{ch}"),
                        "zhe li bu neng xuan yong ci",
                        &["这", "里不能", "选用", ch],
                        &["zhe", "li bu neng", "xuan yong", "ci"],
                        5,
                        (i == 0).then_some(0),
                        if i == 0 {
                            CandidateSource::Primary
                        } else {
                            CandidateSource::Substitution
                        },
                        6.0 - i as f32 * 0.5,
                    )
                })
                .collect();
            let order: Vec<usize> = (0..tail_pool.len()).collect();
            let plan = plan_neural_tree_candidates(
                "",
                &tail_pool,
                &order,
                8,
                7,
                &Stage1Hints::default(),
            )
            .expect("all-shared-(n-1)-prefix pool must produce a neural tree plan");
            assert_eq!(plan.base_chosen_len, 1);
            assert_eq!(plan.eval_order, vec![0, 1, 2, 3, 4]);
            // Suppose rank0 (idx=0) scored -20.0 (highest) while tail_sibs scored lower (-35.0..-25.0).
            // Floor must be -35.0 (min across accepted), NEVER -20.0 (scores[chosen[0]]).
            let floor_all_shared = compute_neural_floor(
                &[0, 1, 2, 3, 4],
                &[-20.0, -25.0, -30.0, -35.0, -28.0],
                &plan.base_set,
                plan.base_chosen_len,
            );
            assert!((floor_all_shared - (-35.0)).abs() < 1e-6);

            // When `base_chosen_len == 2` (`base_set = {0, 5}`), if `edge_budget` drops idx=5 leaving
            // only 1 base element in `accepted = [0, 1, 2]`, floor must still fall back to min(accepted).
            let base_set_2: HashSet<usize> = [0, 5].into_iter().collect();
            assert!(
                (compute_neural_floor(&[0, 1, 2], &[-18.0, -22.0, -29.0], &base_set_2, 2) - (-29.0))
                    .abs()
                    < 1e-6
            );
            // When BOTH base elements {0, 5} ARE accepted, standard `base_floor` applies (min over {0, 5}).
            assert!(
                (compute_neural_floor(&[0, 1, 5], &[-18.0, -40.0, -24.0], &base_set_2, 2) - (-24.0))
                    .abs()
                    < 1e-6
            );

            // Fallback when all competing (n-1)-prefix siblings have wide stage1 gap (> 14 nats):
            // neural evaluation still runs instead of returning None.
            let wide_gap_pool = vec![
                mk_rc(
                    200,
                    "这里不能选用此",
                    "zhe li bu neng xuan yong ci",
                    &["这", "里不能", "选用", "此"],
                    &["zhe", "li bu neng", "xuan yong", "ci"],
                    5,
                    Some(0),
                    CandidateSource::Primary,
                    10.0,
                ),
                mk_rc(
                    201,
                    "这里不能选用词",
                    "zhe li bu neng xuan yong ci",
                    &["这", "里不能", "选用", "词"],
                    &["zhe", "li bu neng", "xuan yong", "ci"],
                    5,
                    None,
                    CandidateSource::Substitution,
                    -10.0, // 20 nats behind s1_top (> 14.0)
                ),
            ];
            let wide_plan = plan_neural_tree_candidates(
                "",
                &wide_gap_pool,
                &[0, 1],
                8,
                7,
                &Stage1Hints::default(),
            )
            .expect("wide-gap all-shared-(n-1)-prefix pool must fall back instead of skipping neural");
            assert_eq!(wide_plan.eval_order, vec![0, 1]);
        }

        // 2. `decoded_single_tail_closure_scale` mode parity with `lm_eos_closure_bonus`:
        //    In `Sep` mode, `lm_eos_closure_bonus` is inactive, so `has_char_eos == true` MUST keep
        //    the full `1.55` scale instead of dropping to `1.00`.
        assert_eq!(
            decoded_single_tail_closure_scale(3, true, NeuralClosureMode::Eos),
            DECODED_CLOSURE_SCALE_SINGLE_TAIL_SHORT
        );
        assert_eq!(
            decoded_single_tail_closure_scale(7, false, NeuralClosureMode::Eos),
            DECODED_CLOSURE_SCALE_SINGLE_TAIL_NO_LM_EOS
        );
        assert_eq!(
            decoded_single_tail_closure_scale(7, false, NeuralClosureMode::Sep),
            DECODED_CLOSURE_SCALE_SINGLE_TAIL_NO_LM_EOS
        );
        assert_eq!(
            decoded_single_tail_closure_scale(7, true, NeuralClosureMode::Eos),
            DECODED_CLOSURE_SCALE_SINGLE_TAIL_WITH_LM_EOS
        );
        assert_eq!(
            decoded_single_tail_closure_scale(7, true, NeuralClosureMode::EosOrSep),
            DECODED_CLOSURE_SCALE_SINGLE_TAIL_WITH_LM_EOS
        );
        assert_eq!(
            decoded_single_tail_closure_scale(7, true, NeuralClosureMode::Sep),
            DECODED_CLOSURE_SCALE_SINGLE_TAIL_NO_LM_EOS
        );

        // 3. `shares_last_k_chars` & `same_final_tail` across differing tail segmentations
        //    (`少写了|一个字` vs `烧|写了一个|字`): closure noise must not flip earlier words.
        assert!(shares_last_k_chars("少写了一个字", "烧写了一个字", 2));
        assert!(!shares_last_k_chars("去办事", "去半事", 2));
        assert!(!shares_last_k_chars("字", "字", 2));
        assert!(!shares_last_k_chars("少写了一个字", "烧写了一个字", 0));

        let (lex, lm) = test_lexicon_and_lm();
        let personal = HashSet::new();
        let mut r0_zi = mk_rc(
            300,
            "少写了一个字",
            "shao xie le yi ge zi",
            &["少写了", "一个字"],
            &["shao xie le", "yi ge zi"],
            6,
            Some(0),
            CandidateSource::Primary,
            5.0,
        );
        let mut r1_zi = mk_rc(
            301,
            "烧写了一个字",
            "shao xie le yi ge zi",
            &["烧", "写了一个", "字"],
            &["shao", "xie le yi ge", "zi"],
            6,
            Some(1),
            CandidateSource::Primary,
            5.0,
        );
        r0_zi.neural_closure = Some(-3.20);
        r0_zi.neural_closure_bonus = -1.80;
        r0_zi.final_score = -23.0;
        r1_zi.neural_closure = Some(-1.40);
        r1_zi.neural_closure_bonus = 0.0;
        r1_zi.final_score = -21.2; // +1.80 lead ONLY from closure noise on shared suffix "个字"
        let base_zi = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "shaoxieleyigezi".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![r0_zi.candidate.clone(), r1_zi.candidate.clone()],
        };
        let rows_zi = vec![
            (r0_zi.candidate.clone(), "shaoxieleyigezi".len()),
            (r1_zi.candidate.clone(), "shaoxieleyigezi".len()),
        ];
        let req_zi = base_request(&lex, &lm, &personal, "shaoxieleyigezi", &base_zi, &rows_zi);
        let picked_zi = select_top_candidate_with_soft_carry_clause_and_hints(
            &req_zi,
            &[r0_zi.clone(), r1_zi.clone()],
            &HashMap::new(),
            "",
            "",
            false,
            0.0,
            6,
            &StructuredContextSlots::default(),
            &Stage1Hints::default(),
        );
        assert_eq!(
            picked_zi, 0,
            "closure noise on shared 2-char suffix 个字 across different segmentations must not flip 少写了一个字 -> 烧写了一个字"
        );

        // 4. `effective_neural_weight_for_soft_carry` parity between Stage-2 and Stage-2.5:
        //    When `soft_weight = 0.45` and `soft_clause = ""`, effective neural weight MUST stay
        //    unscaled (`1.15`), whereas with non-empty `soft_clause` it scales by `0.45 + 0.55*0.45`.
        let base_nw = req_zi.weights.neural_weight;
        assert!(
            (effective_neural_weight_for_soft_carry(base_nw, "", 0.45) - base_nw).abs() < 1e-6
        );
        let expected_scaled = base_nw * (0.45 + 0.55 * 0.45);
        assert!(
            (effective_neural_weight_for_soft_carry(base_nw, "上一句，", 0.45) - expected_scaled)
                .abs()
                < 1e-6
        );
        // Verify Stage-2.5 unscaling uses the exact Stage-2 `eff_nw`:
        // `lead = 3.20`, `delta_bonus = 1.80`:
        //   - empty `soft_clause` (`eff_nw = 1.15`): `3.20 - 1.15 * 1.80 = 1.13 < 1.60` -> holds rank0 (0)
        //   - non-empty `soft_clause` (`eff_nw = 0.802125`): `3.20 - 0.802125 * 1.80 = 1.756 >= 1.60` -> promotes (1)
        let mut r0_sw = r0_zi;
        let mut r1_sw = r1_zi;
        r0_sw.final_score = -23.0;
        r1_sw.final_score = -19.8; // lead = +3.20
        let picked_empty_clause = select_top_candidate_with_soft_carry_clause_and_hints(
            &req_zi,
            &[r0_sw.clone(), r1_sw.clone()],
            &HashMap::new(),
            "",
            "",
            false,
            0.45,
            6,
            &StructuredContextSlots::default(),
            &Stage1Hints::default(),
        );
        let picked_with_clause = select_top_candidate_with_soft_carry_clause_and_hints(
            &req_zi,
            &[r0_sw, r1_sw],
            &HashMap::new(),
            "",
            "上一句，",
            false,
            0.45,
            6,
            &StructuredContextSlots::default(),
            &Stage1Hints::default(),
        );
        assert_eq!(
            picked_empty_clause, 0,
            "empty soft_clause with soft_weight=0.45 must use unscaled Stage-2 eff_nw"
        );
        assert_eq!(
            picked_with_clause, 1,
            "non-empty soft_clause with soft_weight=0.45 must use scaled Stage-2 eff_nw"
        );

        // 5. Unscored candidate (`neural_closure == None`) sharing the same tail must NOT be
        //    falsely docked by `-eff_nw * rank0.neural_closure_bonus`, and symmetric `promo_order`
        //    must let a shared-tail earlier-word winner overcome negative closure noise that pulled
        //    its raw `final_score` below `rank0.final_score`.
        let mut r0_unscored_guard = mk_rc(
            310,
            "任务效果",
            "ren wu xiao guo",
            &["任务", "效果"],
            &["ren wu", "xiao guo"],
            4,
            Some(0),
            CandidateSource::Primary,
            5.0,
        );
        let mut r1_unscored_cand = mk_rc(
            311,
            "人务效果",
            "ren wu xiao guo",
            &["人务", "效果"],
            &["ren wu", "xiao guo"],
            4,
            Some(1),
            CandidateSource::Primary,
            5.0,
        );
        r0_unscored_guard.neural_closure = Some(-4.0);
        r0_unscored_guard.neural_closure_bonus = -2.5;
        r0_unscored_guard.final_score = -25.0;
        r1_unscored_cand.neural_closure = None; // unscored: received floor, NOT +2.5 closure bonus!
        r1_unscored_cand.neural_closure_bonus = 0.0;
        r1_unscored_cand.final_score = -23.0; // genuine +2.0 lead >= 1.60
        let base_ug = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "renwuxiaoguo".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![
                r0_unscored_guard.candidate.clone(),
                r1_unscored_cand.candidate.clone(),
            ],
        };
        let rows_ug = vec![
            (r0_unscored_guard.candidate.clone(), "renwuxiaoguo".len()),
            (r1_unscored_cand.candidate.clone(), "renwuxiaoguo".len()),
        ];
        let req_ug = base_request(&lex, &lm, &personal, "renwuxiaoguo", &base_ug, &rows_ug);
        let picked_ug = select_top_candidate_with_soft_carry_clause_and_hints(
            &req_ug,
            &[r0_unscored_guard, r1_unscored_cand],
            &HashMap::new(),
            "",
            "",
            false,
            0.0,
            4,
            &StructuredContextSlots::default(),
            &Stage1Hints::default(),
        );
        assert_eq!(
            picked_ug, 1,
            "unscored shared-tail candidate (neural_closure=None) must not be falsely docked by rank0's closure penalty"
        );

        let mut r0_neg_noise = mk_rc(
            312,
            "我有申请了个",
            "wo you shen qing le ge",
            &["我", "有", "申请了", "个"],
            &["wo", "you", "shen qing le", "ge"],
            3,
            Some(0),
            CandidateSource::Primary,
            5.0,
        );
        let mut r1_neg_noise = mk_rc(
            313,
            "我又申请了个",
            "wo you shen qing le ge",
            &["我又", "申请了", "个"],
            &["wo you", "shen qing le", "ge"],
            5,
            Some(1),
            CandidateSource::Primary,
            5.0,
        );
        // Raw final_score of r1 (-33.0) is BELOW r0 (-32.5) solely due to -2.0 closure noise
        // (-2.30 final_score swing) on the identical tail "申请了个". Closure-free lead = +1.80 >= 1.60!
        r0_neg_noise.neural_closure = Some(-3.0);
        r0_neg_noise.neural_closure_bonus = -2.0;
        r0_neg_noise.final_score = -32.5;
        r1_neg_noise.neural_closure = Some(-4.3);
        r1_neg_noise.neural_closure_bonus = -4.0;
        r1_neg_noise.final_score = -33.0;
        let base_nn = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "woyoushenqinglege".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![
                r0_neg_noise.candidate.clone(),
                r1_neg_noise.candidate.clone(),
            ],
        };
        let rows_nn = vec![
            (r0_neg_noise.candidate.clone(), "woyoushenqinglege".len()),
            (r1_neg_noise.candidate.clone(), "woyoushenqinglege".len()),
        ];
        let req_nn = base_request(&lex, &lm, &personal, "woyoushenqinglege", &base_nn, &rows_nn);
        let picked_nn = select_top_candidate_with_soft_carry_clause_and_hints(
            &req_nn,
            &[r0_neg_noise, r1_neg_noise],
            &HashMap::new(),
            "",
            "",
            false,
            0.0,
            6,
            &StructuredContextSlots::default(),
            &Stage1Hints::default(),
        );
        assert_eq!(
            picked_nn, 1,
            "negative closure noise on shared tail 申请了个 must not push winning 我又申请了个 behind rank0 and short-circuit promotion"
        );

        // 6. Crowded `top_k = MAX_NEURAL_CANDIDATES` pool: reserved `tail_sibs` must NEVER be
        //    starved to 0 seats when `chosen` fills 16 non-sibling candidates, and `eval_order.len()`
        //    must stay strictly `<= MAX_NEURAL_CANDIDATES`.
        #[cfg(feature = "ort")]
        {
            let mut crowded_pool = Vec::<RankedCandidate>::new();
            crowded_pool.push(mk_rc(
                400,
                "这里不能选用此",
                "zhe li bu neng xuan yong ci",
                &["这", "里不能", "选用", "此"],
                &["zhe", "li bu neng", "xuan yong", "ci"],
                5,
                Some(0),
                CandidateSource::Primary,
                10.0,
            ));
            // Stage-1 #2 is an (n-1)-prefix tail sibling that gets skipped during `chosen` loop.
            crowded_pool.push(mk_rc(
                401,
                "这里不能选用词",
                "zhe li bu neng xuan yong ci",
                &["这", "里不能", "选用", "词"],
                &["zhe", "li bu neng", "xuan yong", "ci"],
                5,
                Some(1),
                CandidateSource::Primary,
                9.9,
            ));
            // 18 non-sibling candidates with lower stage1 scores that would fill all 16 `chosen` slots.
            let prefixes = [
                "者", "折", "哲", "遮", "浙", "蛰", "锗", "蔗", "摺", "辙", "柘", "赭", "褶",
                "辄", "磔", "鹧", "蜇", "詟",
            ];
            for (k, ch) in prefixes.iter().enumerate() {
                crowded_pool.push(mk_rc(
                    410 + k as u64,
                    &format!("{ch}里不能选用此"),
                    "zhe li bu neng xuan yong ci",
                    &[ch, "里不能", "选用", "此"],
                    &["zhe", "li bu neng", "xuan yong", "ci"],
                    5,
                    None,
                    CandidateSource::Recall,
                    9.0 - k as f32 * 0.1,
                ));
            }
            let order: Vec<usize> = (0..crowded_pool.len()).collect();
            let plan = plan_neural_tree_candidates(
                "",
                &crowded_pool,
                &order,
                MAX_NEURAL_CANDIDATES,
                7,
                &Stage1Hints::default(),
            )
            .expect("crowded pool plan");
            assert!(
                plan.eval_order.len() <= MAX_NEURAL_CANDIDATES,
                "eval_order must respect MAX_NEURAL_CANDIDATES, got {}",
                plan.eval_order.len()
            );
            assert!(
                plan.eval_order.contains(&1),
                "Stage-1 #2 tail sibling (idx=1) must NEVER be starved when chosen fills 16 seats: {:?}",
                plan.eval_order
            );

            // 7. `closure_raw_and_penalty` keeps healthy multi-char nouns well below the hijack
            //    threshold (`lse=-1.60` pays `0.0`), strongly penalizes unclosable multi-char
            //    glue (`eos=-6.56`), and caps extreme single-char fragment outliers
            //    (`lse=-7.98, eos=-9.13`) at `CLOSURE_MAX_PENALTY`.
            let healthy_noun = ime_model_ort::NeuralClosureScore {
                prefix: -30.4,
                first_edge: -3.0,
                eos: -2.02,
                sep: -2.86,
            };
            let (_, noun_pen) = closure_raw_and_penalty(
                NeuralClosureMode::EosOrSep,
                healthy_noun,
                true,
                false,
            );
            assert!(
                noun_pen.abs() < 1e-6,
                "healthy multi-char noun (lse=-1.66 >= -1.85) must pay 0.0 penalty, got {noun_pen}"
            );
            let bad_glue = ime_model_ort::NeuralClosureScore {
                prefix: -30.7,
                first_edge: -3.0,
                eos: -6.56,
                sep: -3.26,
            };
            let (_, glue_pen) =
                closure_raw_and_penalty(NeuralClosureMode::EosOrSep, bad_glue, true, false);
            assert!(
                glue_pen < -2.8,
                "unclosable multi-char glue (该把, eos=-6.56) must still receive strong penalty, got {glue_pen}"
            );
            let extreme_frag = ime_model_ort::NeuralClosureScore {
                prefix: -19.4,
                first_edge: -3.0,
                eos: -9.13,
                sep: -8.33,
            };
            let (_, frag_pen) =
                closure_raw_and_penalty(NeuralClosureMode::EosOrSep, extreme_frag, true, true);
            assert!(
                (frag_pen - CLOSURE_MAX_PENALTY).abs() < 1e-6,
                "extreme single-char fragment outlier must clamp to CLOSURE_MAX_PENALTY ({CLOSURE_MAX_PENALTY}), got {frag_pen}"
            );
        }
    }

    #[test]
    fn batch1_stage1_tail_compensation_anti_fragmentation_and_sep_lm_eos_gating() {
        let entries_no_multi = vec![
            SourceEntry { term: "少写了".into(), pinyin: "shao xie le".into(), weight: 5_500.0 },
            SourceEntry { term: "烧".into(), pinyin: "shao".into(), weight: 235_000.0 },
            SourceEntry { term: "少".into(), pinyin: "shao".into(), weight: 1_940_000.0 },
            SourceEntry { term: "写了一个".into(), pinyin: "xie le yi ge".into(), weight: 18_000.0 },
            SourceEntry { term: "子".into(), pinyin: "zi".into(), weight: 8_600_000.0 },
            SourceEntry { term: "字".into(), pinyin: "zi".into(), weight: 900_000.0 },
        ];
        let mut entries_with_multi = entries_no_multi.clone();
        entries_with_multi.push(SourceEntry {
            term: "一个字".into(),
            pinyin: "yi ge zi".into(),
            weight: 25_000.0,
        });
        let lexicon_no_multi = Lexicon::from_bytes(encode(&entries_no_multi).unwrap()).unwrap();
        let lexicon_with_multi = Lexicon::from_bytes(encode(&entries_with_multi).unwrap()).unwrap();
        let lm_with_eos = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(HybridLmBuildInput {
                words: vec![("<unk>".into(), 1e-6, 0.9), ("<s>".into(), 1e-4, 0.9)],
                chars: vec![
                    ('\0', 1e-6, 0.9),
                    ('\x01', 1e-4, 0.9),
                    ('\x02', 0.05, 0.5), // explicit <eos>
                    ('少', 0.02, 0.5),
                    ('烧', 0.01, 0.5),
                    ('写', 0.02, 0.5),
                    ('了', 0.05, 0.5),
                    ('一', 0.05, 0.5),
                    ('个', 0.05, 0.5),
                    ('字', 0.02, 0.5),
                    ('子', 0.04, 0.5),
                ],
                word_bigrams: vec![],
                word_trigrams: vec![],
                // Give `'字'` a low P(<eos> | 字) = 0.005 (ln = -5.30 < LM_EOS_HEALTHY_CEILING -1.60)
                // so `lm_eos_closure_bonus` is strictly negative in Eos/EosOrSep and 0.0 in Sep.
                char_bigrams: vec![(9, 2, 0.005, 0.5), (10, 2, 0.25, 0.5)],
                char_trigrams: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        assert!(lm_with_eos.has_char_eos());

        let mk_cand = |id: u64, term: &str, terms: &[&str], term_py: &[&str], cov: usize| Candidate {
            stable_id: id,
            term: term.to_owned(),
            pinyin: "shao xie le yi ge zi".into(),
            weight: 1000.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: cov,
                total_syllables: 6,
            },
            terms: terms.iter().map(|s| (*s).to_owned()).collect(),
            term_pinyin: term_py.iter().map(|s| (*s).to_owned()).collect(),
        };
        let c_r0_zi = mk_cand(
            1,
            "少写了一个子",
            &["少", "写了一个", "子"],
            &["shao", "xie le yi ge", "zi"],
            4,
        );
        let c_frag_zi = mk_cand(
            2,
            "烧写了一个字",
            &["烧", "写了一个", "字"],
            &["shao", "xie le yi ge", "zi"],
            4,
        );
        let c_whole_zi = mk_cand(
            3,
            "少写了一个字",
            &["少写了", "一个字"],
            &["shao xie le", "yi ge zi"],
            6,
        );
        let personal = HashSet::new();
        let slots = StructuredContextSlots::default();

        // 1. Without a higher-coverage multi-char tail word and without spoken V...O boost,
        //    `烧|写了一个|字` receives `tail_single_lex_compensation` (~+1.58).
        let run_s1 = |lex: &Lexicon,
                      cands: &[Candidate],
                      rctx: &str,
                      spoken: Option<&dyn crate::spoken_collocations::SpokenCollocationScorer>|
         -> f32 {
            let base = CandidateResolution {
                kind: CandidateResolutionKind::Decoded,
                consumed_input_bytes: "shaoxieleyigezi".len(),
                correction_count: 0,
                correction_cost: 0,
                correction: None,
                candidates: cands.to_vec(),
            };
            let rows: Vec<(Candidate, usize)> = cands
                .iter()
                .cloned()
                .map(|c| (c, "shaoxieleyigezi".len()))
                .collect();
            let mut req = base_request(lex, &lm_with_eos, &personal, "shaoxieleyigezi", &base, &rows);
            req.document_right_context = rctx;
            req.spoken_collocations = spoken;
            let complete_rows: Vec<(usize, &Candidate)> =
                rows.iter().enumerate().map(|(i, (c, _))| (i, c)).collect();
            let (ranked, _, _) = stage1_collect_and_score(
                &req,
                &complete_rows,
                "",
                "",
                0.0,
                false,
                false,
                6,
                &slots,
            )
            .unwrap();
            ranked
                .iter()
                .find(|r| r.candidate.term == "烧写了一个字")
                .unwrap()
                .stage1_score
        };

        // 1a. Verify `lm_eos_closure_bonus` is active in Eos ("。") and EosOrSep (""), and 0.0 in
        //     Sep ("，后续") — matching `decoded_single_tail_closure_scale`'s Sep exemption.
        let s1_sep_no_multi =
            run_s1(&lexicon_no_multi, &[c_r0_zi.clone(), c_frag_zi.clone()], "，后续", None);
        let s1_eos_no_multi =
            run_s1(&lexicon_no_multi, &[c_r0_zi.clone(), c_frag_zi.clone()], "。", None);
        let s1_empty_no_multi =
            run_s1(&lexicon_no_multi, &[c_r0_zi.clone(), c_frag_zi.clone()], "", None);
        let s1_none_no_multi =
            run_s1(&lexicon_no_multi, &[c_r0_zi.clone(), c_frag_zi.clone()], "继续", None);
        // Expected `tail_single_lex_compensation` = 0.70 * ln(8_600_000 / 900_000) ≈ 1.580
        let expected_comp = (TAIL_SINGLE_LEX_DAMP * (8_600_000.0_f32 / 900_000.0_f32).ln()).min(2.2);
        assert!(
            ((s1_sep_no_multi - s1_none_no_multi) - expected_comp).abs() < 1e-3,
            "Sep mode must apply tail_single_lex_compensation ({expected_comp}) and ZERO lm_eos_closure_bonus, got delta={}",
            s1_sep_no_multi - s1_none_no_multi
        );
        assert!(
            s1_eos_no_multi < s1_empty_no_multi && s1_empty_no_multi < s1_sep_no_multi - 0.5,
            "Eos ({s1_eos_no_multi}) < EosOrSep ({s1_empty_no_multi}) < Sep ({s1_sep_no_multi}) must reflect lm_eos_closure_bonus weights"
        );

        // 1b. With higher-coverage multi-char tail word `少写了|一个字` (`cov=6 > 4`) in pool,
        //     `breaks_higher_cov_multi_tail` suppresses the fragmentation subsidy on `烧|写了一个|字`.
        let s1_sep_with_multi = run_s1(
            &lexicon_with_multi,
            &[c_r0_zi.clone(), c_frag_zi.clone(), c_whole_zi],
            "，后续",
            None,
        );
        assert!(
            ((s1_sep_no_multi - s1_sep_with_multi) - expected_comp).abs() < 1e-3,
            "presence of higher-cov multi-char tail 一个字 must suppress tail_single_lex_compensation ({expected_comp}), got drop={}",
            s1_sep_no_multi - s1_sep_with_multi
        );

        // 1c. Positive guard: a higher-coverage competing multi-char tail word with a DIFFERENT
        //     tail surface (e.g. `一个子` vs `一个字`) must NOT suppress `tail_single_lex_compensation`
        //     for a clean single-char tail (`字`).
        let mut entries_diff_multi = entries_no_multi.clone();
        entries_diff_multi.push(SourceEntry {
            term: "一个子".into(),
            pinyin: "yi ge zi".into(),
            weight: 25_000.0,
        });
        let lexicon_diff_multi =
            Lexicon::from_bytes(encode(&entries_diff_multi).unwrap()).unwrap();
        let c_diff_multi = mk_cand(
            4,
            "少写了一个子",
            &["少写了", "一个子"],
            &["shao xie le", "yi ge zi"],
            6,
        );
        let s1_sep_diff_multi = run_s1(
            &lexicon_diff_multi,
            &[c_diff_multi.clone(), c_frag_zi.clone()],
            "，后续",
            None,
        );
        let s1_none_diff_multi = run_s1(
            &lexicon_diff_multi,
            &[c_diff_multi, c_frag_zi.clone()],
            "继续",
            None,
        );
        assert!(
            ((s1_sep_diff_multi - s1_none_diff_multi) - expected_comp).abs() < 1e-3,
            "different-surface multi-char tail 一个子 must NOT suppress tail_single_lex_compensation on 字 (delta={})",
            s1_sep_diff_multi - s1_none_diff_multi
        );

        // 1d. RecallOnly guard: a `RecallOnly` multi-char tail entry (`w = 2_000`) must NOT
        //     suppress `tail_single_lex_compensation` on a legitimate single-char tail (`Trusted` only).
        let mut layered_entries: Vec<ime_lexicon::LayeredSourceEntry> = entries_no_multi
            .iter()
            .cloned()
            .map(|entry| ime_lexicon::LayeredSourceEntry {
                entry,
                role: LexiconLayerRole::Trusted,
            })
            .collect();
        layered_entries.push(ime_lexicon::LayeredSourceEntry {
            entry: SourceEntry {
                term: "一个字".into(),
                pinyin: "yi ge zi".into(),
                weight: 2_000.0,
            },
            role: LexiconLayerRole::RecallOnly,
        });
        let lexicon_recall_only_multi =
            Lexicon::from_bytes(ime_lexicon::encode_layered(&layered_entries).unwrap()).unwrap();
        let c_recall_whole = mk_cand(
            5,
            "少写了一个字",
            &["少写了", "一个字"],
            &["shao xie le", "yi ge zi"],
            6,
        );
        let s1_sep_recall_multi = run_s1(
            &lexicon_recall_only_multi,
            &[c_r0_zi, c_frag_zi.clone(), c_recall_whole.clone()],
            "，后续",
            None,
        );
        let s1_none_recall_multi = run_s1(
            &lexicon_recall_only_multi,
            &[c_frag_zi, c_recall_whole],
            "继续",
            None,
        );
        assert!(
            ((s1_sep_recall_multi - s1_none_recall_multi) - expected_comp).abs() < 1e-3,
            "RecallOnly multi-char tail must NOT suppress tail_single_lex_compensation (delta={})",
            s1_sep_recall_multi - s1_none_recall_multi
        );
    }

    #[test]
    fn b1_right_context_han_head_and_mid_sentence_modal_suppression() {
        // Direct Han and Han immediately inside opening quotes/guillemets (`is_direct_han = true`)
        assert_eq!(
            extract_right_context_han_head("问题解决"),
            Some(("问题解决".to_owned(), true))
        );
        assert_eq!(
            extract_right_context_han_head(" 问题解决后面"),
            Some(("问题解决".to_owned(), true))
        );
        assert_eq!(
            extract_right_context_han_head("《规范》改一下"),
            Some(("规范".to_owned(), true))
        );
        assert_eq!(
            extract_right_context_han_head("“接口”改一下"),
            Some(("接口".to_owned(), true))
        );
        // Leading short inline ASCII/code/quoted span before Han (`is_direct_han = false`)
        assert_eq!(
            extract_right_context_han_head("API改一下"),
            Some(("改一下".to_owned(), false))
        );
        assert_eq!(
            extract_right_context_han_head("API v2 改一下"),
            Some(("改一下".to_owned(), false))
        );
        assert_eq!(
            extract_right_context_han_head("`API`改一下"),
            Some(("改一下".to_owned(), false))
        );
        assert_eq!(
            extract_right_context_han_head("`API v2`改一下"),
            Some(("改一下".to_owned(), false))
        );
        assert_eq!(
            extract_right_context_han_head("\"API\"改一下"),
            Some(("改一下".to_owned(), false))
        );
        // Closing backticks & symmetric quotes must classify as Sep (NOT None) and return None
        for closing_delim in ["`", "`。", "`，下次再说", "\"", "\"。", "\"，下次再说", "'。", "”"] {
            assert_eq!(
                neural_closure_mode(closing_delim),
                NeuralClosureMode::Sep,
                "closing delimiter {closing_delim:?} must classify as Sep, not mid-sentence None"
            );
            assert_eq!(
                extract_right_context_han_head(closing_delim),
                None,
                "closing delimiter {closing_delim:?} must not extract a mid-sentence Han head"
            );
        }
        // Clause-break comma after ASCII must NOT jump across the comma
        assert_eq!(extract_right_context_han_head("API, 改一下"), None);
        // Sentence/clause closing punctuation & empty right context must return None
        for closing in ["", "   ", "。", "，明天上线", "”", "（明天上线）", "；后续"] {
            assert_eq!(
                extract_right_context_han_head(closing),
                None,
                "closing right context {closing:?} must not extract a mid-sentence Han head"
            );
        }

        // Modal frame suppression targets clause-final modal clitics (`吧/吗/呢/啊/呀`) only,
        // leaving aspectual particles (`了/过/着`) untouched.
        let s = |xs: &[&str]| xs.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            mid_sentence_modal_frame_suppression(
                &s(&["按", "这个", "方案", "改", "吧"]),
                &s(&["an", "zhe ge", "fang an", "gai", "ba"])
            ),
            2.0
        );
        assert_eq!(
            mid_sentence_modal_frame_suppression(
                &s(&["不", "知道", "吗"]),
                &s(&["bu", "zhi dao", "ma"])
            ),
            5.0
        );
        assert_eq!(
            mid_sentence_modal_frame_suppression(
                &s(&["按", "这个", "方案", "改", "了"]),
                &s(&["an", "zhe ge", "fang an", "gai", "le"])
            ),
            0.0
        );
        assert_eq!(
            mid_sentence_modal_frame_suppression(
                &s(&["按", "这个", "方案", "该", "把"]),
                &s(&["an", "zhe ge", "fang an", "gai", "ba"])
            ),
            0.0
        );
    }

    #[test]
    fn a1_stage3_retains_strong_2p1_trusted_composition_under_exact_3char_homophone() {
        let entries = vec![
            SourceEntry { term: "充值卡".into(), pinyin: "chong zhi ka".into(), weight: 62_930.0 },
            SourceEntry { term: "充值".into(), pinyin: "chong zhi".into(), weight: 111_790.0 },
            SourceEntry { term: "重置".into(), pinyin: "chong zhi".into(), weight: 46_281.0 },
            SourceEntry { term: "重制".into(), pinyin: "chong zhi".into(), weight: 3_759.0 },
            SourceEntry { term: "卡".into(), pinyin: "ka".into(), weight: 402_256.0 },
            SourceEntry { term: "咖".into(), pinyin: "ka".into(), weight: 75_454.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(HybridLmBuildInput {
                words: vec![
                    ("<unk>".into(), 1e-6, 1.0),
                    ("<s>".into(), 1e-4, 1.0),
                    ("充值卡".into(), 0.005, 0.5),
                    ("重置".into(), 0.005, 0.5),
                    ("卡".into(), 0.010, 0.5),
                ],
                chars: vec![
                    ('\0', 1e-6, 1.0),
                    ('\x01', 1e-4, 1.0),
                    ('充', 0.01, 0.5),
                    ('值', 0.01, 0.5),
                    ('重', 0.01, 0.5),
                    ('置', 0.01, 0.5),
                    ('制', 0.01, 0.5),
                    ('卡', 0.01, 0.5),
                    ('咖', 0.002, 0.5),
                ],
                word_bigrams: vec![],
                word_trigrams: vec![],
                char_bigrams: vec![],
                char_trigrams: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        let personal = HashSet::new();

        let mk_rc = |id: u64, term: &str, terms: &[&str], readings: &[&str], whole: bool, cov: usize, score: f32, pr: Option<usize>| RankedCandidate {
            candidate: Candidate {
                stable_id: id,
                term: term.to_owned(),
                pinyin: "chong zhi ka".into(),
                weight: 1000.0,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: cov,
                    total_syllables: 3,
                },
                terms: terms.iter().map(|s| (*s).to_owned()).collect(),
                term_pinyin: readings.iter().map(|s| (*s).to_owned()).collect(),
            },
            source: CandidateSource::Primary,
            primary_rank: pr,
            lexical_score: score,
            char_lp: -18.0,
            unknown_chars: false,
            covered_syllables: cov,
            stage1_score: score,
            struct_bonus: 0.0,
            neural_score: -20.0,
            neural_evaluated: false,
            neural_closure: None,
            neural_eos: None,
            neural_closure_bonus: 0.0,
            user_score: 0.0,
            subword_user_score: 0.0,
            final_score: score,
            is_personal: false,
            has_whole_entry: whole,
            chimera_penalized: false,
            spoken_total_bonus: 0.0,
        };

        let top_exact = mk_rc(1, "充值卡", &["充值卡"], &["chong zhi ka"], true, 3, -20.0, Some(0));
        let strong_2p1 = mk_rc(2, "重置卡", &["重置", "卡"], &["chong zhi", "ka"], false, 2, -31.5, Some(1));
        let weak_2p1 = mk_rc(3, "重制卡", &["重制", "卡"], &["chong zhi", "ka"], false, 2, -32.0, Some(2));
        let non_anchor = mk_rc(4, "重置咖", &["重置", "咖"], &["chong zhi", "ka"], false, 2, -31.0, Some(3));

        let res = CandidateResolution {
            kind: CandidateResolutionKind::Exact,
            consumed_input_bytes: 10,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![
                top_exact.candidate.clone(),
                strong_2p1.candidate.clone(),
                weak_2p1.candidate.clone(),
                non_anchor.candidate.clone(),
            ],
        };
        let rows: Vec<(Candidate, usize)> = res.candidates.iter().cloned().map(|c| (c, 10)).collect();
        let req = base_request(&lex, &lm, &personal, "chongzhika", &res, &rows);
        let mut wt = HashMap::new();
        wt.insert("充值卡".to_owned(), true);

        let out = stage3_format_window(
            &req,
            vec![top_exact, strong_2p1, weak_2p1, non_anchor],
            &wt,
            0,
            3,
        )
        .unwrap();
        let terms: Vec<&str> = out.iter().take(3).map(|(c, _)| c.term.as_str()).collect();
        assert_eq!(terms[0], "充值卡", "exact whole word stays #1: {terms:?}");
        assert!(
            terms.contains(&"重置卡"),
            "strong 2+1 Trusted composition 重置+卡 must survive into Top-3: {terms:?}"
        );
        assert!(
            !terms.contains(&"重制卡") && !terms.contains(&"重置咖"),
            "weak or non-anchor 2+1 compositions must not enter Top-3: {terms:?}"
        );
    }

    #[test]
    fn held_by_dictionary_protects_trusted_whole_two_char_word_over_uncovered_split() {
        let entries = vec![
            SourceEntry { term: "除权".into(), pinyin: "chu quan".into(), weight: 18_600.0 },
            SourceEntry { term: "出圈".into(), pinyin: "chu quan".into(), weight: 15_158.0 },
            SourceEntry { term: "除".into(), pinyin: "chu".into(), weight: 400_000.0 },
            SourceEntry { term: "全".into(), pinyin: "quan".into(), weight: 500_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(ime_lexicon::hybrid_lm::HybridLmBuildInput {
                words: vec![
                    ("<unk>".into(), 1e-6, 1.0),
                    ("<s>".into(), 1e-4, 1.0),
                    ("除权".into(), 0.01, 0.5),
                    ("出圈".into(), 0.01, 0.5),
                ],
                chars: vec![
                    ('\0', 1e-6, 1.0),
                    ('\x01', 1e-4, 1.0),
                    ('除', 0.01, 0.5),
                    ('权', 0.01, 0.5),
                    ('出', 0.01, 0.5),
                    ('圈', 0.01, 0.5),
                    ('全', 0.01, 0.5),
                ],
                word_bigrams: vec![],
                word_trigrams: vec![],
                char_bigrams: vec![(2, 3, 0.05, 0.2), (2, 6, 0.08, 0.2), (4, 5, 0.015, 0.2)],
                char_trigrams: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        let personal = HashSet::new();
        let mk_rc = |id: u64, term: &str, terms: &[&str], tp: &[&str], whole: bool, cov: usize, lex_s: f32, clp: f32| RankedCandidate {
            candidate: Candidate {
                stable_id: id,
                term: term.to_owned(),
                pinyin: "chu quan".to_owned(),
                weight: lex_s,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: cov,
                    total_syllables: 2,
                },
                terms: terms.iter().map(|s| (*s).to_owned()).collect(),
                term_pinyin: tp.iter().map(|s| (*s).to_owned()).collect(),
            },
            source: CandidateSource::Primary,
            primary_rank: None,
            lexical_score: lex_s,
            char_lp: clp,
            unknown_chars: false,
            covered_syllables: cov,
            stage1_score: lex_s + clp,
            struct_bonus: 0.0,
            neural_score: 0.0,
            neural_evaluated: false,
            neural_closure: None,
            neural_eos: None,
            neural_closure_bonus: 0.0,
            user_score: 0.0,
            subword_user_score: 0.0,
            final_score: 0.0,
            is_personal: false,
            has_whole_entry: whole,
            chimera_penalized: false,
            spoken_total_bonus: 0.0,
        };
        let whole_word = mk_rc(1, "出圈", &["出圈"], &["chu quan"], true, 2, 9.63, -15.2);
        let split_1p1 = mk_rc(2, "除全", &["除", "全"], &["chu", "quan"], false, 0, 9.40, -14.2);
        let res = CandidateResolution {
            kind: CandidateResolutionKind::Exact,
            consumed_input_bytes: 7,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![whole_word.candidate.clone(), split_1p1.candidate.clone()],
        };
        let rows: Vec<(Candidate, usize)> = res.candidates.iter().cloned().map(|c| (c, 7)).collect();
        let req = base_request(&lex, &lm, &personal, "chuquan", &res, &rows);
        let mut wt = HashMap::new();
        wt.insert("出圈".to_owned(), true);
        let mut ranked = vec![whole_word, split_1p1];
        let hints = Stage1Hints {
            pron_mismatch_penalties: vec![0.0, 0.0],
            pron_chimeras: vec![false, false],
            ..Stage1Hints::default()
        };
        stage2_score_contextual(
            &req,
            &mut ranked,
            &wt,
            "",
            "",
            0.0,
            2,
            false,
            &StructuredContextSlots::default(),
            &hints,
        );
        assert!(
            ranked[0].final_score > ranked[1].final_score,
            "Trusted 2-char whole word 出圈 must beat uncovered 1+1 split 除全 in held_by_dictionary: whole={:.2}, split={:.2}",
            ranked[0].final_score,
            ranked[1].final_score
        );
    }

    #[test]
    fn b1_apply_document_right_context_admits_non_modal_substitution_1p1() {
        let entries = vec![
            SourceEntry { term: "按".into(), pinyin: "an".into(), weight: 200_000.0 },
            SourceEntry { term: "方案".into(), pinyin: "fang an".into(), weight: 200_000.0 },
            SourceEntry { term: "改".into(), pinyin: "gai".into(), weight: 300_000.0 },
            SourceEntry { term: "该".into(), pinyin: "gai".into(), weight: 300_000.0 },
            SourceEntry { term: "吧".into(), pinyin: "ba".into(), weight: 500_000.0 },
            SourceEntry { term: "把".into(), pinyin: "ba".into(), weight: 500_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        // `把 -> 问` has strong bigram support while `吧 -> 问` falls back to low unigram.
        let lm = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(HybridLmBuildInput {
                words: vec![
                    ("<unk>".into(), 1e-6, 1.0),
                    ("<s>".into(), 1e-4, 1.0),
                    ("按".into(), 0.01, 0.5),
                    ("方案".into(), 0.01, 0.5),
                    ("改".into(), 0.01, 0.5),
                    ("该".into(), 0.01, 0.5),
                    ("吧".into(), 0.01, 0.5),
                    ("把".into(), 0.01, 0.5),
                ],
                chars: vec![
                    ('\0', 1e-6, 1.0),
                    ('\x01', 1e-4, 1.0),
                    ('按', 0.01, 0.5),
                    ('方', 0.01, 0.5),
                    ('案', 0.01, 0.5),
                    ('改', 0.01, 0.5),
                    ('该', 0.01, 0.5),
                    ('吧', 0.01, 0.2),
                    ('把', 0.01, 0.5),
                    ('问', 0.002, 0.5),
                    ('题', 0.002, 0.5),
                ],
                word_bigrams: vec![],
                word_trigrams: vec![],
                char_bigrams: vec![(8, 9, 0.35, 0.5), (9, 10, 0.50, 0.5)],
                char_trigrams: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        let personal = HashSet::new();

        let mk_rc = |id: u64,
                     term: &str,
                     terms: &[&str],
                     readings: &[&str],
                     source: CandidateSource,
                     pr: Option<usize>,
                     score: f32| RankedCandidate {
            candidate: Candidate {
                stable_id: id,
                term: term.to_owned(),
                pinyin: "an fang an gai ba".into(),
                weight: 100.0,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 2,
                    total_syllables: 5,
                },
                terms: terms.iter().map(|s| (*s).to_owned()).collect(),
                term_pinyin: readings.iter().map(|s| (*s).to_owned()).collect(),
            },
            source,
            primary_rank: pr,
            lexical_score: score,
            char_lp: -15.0,
            unknown_chars: false,
            covered_syllables: 2,
            stage1_score: score,
            struct_bonus: 0.0,
            neural_score: 0.0,
            neural_evaluated: false,
            neural_closure: None,
            neural_eos: None,
            neural_closure_bonus: 0.0,
            user_score: 0.0,
            subword_user_score: 0.0,
            final_score: score,
            is_personal: false,
            has_whole_entry: false,
            chimera_penalized: false,
            spoken_total_bonus: 0.0,
        };

        let modal_top = mk_rc(
            1,
            "按方案改吧",
            &["按", "方案", "改", "吧"],
            &["an", "fang an", "gai", "ba"],
            CandidateSource::Primary,
            Some(0),
            -10.0,
        );
        // Recalled via B1 Substitution with covered_syllables = 2 < 5: must still be eligible in
        // `apply_document_right_context` and win when right context strongly favors `把 -> 问题`!
        let sub_1p1 = mk_rc(
            2,
            "按方案该把",
            &["按", "方案", "该", "把"],
            &["an", "fang an", "gai", "ba"],
            CandidateSource::Substitution,
            None,
            -10.3,
        );
        let res = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: 13,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![modal_top.candidate.clone()],
        };
        let rows: Vec<(Candidate, usize)> = vec![(modal_top.candidate.clone(), 13)];
        let mut req = base_request(&lex, &lm, &personal, "anfangangaiba", &res, &rows);
        req.document_right_context = "问题";
        let hints = Stage1Hints {
            pron_mismatch_penalties: vec![0.0, 0.0],
            pron_chimeras: vec![false, false],
            ..Stage1Hints::default()
        };
        let winner = apply_document_right_context(
            &req,
            &[modal_top, sub_1p1],
            &HashMap::new(),
            "",
            "",
            5,
            0,
            &hints,
        );
        assert_eq!(
            winner, 1,
            "B1-recalled 1+1 Substitution candidate must be eligible in apply_document_right_context and displace modal top"
        );
    }

    #[test]
    fn insert_pool_cand_upgrades_fragmented_singles_to_full_coverage_trusted_representation() {
        let entries = vec![
            SourceEntry { term: "飞".into(), pinyin: "fei".into(), weight: 1_593_760.0 },
            SourceEntry { term: "了".into(), pinyin: "le".into(), weight: 3_481_216.0 },
            SourceEntry { term: "好".into(), pinyin: "hao".into(), weight: 2_000_000.0 },
            SourceEntry { term: "远".into(), pinyin: "yuan".into(), weight: 400_000.0 },
            SourceEntry { term: "飞了".into(), pinyin: "fei le".into(), weight: 5_161.0 },
            SourceEntry { term: "好远".into(), pinyin: "hao yuan".into(), weight: 12_650.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let make_cand = |terms: &[&str], readings: &[&str], cov: usize| Candidate {
            stable_id: 1,
            term: "飞了好远".to_owned(),
            pinyin: "fei le hao yuan".to_owned(),
            weight: 10.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: cov,
                total_syllables: 4,
            },
            terms: terms.iter().map(|s| (*s).to_owned()).collect(),
            term_pinyin: readings.iter().map(|s| (*s).to_owned()).collect(),
        };
        let frag = make_cand(&["飞", "了", "好", "远"], &["fei", "le", "hao", "yuan"], 0);
        let full = make_cand(&["飞了", "好远"], &["fei le", "hao yuan"], 4);

        // Order 1: fragmented 0/4 arrives first, full-coverage Trusted 4/4 arrives second -> upgrades!
        let mut pool = Vec::new();
        let mut idx_map = HashMap::new();
        let mut cache = HashMap::new();
        insert_pool_cand(&lex, "feilehaoyuan", 4, &mut pool, &mut idx_map, &mut cache, frag.clone(), CandidateSource::Primary, Some(0)).unwrap();
        insert_pool_cand(&lex, "feilehaoyuan", 4, &mut pool, &mut idx_map, &mut cache, full.clone(), CandidateSource::Substitution, None).unwrap();
        assert_eq!(pool.len(), 1);
        assert_eq!(pool[0].0.terms, vec!["飞了", "好远"]);
        assert_eq!(pool[0].0.lexical_coverage.covered_syllables, 4);
        assert_eq!(pool[0].1, CandidateSource::Primary);

        // Order 2: full-coverage Trusted 4/4 arrives first, fragmented 0/4 arrives second -> protected!
        let mut pool2 = Vec::new();
        let mut idx_map2 = HashMap::new();
        let mut cache2 = HashMap::new();
        insert_pool_cand(&lex, "feilehaoyuan", 4, &mut pool2, &mut idx_map2, &mut cache2, full, CandidateSource::Primary, Some(0)).unwrap();
        insert_pool_cand(&lex, "feilehaoyuan", 4, &mut pool2, &mut idx_map2, &mut cache2, frag, CandidateSource::Primary, Some(1)).unwrap();
        assert_eq!(pool2.len(), 1);
        assert_eq!(pool2[0].0.terms, vec!["飞了", "好远"]);
        assert_eq!(pool2[0].0.lexical_coverage.covered_syllables, 4);
    }

    #[test]
    fn exact_two_syllable_contextual_guided_recall_and_empty_context_hold() {
        let entries = vec![
            SourceEntry { term: "得知".into(), pinyin: "de zhi".into(), weight: 120_000.0 },
            SourceEntry { term: "的".into(), pinyin: "de".into(), weight: 5_000_000.0 },
            SourceEntry { term: "值".into(), pinyin: "zhi".into(), weight: 600_000.0 },
            SourceEntry { term: "变量".into(), pinyin: "bian liang".into(), weight: 200_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(HybridLmBuildInput {
                words: vec![
                    ("<unk>".into(), 1e-6, 0.9),
                    ("<s>".into(), 1e-4, 0.9),
                    ("得知".into(), 0.02, 0.5),
                    ("的".into(), 0.08, 0.5),
                    ("值".into(), 0.04, 0.5),
                    ("变量".into(), 0.04, 0.5),
                ],
                chars: vec![
                    ('\0', 1e-6, 0.9),
                    ('\x01', 1e-4, 0.9),
                    ('得', 0.02, 0.5),
                    ('知', 0.02, 0.5),
                    ('的', 0.08, 0.5),
                    ('值', 0.04, 0.5),
                    ('变', 0.03, 0.5),
                    ('量', 0.03, 0.5),
                ],
                word_bigrams: vec![(5, 3, 0.45, 0.5), (3, 4, 0.35, 0.5), (5, 2, 1e-4, 0.5)],
                word_trigrams: vec![(5, 3, 4, 0.70)],
                char_bigrams: vec![
                    (7, 4, 0.45, 0.5),
                    (4, 5, 0.35, 0.5),
                    (7, 2, 1e-4, 0.5),
                    (2, 3, 0.20, 0.5),
                ],
                char_trigrams: vec![(7, 4, 5, 0.70)],
            })
            .unwrap(),
        )
        .unwrap();
        let personal = HashSet::new();

        let exact_cand = Candidate {
            stable_id: ime_lexicon::stable_candidate_id("得知", "de zhi"),
            term: "得知".into(),
            pinyin: "de zhi".into(),
            weight: 120_000.0,
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 2,
                total_syllables: 2,
            },
            terms: vec!["得知".into()],
            term_pinyin: vec!["de zhi".into()],
        };
        let baseline = CandidateResolution {
            kind: CandidateResolutionKind::Exact,
            consumed_input_bytes: 5,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![exact_cand.clone()],
        };
        let rows = vec![(exact_cand, 5)];

        // Contextual 2-syllable Exact recalls composed `的值` via Stage-1 guided pass.
        let mut req_ctx = base_request(&lex, &lm, &personal, "dezhi", &baseline, &rows);
        req_ctx.context = "返回变量";
        let out_ctx = rank_and_format(req_ctx).unwrap();
        assert!(
            out_ctx.iter().take(3).any(|(c, _)| c.term == "的值"),
            "contextual 2-syllable Exact must recall composed `的值` into Top-3, got {:?}",
            out_ctx.iter().map(|(c, _)| c.term.as_str()).collect::<Vec<_>>()
        );

        // Empty context keeps dictionary hold intact (`得知` stays #1, no split hijack).
        let req_empty = base_request(&lex, &lm, &personal, "dezhi", &baseline, &rows);
        let out_empty = rank_and_format(req_empty).unwrap();
        assert_eq!(out_empty[0].0.term, "得知");
        assert!(
            out_empty.iter().take(3).all(|(c, _)| c.term != "的值"),
            "empty-context 2-syllable Exact must stay held by dictionary, got {:?}",
            out_empty.iter().map(|(c, _)| c.term.as_str()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn stage3_top_is_word_comp_window_and_trusted_double_single_and_long_rank0() {
        let entries = vec![
            SourceEntry { term: "遵守".into(), pinyin: "zun shou".into(), weight: 90_000.0 },
            SourceEntry { term: "以下".into(), pinyin: "yi xia".into(), weight: 250_000.0 },
            SourceEntry { term: "以".into(), pinyin: "yi".into(), weight: 800_000.0 },
            SourceEntry { term: "下".into(), pinyin: "xia".into(), weight: 900_000.0 },
            SourceEntry { term: "会议".into(), pinyin: "hui yi".into(), weight: 300_000.0 },
            SourceEntry { term: "会".into(), pinyin: "hui".into(), weight: 900_000.0 },
            SourceEntry { term: "一".into(), pinyin: "yi".into(), weight: 1_000_000.0 },
            SourceEntry { term: "于企业".into(), pinyin: "yu qi ye".into(), weight: 100_000.0 },
            SourceEntry { term: "案本".into(), pinyin: "an ben".into(), weight: 80_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(HybridLmBuildInput {
                words: vec![
                    ("<unk>".into(), 1e-6, 0.9),
                    ("<s>".into(), 1e-4, 0.9),
                    ("遵守".into(), 0.02, 0.5),
                    ("以下".into(), 0.04, 0.5),
                    ("会议".into(), 0.04, 0.5),
                ],
                chars: vec![
                    ('\0', 1e-6, 0.9),
                    ('\x01', 1e-4, 0.9),
                    ('以', 0.04, 0.5),
                    ('下', 0.04, 0.5),
                    ('会', 0.04, 0.5),
                    ('一', 0.04, 0.5),
                ],
                word_bigrams: vec![],
                word_trigrams: vec![],
                char_bigrams: vec![],
                char_trigrams: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        let personal = HashSet::new();

        let mk_rc = |id: u64,
                     term: &str,
                     py: &str,
                     terms: &[&str],
                     readings: &[&str],
                     whole: bool,
                     cov: usize,
                     score: f32,
                     pr: Option<usize>| RankedCandidate {
            candidate: Candidate {
                stable_id: id,
                term: term.to_owned(),
                pinyin: py.to_owned(),
                weight: 50_000.0,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: cov,
                    total_syllables: py.split_ascii_whitespace().count(),
                },
                terms: terms.iter().map(|s| (*s).to_owned()).collect(),
                term_pinyin: readings.iter().map(|s| (*s).to_owned()).collect(),
            },
            source: CandidateSource::Primary,
            primary_rank: pr,
            lexical_score: score,
            char_lp: -6.0,
            unknown_chars: false,
            covered_syllables: cov,
            stage1_score: score,
            struct_bonus: 0.0,
            neural_score: 0.0,
            neural_evaluated: false,
            neural_closure: None,
            neural_eos: None,
            neural_closure_bonus: 0.0,
            user_score: 0.0,
            subword_user_score: 0.0,
            final_score: score,
            is_personal: false,
            has_whole_entry: whole,
            chimera_penalized: false,
            spoken_total_bonus: 0.0,
        };

        // 1. Fix 1B: contextual 3-syl and 2-syl `top_is_word` relax `comp_window`, while
        //    empty-context 2-syl `top_is_word` keeps the strict 1.5 window.
        let top_3 = mk_rc(1, "与企业", "yu qi ye", &["与企业"], &["yu qi ye"], true, 3, -10.0, Some(0));
        let alt_3 = mk_rc(2, "于企业", "yu qi ye", &["于", "企业"], &["yu", "qi ye"], false, 2, -14.5, Some(1));
        let res_3 = CandidateResolution {
            kind: CandidateResolutionKind::Exact,
            consumed_input_bytes: 6,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![top_3.candidate.clone(), alt_3.candidate.clone()],
        };
        let rows_3 = vec![(top_3.candidate.clone(), 6), (alt_3.candidate.clone(), 6)];
        let mut wt_3 = HashMap::new();
        wt_3.insert("与企业".to_owned(), true);
        let mut req_3 = base_request(&lex, &lm, &personal, "yuqiye", &res_3, &rows_3);
        req_3.context = "适用";
        let out_3 = stage3_format_window(&req_3, vec![top_3, alt_3], &wt_3, 0, 3).unwrap();
        assert!(
            out_3.iter().take(3).any(|(c, _)| c.term == "于企业"),
            "contextual 3-syl top_is_word must allow composed rival at gap 4.5 <= 5.5"
        );

        let top_2 = mk_rc(3, "案本", "an ben", &["案本"], &["an ben"], true, 2, -10.0, Some(0));
        let alt_2 = mk_rc(4, "按本", "an ben", &["按", "本"], &["an", "ben"], false, 0, -13.0, Some(1));
        let res_2 = CandidateResolution {
            kind: CandidateResolutionKind::Exact,
            consumed_input_bytes: 5,
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![top_2.candidate.clone(), alt_2.candidate.clone()],
        };
        let rows_2 = vec![(top_2.candidate.clone(), 5), (alt_2.candidate.clone(), 5)];
        let mut wt_2 = HashMap::new();
        wt_2.insert("案本".to_owned(), true);
        let mut req_2_ctx = base_request(&lex, &lm, &personal, "anben", &res_2, &rows_2);
        req_2_ctx.context = "应当";
        let out_2_ctx = stage3_format_window(
            &req_2_ctx,
            vec![top_2.clone(), alt_2.clone()],
            &wt_2,
            0,
            2,
        )
        .unwrap();
        assert!(
            out_2_ctx.iter().take(3).any(|(c, _)| c.term == "按本"),
            "contextual 2-syl top_is_word must allow composed rival at gap 3.0 <= 4.0"
        );
        let req_2_empty = base_request(&lex, &lm, &personal, "anben", &res_2, &rows_2);
        let out_2_empty =
            stage3_format_window(&req_2_empty, vec![top_2, alt_2], &wt_2, 0, 2).unwrap();
        assert!(
            out_2_empty.iter().all(|(c, _)| c.term != "按本"),
            "empty-context 2-syl top_is_word must keep tight 1.5 window and drop gap=3.0 split"
        );

        // 2. Fix 3A: `ends_with_two_singles` exempts trusted 2-char tail (`以|下` -> `以下`)
        //    while still dropping unattested garbage double-single tail (`会|一`).
        let top_zs = mk_rc(
            11,
            "遵守一下",
            "zun shou yi xia",
            &["遵守", "一下"],
            &["zun shou", "yi xia"],
            false,
            4,
            15.0,
            Some(0),
        );
        let alt_zs = mk_rc(
            12,
            "遵守以下",
            "zun shou yi xia",
            &["遵守", "以", "下"],
            &["zun shou", "yi", "xia"],
            false,
            2,
            12.0,
            Some(1),
        );
        let res_zs = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "zunshouyixia".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![top_zs.candidate.clone()],
        };
        let rows_zs = vec![(top_zs.candidate.clone(), "zunshouyixia".len())];
        let req_zs = base_request(&lex, &lm, &personal, "zunshouyixia", &res_zs, &rows_zs);
        let out_zs =
            stage3_format_window(&req_zs, vec![top_zs, alt_zs], &HashMap::new(), 0, 4).unwrap();
        assert!(
            out_zs.iter().take(3).any(|(c, _)| c.term == "遵守以下"),
            "trusted 2-char tail `以|下` (`以下` >= 20_000) must survive ends_with_two_singles"
        );

        let top_hy = mk_rc(
            13,
            "明天有重要的会议",
            "ming tian you zhong yao de hui yi",
            &["明天", "有", "重要的", "会议"],
            &["ming tian", "you", "zhong yao de", "hui yi"],
            false,
            7,
            15.0,
            Some(0),
        );
        let bad_hy = mk_rc(
            14,
            "明天有重要的会一",
            "ming tian you zhong yao de hui yi",
            &["明天", "有", "重要的", "会", "一"],
            &["ming tian", "you", "zhong yao de", "hui", "yi"],
            false,
            5,
            12.0,
            Some(1),
        );
        let res_hy = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "mingtianyouzhongyaodehuiyi".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![top_hy.candidate.clone()],
        };
        let rows_hy = vec![(top_hy.candidate.clone(), "mingtianyouzhongyaodehuiyi".len())];
        let req_hy = base_request(
            &lex,
            &lm,
            &personal,
            "mingtianyouzhongyaodehuiyi",
            &res_hy,
            &rows_hy,
        );
        let out_hy =
            stage3_format_window(&req_hy, vec![top_hy, bad_hy], &HashMap::new(), 0, 8).unwrap();
        assert!(
            out_hy.iter().all(|(c, _)| c.term != "明天有重要的会一"),
            "unattested double-single tail `会|一` must stay dropped"
        );

        // 3. Fix 3B: long sentence (`syllables >= 6`) retains clean `covered == syllables - 1`
        //    displaced `rank0` (gap <= 10.5) and full-cov `rank0` (gap <= 13.5), while still
        //    blocking chimera `rank0`.
        let r0_long_near = mk_rc(
            21,
            "夹持器本身上必须",
            "jia chi qi ben shen shang bi xu",
            &["夹持器", "本身", "上", "必须"],
            &["jia chi qi", "ben shen", "shang", "bi xu"],
            false,
            7,
            -29.0, // gap = 9.0 <= 10.5
            Some(0),
        );
        let top_long = mk_rc(
            22,
            "加齿器本身上必须",
            "jia chi qi ben shen shang bi xu",
            &["加齿器", "本身", "上", "必须"],
            &["jia chi qi", "ben shen", "shang", "bi xu"],
            false,
            7,
            -20.0,
            Some(1),
        );
        let res_long = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "jiachiqibenshenshangbixu".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![r0_long_near.candidate.clone()],
        };
        let rows_long = vec![(r0_long_near.candidate.clone(), "jiachiqibenshenshangbixu".len())];
        let req_long = base_request(
            &lex,
            &lm,
            &personal,
            "jiachiqibenshenshangbixu",
            &res_long,
            &rows_long,
        );
        let out_long = stage3_format_window(
            &req_long,
            vec![r0_long_near.clone(), top_long.clone()],
            &HashMap::new(),
            1,
            8,
        )
        .unwrap();
        assert_eq!(
            out_long[1].0.term, "夹持器本身上必须",
            "clean 7/8-covered displaced rank0 on 8-syl sentence must be retained at #2"
        );

        let mut r0_chimera = r0_long_near;
        r0_chimera.final_score = -24.0;
        r0_chimera.chimera_penalized = true;
        let out_chimera = stage3_format_window(
            &req_long,
            vec![r0_chimera, top_long],
            &HashMap::new(),
            1,
            8,
        )
        .unwrap();
        assert!(
            out_chimera.iter().all(|(c, _)| c.term != "夹持器本身上必须"),
            "chimera-penalized rank0 must still be dropped"
        );
    }

    #[test]
    fn stage3_two_tier_window_keeps_page1_page2_untouched_and_surfaces_deferred_completes() {
        let singles = [
            "是", "时", "事", "实", "十", "市", "使", "世", "示", "式", "视", "试",
        ];
        let entries: Vec<SourceEntry> = singles
            .iter()
            .enumerate()
            .map(|(i, s)| SourceEntry {
                term: (*s).into(),
                pinyin: "shi".into(),
                weight: 1_000_000.0 - (i as f32) * 10_000.0,
            })
            .collect();
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(HybridLmBuildInput {
                words: vec![("<unk>".into(), 1e-6, 0.9), ("<s>".into(), 1e-4, 0.9)],
                chars: vec![('\0', 1e-6, 0.9), ('\x01', 1e-4, 0.9)],
                word_bigrams: vec![],
                word_trigrams: vec![],
                char_bigrams: vec![],
                char_trigrams: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        let personal = HashSet::new();

        let mk_sent = |id: u64, term: &str, t0: &str, t1: &str, score: f32, pr: Option<usize>| {
            RankedCandidate {
                candidate: Candidate {
                    stable_id: id,
                    term: term.to_owned(),
                    pinyin: "shi jian fang an".into(),
                    weight: score,
                    score_kind: CandidateScoreKind::DecoderLogScore,
                    source_role: LexiconLayerRole::Trusted,
                    lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                        covered_syllables: 4,
                        total_syllables: 4,
                    },
                    terms: vec![t0.to_owned(), t1.to_owned()],
                    term_pinyin: vec!["shi jian".into(), "fang an".into()],
                },
                source: CandidateSource::Primary,
                primary_rank: pr,
                lexical_score: score,
                char_lp: -5.0,
                unknown_chars: false,
                covered_syllables: 4,
                stage1_score: score,
                struct_bonus: 0.0,
                neural_score: 0.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
                subword_user_score: 0.0,
                final_score: score,
                is_personal: false,
                has_whole_entry: false,
                chimera_penalized: false,
                spoken_total_bonus: 0.0,
            }
        };

        let mut floor_rescued = mk_sent(7, "示建方案", "示建", "方案", 16.5, Some(6));
        floor_rescued.final_score = 5.0; // gap = 15.0 > 12.5 (simulates neural_floor), but s1_gap = 3.5 <= 9.0 -> rescued!
        let cands = vec![
            mk_sent(1, "时间方案", "时间", "方案", 20.0, Some(0)),
            mk_sent(2, "实践方案", "实践", "方案", 19.0, Some(1)),
            mk_sent(3, "事件方案", "事件", "方案", 18.0, Some(2)),
            mk_sent(4, "实件方案", "实件", "方案", 17.0, Some(3)),
            mk_sent(5, "时建方案", "时建", "方案", 16.0, Some(4)),
            mk_sent(6, "试建方案", "试建", "方案", 15.0, Some(5)),
            floor_rescued,
            mk_sent(8, "远差方案", "远差", "方案", 4.0, Some(7)), // gap = 16.0 > 12.5 & s1_gap = 16.0 > 9.0 -> excluded
        ];
        let res = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "shijianfangan".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![cands[0].candidate.clone()],
        };
        let rows = vec![(cands[0].candidate.clone(), "shijianfangan".len())];
        let mut req = base_request(&lex, &lm, &personal, "shijianfangan", &res, &rows);
        req.limit = 20;

        let out = stage3_format_window(&req, cands, &HashMap::new(), 0, 4).unwrap();
        let terms: Vec<&str> = out.iter().map(|(c, _)| c.term.as_str()).collect();
        // Page 1 ranks 1..=3: Tier-1 top + 2 composed alts (max_composed_alternatives = 2).
        assert_eq!(&terms[0..3], &["时间方案", "实践方案", "事件方案"]);
        // Ranks 4..=10: 7 leading single chars (Page 1 & Page 2 leading singles untouched).
        assert!(
            terms[3..10].iter().all(|t| t.chars().count() == 1),
            "ranks 4..=10 must stay leading singles before deferred completes, got {terms:?}"
        );
        // Page 3 ranks 11..=14: clean overflow + Stage-1-strong neural-floor candidate ahead of rare singles.
        assert_eq!(
            &terms[10..14],
            &["实件方案", "时建方案", "试建方案", "示建方案"],
            "clean overflow & Stage-1-strong neural-floor completes must surface at Page 3, got {terms:?}"
        );
        // Large-gap weak Stage-1 noise must never enter Tier-1 or Tier-2.
        assert!(
            !terms.contains(&"远差方案"),
            "large-gap weak-Stage-1 candidate must stay excluded from deferred completes, got {terms:?}"
        );
    }

    #[test]
    fn large_neural_score_scale_preserves_recall_only_and_held_dictionary_hygiene() {
        // 1. Scale invariant: baseline 1.15 stays strictly 1.0; large tier (2.25) scales > 1.0.
        assert!((neural_score_scale(1.15) - 1.0).abs() < 1e-6);
        assert!((neural_score_scale(0.80) - 1.0).abs() < 1e-6);
        let large_w = EngineWeights::for_large_neural();
        assert!((large_w.neural_weight - 2.25).abs() < 1e-6);
        assert!(neural_score_scale(large_w.neural_weight) > 1.35);

        // 2. Protection counterexample: empty-context 2-syllable Exact (`held_by_dictionary`)
        //    must NOT widen `recall_only_word_window` (9.5) under `for_large_neural()`, keeping
        //    low-weight `RecallOnly` terms (`raw_gap = 10.5 > 9.5`, yet `10.5 / 1.386 = 7.57 < 9.5`)
        //    strictly off Page 1.
        let entries = vec![
            SourceEntry {
                term: "几把".into(),
                pinyin: "ji ba".into(),
                weight: 120_000.0,
            },
            SourceEntry {
                term: "即把".into(),
                pinyin: "ji ba".into(),
                weight: 60_000.0,
            },
            SourceEntry {
                term: "几".into(),
                pinyin: "ji".into(),
                weight: 80_000.0,
            },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(HybridLmBuildInput {
                words: vec![("<unk>".into(), 1e-6, 0.9), ("<s>".into(), 1e-4, 0.9)],
                chars: vec![('\0', 1e-6, 0.9), ('\x01', 1e-4, 0.9)],
                word_bigrams: vec![],
                word_trigrams: vec![],
                char_bigrams: vec![],
                char_trigrams: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        let personal = HashSet::new();
        let mk_whole = |id: u64, term: &str, weight: f32, role: LexiconLayerRole, score: f32, pr: usize| {
            RankedCandidate {
                candidate: Candidate {
                    stable_id: id,
                    term: term.to_owned(),
                    pinyin: "ji ba".to_owned(),
                    weight,
                    score_kind: CandidateScoreKind::LexiconFrequency,
                    source_role: role,
                    lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                        covered_syllables: 2,
                        total_syllables: 2,
                    },
                    terms: vec![term.to_owned()],
                    term_pinyin: vec!["ji ba".to_owned()],
                },
                source: CandidateSource::Primary,
                primary_rank: Some(pr),
                lexical_score: score,
                char_lp: 0.0,
                unknown_chars: false,
                covered_syllables: 2,
                stage1_score: score,
                struct_bonus: 0.0,
                neural_score: 0.0,
                neural_evaluated: false,
            neural_closure: None,
                neural_eos: None,
                neural_closure_bonus: 0.0,
                user_score: 0.0,
                subword_user_score: 0.0,
                final_score: score,
                is_personal: false,
                has_whole_entry: true,
                chimera_penalized: false,
                spoken_total_bonus: 0.0,
            }
        };
        let cands = vec![
            mk_whole(1, "几把", 120_000.0, LexiconLayerRole::Trusted, 20.0, 0),
            mk_whole(2, "即把", 60_000.0, LexiconLayerRole::Trusted, 18.0, 1),
            mk_whole(3, "低频词", 500.0, LexiconLayerRole::RecallOnly, 9.5, 4), // raw_gap = 10.5 > 9.5
        ];
        let res = CandidateResolution {
            kind: CandidateResolutionKind::Exact,
            consumed_input_bytes: "jiba".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: cands.iter().map(|c| c.candidate.clone()).collect(),
        };
        let rows: Vec<_> = cands.iter().map(|c| (c.candidate.clone(), "jiba".len())).collect();
        let mut req = base_request(&lex, &lm, &personal, "jiba", &res, &rows);
        req.weights = large_w;
        req.limit = 10;

        let mut wt = HashMap::new();
        wt.insert("几把".to_owned(), true);
        wt.insert("即把".to_owned(), true);
        let out = stage3_format_window(&req, cands, &wt, 0, 2).unwrap();
        let terms: Vec<&str> = out.iter().map(|(c, _)| c.term.as_str()).collect();
        assert!(
            !terms.contains(&"低频词"),
            "RecallOnly term past recall_only_word_window (9.5) must stay off Page 1 under for_large_neural(), got {terms:?}"
        );
    }

    #[test]
    fn spatial_vzai_purification_excludes_pronouns_modals_and_delimitative_yixia_while_preserving_locatives() {
        let entries = vec![
            SourceEntry { term: "你在".into(), pinyin: "ni zai".into(), weight: 480_000.0 },
            SourceEntry { term: "拟在".into(), pinyin: "ni zai".into(), weight: 23_000.0 },
            SourceEntry { term: "核对".into(), pinyin: "he dui".into(), weight: 200_000.0 },
            SourceEntry { term: "下".into(), pinyin: "xia".into(), weight: 500_000.0 },
            SourceEntry { term: "一下".into(), pinyin: "yi xia".into(), weight: 500_000.0 },
            SourceEntry { term: "以下".into(), pinyin: "yi xia".into(), weight: 400_000.0 },
            SourceEntry { term: "骑在".into(), pinyin: "qi zai".into(), weight: 17_595.0 },
            SourceEntry { term: "起".into(), pinyin: "qi".into(), weight: 300_000.0 },
            SourceEntry { term: "在".into(), pinyin: "zai".into(), weight: 9_000_000.0 },
            SourceEntry { term: "骏马".into(), pinyin: "jun ma".into(), weight: 200_000.0 },
            SourceEntry { term: "背上".into(), pinyin: "bei shang".into(), weight: 80_000.0 },
            SourceEntry { term: "潜在".into(), pinyin: "qian zai".into(), weight: 150_000.0 },
            SourceEntry { term: "钱".into(), pinyin: "qian".into(), weight: 400_000.0 },
            SourceEntry { term: "包里".into(), pinyin: "bao li".into(), weight: 50_000.0 },
            SourceEntry { term: "其".into(), pinyin: "qi".into(), weight: 200_000.0 },
            SourceEntry { term: "其中".into(), pinyin: "qi zhong".into(), weight: 300_000.0 },
            SourceEntry { term: "悲伤".into(), pinyin: "bei shang".into(), weight: 80_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(HybridLmBuildInput {
                words: vec![("<unk>".into(), 1e-6, 0.9), ("<s>".into(), 1e-4, 0.9)],
                chars: vec![('\0', 1e-6, 0.9), ('\x01', 1e-4, 0.9)],
                word_bigrams: vec![],
                word_trigrams: vec![],
                char_bigrams: vec![],
                char_trigrams: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        let mut cache = HashMap::new();

        // Pronouns & modals `你在`/`拟在` must NOT receive spatial V在 +2.5 bonus.
        assert_eq!(
            verb_pivot_pmi_calibration(
                &lex,
                &lm,
                &["你在".into(), "核对".into(), "下".into()],
                &["ni zai".into(), "he dui".into(), "xia".into()],
                &mut cache,
            )
            .unwrap(),
            0.0
        );
        assert_eq!(
            verb_pivot_pmi_calibration(
                &lex,
                &lm,
                &["拟在".into(), "核对".into(), "下".into()],
                &["ni zai".into(), "he dui".into(), "xia".into()],
                &mut cache,
            )
            .unwrap(),
            0.0
        );
        // Delimitative `一下` / cataphoric `以下` / temporal `马上` must NOT count as locative tails.
        assert!(!is_locative_tail_term("一下"));
        assert!(!is_locative_tail_term("以下"));
        assert!(!is_locative_tail_term("确认一下"));
        assert!(!is_locative_tail_term("确认以下"));
        assert!(!is_locative_tail_term("马上"));
        assert!(is_locative_tail_term("其中"));
        assert!(is_locative_tail_term("背上"));
        assert!(is_locative_tail_term("包里"));
        assert_eq!(
            verb_pivot_pmi_calibration(
                &lex,
                &lm,
                &["骑在".into(), "一下".into()],
                &["qi zai".into(), "yi xia".into()],
                &mut cache,
            )
            .unwrap(),
            0.0
        );

        // Preserve genuine spatial `骑在骏马背上 == +2.5` and `起|在|骏马|背上 <= -1.6`.
        assert_eq!(
            verb_pivot_pmi_calibration(
                &lex,
                &lm,
                &["骑在".into(), "骏马".into(), "背上".into()],
                &["qi zai".into(), "jun ma".into(), "bei shang".into()],
                &mut cache,
            )
            .unwrap(),
            2.5
        );
        let qi_split = verb_pivot_pmi_calibration(
            &lex,
            &lm,
            &["起".into(), "在".into(), "骏马".into(), "背上".into()],
            &["qi".into(), "zai".into(), "jun ma".into(), "bei shang".into()],
            &mut cache,
        )
        .unwrap();
        assert!(qi_split <= -1.6, "起|在|骏马|背上 must stay <= -1.6, got {qi_split}");

        // Preserve `潜在包里 == 0.0` and `钱|在|包里 >= 0.0`.
        assert_eq!(
            verb_pivot_pmi_calibration(
                &lex,
                &lm,
                &["潜在".into(), "包里".into()],
                &["qian zai".into(), "bao li".into()],
                &mut cache,
            )
            .unwrap(),
            0.0
        );
        let qian_zai = verb_pivot_pmi_calibration(
            &lex,
            &lm,
            &["钱".into(), "在".into(), "包里".into()],
            &["qian".into(), "zai".into(), "bao li".into()],
            &mut cache,
        )
        .unwrap();
        assert!(qian_zai >= 0.0, "钱|在|包里 must stay >= 0.0, got {qian_zai}");

        // Preserve classical `其在其中` (has_locative_tail_after == true -> 0.0) vs `其在悲伤` (false -> +2.5).
        assert!(has_locative_tail_after(&["其".into(), "在".into(), "其中".into()], 1));
        assert!(!has_locative_tail_after(&["其".into(), "在".into(), "悲伤".into()], 1));
    }

    #[test]
    fn progressive_delimitative_calibration_distinguishes_action_verbs_from_prep_frames_spatial_nouns_and_place_vyx() {
        let entries = vec![
            SourceEntry { term: "你".into(), pinyin: "ni".into(), weight: 5_000_000.0 },
            SourceEntry { term: "在".into(), pinyin: "zai".into(), weight: 9_000_000.0 },
            SourceEntry { term: "再".into(), pinyin: "zai".into(), weight: 1_200_000.0 },
            SourceEntry { term: "正".into(), pinyin: "zheng".into(), weight: 500_000.0 },
            SourceEntry { term: "你在".into(), pinyin: "ni zai".into(), weight: 488_000.0 },
            SourceEntry { term: "你再".into(), pinyin: "ni zai".into(), weight: 91_000.0 },
            SourceEntry { term: "核对".into(), pinyin: "he dui".into(), weight: 300_000.0 },
            SourceEntry { term: "核对一下".into(), pinyin: "he dui yi xia".into(), weight: 2_500.0 },
            SourceEntry { term: "帮助".into(), pinyin: "bang zhu".into(), weight: 300_000.0 },
            SourceEntry { term: "帮助下".into(), pinyin: "bang zhu xia".into(), weight: 19_000.0 },
            SourceEntry { term: "帮助一下".into(), pinyin: "bang zhu yi xia".into(), weight: 800.0 },
            SourceEntry { term: "指导".into(), pinyin: "zhi dao".into(), weight: 300_000.0 },
            SourceEntry { term: "指导下".into(), pinyin: "zhi dao xia".into(), weight: 198_000.0 },
            SourceEntry { term: "指导一下".into(), pinyin: "zhi dao yi xia".into(), weight: 9_500.0 },
            SourceEntry { term: "楼".into(), pinyin: "lou".into(), weight: 200_000.0 },
            SourceEntry { term: "在楼下".into(), pinyin: "zai lou xia".into(), weight: 11_805.0 },
            SourceEntry { term: "地".into(), pinyin: "di".into(), weight: 500_000.0 },
            SourceEntry { term: "在地下".into(), pinyin: "zai di xia".into(), weight: 20_535.0 },
            SourceEntry { term: "地一下".into(), pinyin: "di yi xia".into(), weight: 63_200.0 },
            SourceEntry { term: "水".into(), pinyin: "shui".into(), weight: 500_000.0 },
            SourceEntry { term: "在水下".into(), pinyin: "zai shui xia".into(), weight: 9_500.0 },
            SourceEntry { term: "水一下".into(), pinyin: "shui yi xia".into(), weight: 34_800.0 },
            SourceEntry { term: "家".into(), pinyin: "jia".into(), weight: 500_000.0 },
            SourceEntry { term: "在家".into(), pinyin: "zai jia".into(), weight: 300_000.0 },
            SourceEntry { term: "线".into(), pinyin: "xian".into(), weight: 200_000.0 },
            SourceEntry { term: "在线".into(), pinyin: "zai xian".into(), weight: 250_000.0 },
            SourceEntry { term: "本地".into(), pinyin: "ben di".into(), weight: 200_000.0 },
            SourceEntry { term: "测试".into(), pinyin: "ce shi".into(), weight: 200_000.0 },
            SourceEntry { term: "看".into(), pinyin: "kan".into(), weight: 800_000.0 },
            SourceEntry { term: "再看".into(), pinyin: "zai kan".into(), weight: 15_000.0 },
            SourceEntry { term: "等".into(), pinyin: "deng".into(), weight: 500_000.0 },
            SourceEntry { term: "一下".into(), pinyin: "yi xia".into(), weight: 600_000.0 },
            SourceEntry { term: "下".into(), pinyin: "xia".into(), weight: 600_000.0 },
            SourceEntry { term: "大的".into(), pinyin: "da de".into(), weight: 100_000.0 },
            SourceEntry { term: "什么".into(), pinyin: "shen me".into(), weight: 500_000.0 },
            SourceEntry { term: "现在".into(), pinyin: "xian zai".into(), weight: 800_000.0 },
            SourceEntry { term: "我现在".into(), pinyin: "wo xian zai".into(), weight: 200_000.0 },
            SourceEntry { term: "你现在".into(), pinyin: "ni xian zai".into(), weight: 200_000.0 },
            SourceEntry { term: "好在".into(), pinyin: "hao zai".into(), weight: 80_000.0 },
            SourceEntry { term: "意在".into(), pinyin: "yi zai".into(), weight: 60_000.0 },
            SourceEntry { term: "问".into(), pinyin: "wen".into(), weight: 400_000.0 },
            SourceEntry { term: "问一下".into(), pinyin: "wen yi xia".into(), weight: 82_000.0 },
            SourceEntry { term: "改".into(), pinyin: "gai".into(), weight: 300_000.0 },
            SourceEntry { term: "改一下".into(), pinyin: "gai yi xia".into(), weight: 47_700.0 },
            SourceEntry { term: "试".into(), pinyin: "shi".into(), weight: 300_000.0 },
            SourceEntry { term: "试一下".into(), pinyin: "shi yi xia".into(), weight: 82_000.0 },
            SourceEntry { term: "坐".into(), pinyin: "zuo".into(), weight: 300_000.0 },
            SourceEntry { term: "坐下".into(), pinyin: "zuo xia".into(), weight: 139_644.0 },
            SourceEntry { term: "坐一下".into(), pinyin: "zuo yi xia".into(), weight: 40_800.0 },
            SourceEntry { term: "再坐".into(), pinyin: "zai zuo".into(), weight: 5_000.0 },
            SourceEntry { term: "写".into(), pinyin: "xie".into(), weight: 300_000.0 },
            SourceEntry { term: "写下".into(), pinyin: "xie xia".into(), weight: 100_294.0 },
            SourceEntry { term: "写一下".into(), pinyin: "xie yi xia".into(), weight: 39_900.0 },
            SourceEntry { term: "再写".into(), pinyin: "zai xie".into(), weight: 5_000.0 },
            SourceEntry { term: "放".into(), pinyin: "fang".into(), weight: 300_000.0 },
            SourceEntry { term: "放下".into(), pinyin: "fang xia".into(), weight: 218_348.0 },
            SourceEntry { term: "放一下".into(), pinyin: "fang yi xia".into(), weight: 38_000.0 },
            SourceEntry { term: "再放".into(), pinyin: "zai fang".into(), weight: 5_000.0 },
            SourceEntry { term: "他在".into(), pinyin: "ta zai".into(), weight: 500_000.0 },
            SourceEntry { term: "我在".into(), pinyin: "wo zai".into(), weight: 500_000.0 },
            // Carbon P0-1 & P1-2 guards: locative/temporal 2-char nouns (no word bigram with 一下),
            // lexical adverb `私下`, and directional/resultative `拍下` (1.43x > 1.30x).
            SourceEntry { term: "前面".into(), pinyin: "qian mian".into(), weight: 300_000.0 },
            SourceEntry { term: "后面".into(), pinyin: "hou mian".into(), weight: 300_000.0 },
            SourceEntry { term: "七点".into(), pinyin: "qi dian".into(), weight: 100_000.0 },
            SourceEntry { term: "下午".into(), pinyin: "xia wu".into(), weight: 400_000.0 },
            SourceEntry { term: "私".into(), pinyin: "si".into(), weight: 150_000.0 },
            SourceEntry { term: "私下".into(), pinyin: "si xia".into(), weight: 120_000.0 },
            SourceEntry { term: "拍".into(), pinyin: "pai".into(), weight: 300_000.0 },
            SourceEntry { term: "拍下".into(), pinyin: "pai xia".into(), weight: 65_000.0 },
            SourceEntry { term: "拍一下".into(), pinyin: "pai yi xia".into(), weight: 45_600.0 },
            SourceEntry { term: "再拍".into(), pinyin: "zai pai".into(), weight: 5_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(HybridLmBuildInput {
                words: vec![
                    ("<unk>".into(), 1e-6, 0.9),
                    ("<s>".into(), 1e-4, 0.9),
                    ("一下".into(), 0.05, 0.5),
                    ("前面".into(), 0.02, 0.5),
                    ("后面".into(), 0.02, 0.5),
                    ("七点".into(), 0.01, 0.5),
                    ("下午".into(), 0.02, 0.5),
                ],
                chars: vec![
                    ('\0', 1e-6, 0.9),
                    ('\x01', 1e-4, 0.9),
                    ('你', 0.05, 0.5),
                    ('在', 0.08, 0.5),
                    ('再', 0.02, 0.5),
                    ('核', 0.03, 0.5),
                    ('对', 0.03, 0.5),
                    ('一', 0.05, 0.5),
                    ('下', 0.05, 0.5),
                    ('前', 0.02, 0.5),
                    ('后', 0.02, 0.5),
                    ('七', 0.02, 0.5),
                ],
                word_bigrams: vec![],
                word_trigrams: vec![],
                // Deliberate high-PMI first-char bigrams (`前一/后一/七一/下一`) WITHOUT any word
                // bigram `(前面/后面/七点/下午, 一下)` to prove `word_pair_pmi` never falls back to char PMI.
                char_bigrams: vec![
                    (2, 3, 0.50, 0.2),
                    (2, 4, 0.10, 0.2),
                    (9, 7, 0.50, 0.2),  // 前 -> 一
                    (10, 7, 0.50, 0.2), // 后 -> 一
                    (11, 7, 0.50, 0.2), // 七 -> 一
                    (8, 7, 0.50, 0.2),  // 下 -> 一
                ],
                char_trigrams: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        let (c1, c2) = lm.char_context_state("");
        let mk = |term: &str, py: &str, terms: &[&str], tpy: &[&str]| Candidate {
            stable_id: 1,
            term: term.into(),
            pinyin: py.into(),
            weight: 10.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: py.split_ascii_whitespace().count(),
                total_syllables: py.split_ascii_whitespace().count(),
            },
            terms: terms.iter().map(|s| (*s).into()).collect(),
            term_pinyin: tpy.iter().map(|s| (*s).into()).collect(),
        };
        let mut pool_scores = HashMap::new();
        pool_scores.insert(("你再核对下".into(), "ni zai he dui xia".into()), (20.5, -18.6, 0.0));
        pool_scores.insert(("你再核对一下".into(), "ni zai he dui yi xia".into()), (24.0, -20.0, 0.0));
        let mut stem_cache = HashMap::new();
        let mut weight_cache = HashMap::new();

        // Positive M2-C1 & M2-B: soft calibration only (`marks_chimera == false`).
        let c_nizaiheduixia = mk("你在核对下", "ni zai he dui xia", &["你在", "核对", "下"], &["ni zai", "he dui", "xia"]);
        let (p1, ch1) = progressive_delimitative_and_cataphoric_xia_penalty(
            &lex, &lm, &c_nizaiheduixia, 22.2, -16.9, 0.0, 0.70, 0.50, 1.15, &pool_scores, (c1, c2), None, true,
            &mut stem_cache, &mut weight_cache,
        ).unwrap();
        assert!(p1 > 4.0 && !ch1, "你在核对下 must receive soft M2-C1 penalty without chimera, got ({p1}, {ch1})");

        let c_nizaiheduiyixia = mk("你在核对一下", "ni zai he dui yi xia", &["你在", "核对", "一下"], &["ni zai", "he dui", "yi xia"]);
        let (p2, ch2) = progressive_delimitative_and_cataphoric_xia_penalty(
            &lex, &lm, &c_nizaiheduiyixia, 25.7, -18.3, 0.0, 0.70, 0.50, 1.15, &pool_scores, (c1, c2), None, true,
            &mut stem_cache, &mut weight_cache,
        ).unwrap();
        assert!(p2 > 4.0 && !ch2, "你在核对一下 must receive soft M2-B penalty without chimera, got ({p2}, {ch2})");

        // Right-open context (`right_closed == false`, e.g. `你在核对下` + `"的方案"`) must return 0.0.
        let (p_open, ch_open) = progressive_delimitative_and_cataphoric_xia_penalty(
            &lex, &lm, &c_nizaiheduixia, 22.2, -16.9, 0.0, 0.70, 0.50, 1.15, &pool_scores, (c1, c2), None, false,
            &mut stem_cache, &mut weight_cache,
        ).unwrap();
        assert_eq!((p_open, ch_open), (0.0, false));

        // Carbon P1-2 guard: without a competing `'再'` twin in `pool_scores`, M2-B & M2-C1 must
        // return (0.0, false) rather than unilaterally dragging `'在'` below unrelated noise.
        let empty_pool_scores = HashMap::new();
        assert_eq!(
            progressive_delimitative_and_cataphoric_xia_penalty(
                &lex, &lm, &c_nizaiheduixia, 22.2, -16.9, 0.0, 0.70, 0.50, 1.15, &empty_pool_scores, (c1, c2), None, true,
                &mut stem_cache, &mut weight_cache,
            ).unwrap(),
            (0.0, false)
        );
        assert_eq!(
            progressive_delimitative_and_cataphoric_xia_penalty(
                &lex, &lm, &c_nizaiheduiyixia, 25.7, -18.3, 0.0, 0.70, 0.50, 1.15, &empty_pool_scores, (c1, c2), None, true,
                &mut stem_cache, &mut weight_cache,
            ).unwrap(),
            (0.0, false)
        );

        // All protection counterexamples MUST return strictly (0.0, false).
        let guards = [
            mk("在帮助下", "zai bang zhu xia", &["在", "帮助下"], &["zai", "bang zhu xia"]),
            mk("在指导下", "zai zhi dao xia", &["在", "指导下"], &["zai", "zhi dao xia"]),
            mk("你在帮助下", "ni zai bang zhu xia", &["你在", "帮助下"], &["ni zai", "bang zhu xia"]),
            mk("你在指导下", "ni zai zhi dao xia", &["你在", "指导下"], &["ni zai", "zhi dao xia"]),
            mk("在核对下", "zai he dui xia", &["在", "核对", "下"], &["zai", "he dui", "xia"]),
            mk("你在楼下", "ni zai lou xia", &["你在", "楼下"], &["ni zai", "lou xia"]),
            mk("你在地下", "ni zai di xia", &["你在", "地下"], &["ni zai", "di xia"]),
            mk("你在水下", "ni zai shui xia", &["你在", "水下"], &["ni zai", "shui xia"]),
            mk("在家看一下", "zai jia kan yi xia", &["在家", "看", "一下"], &["zai jia", "kan", "yi xia"]),
            mk("在线等一下", "zai xian deng yi xia", &["在线", "等", "一下"], &["zai xian", "deng", "yi xia"]),
            mk("在这看一下", "zai zhe kan yi xia", &["在", "这", "看一下"], &["zai", "zhe", "kan yi xia"]),
            mk("在本地测试一下", "zai ben di ce shi yi xia", &["在", "本地", "测试", "一下"], &["zai", "ben di", "ce shi", "yi xia"]),
            mk("在核对大的", "zai he dui da de", &["在", "核对", "大的"], &["zai", "he dui", "da de"]),
            mk("你在核对什么", "ni zai he dui shen me", &["你在", "核对", "什么"], &["ni zai", "he dui", "shen me"]),
            mk("正在核对一下", "zheng zai he dui yi xia", &["正在", "核对", "一下"], &["zheng zai", "he dui", "yi xia"]),
            // Round 1 P0-1 guards: non-pronominal lexical compounds ending in `'在'` (`现在/好在/意在`),
            // both glued and `1+1` split (`好|在|问一下`), plus split locative `在|家|看一下`.
            mk("我现在核对一下", "wo xian zai he dui yi xia", &["我现在", "核对", "一下"], &["wo xian zai", "he dui", "yi xia"]),
            mk("现在改一下", "xian zai gai yi xia", &["现在", "改", "一下"], &["xian zai", "gai", "yi xia"]),
            mk("我现在试一下", "wo xian zai shi yi xia", &["我现在", "试一下"], &["wo xian zai", "shi yi xia"]),
            mk("你现在试一下", "ni xian zai shi yi xia", &["你现在", "试一下"], &["ni xian zai", "shi yi xia"]),
            mk("好在问一下", "hao zai wen yi xia", &["好在", "问一下"], &["hao zai", "wen yi xia"]),
            mk("好在问一下", "hao zai wen yi xia", &["好", "在", "问一下"], &["hao", "zai", "wen yi xia"]),
            mk("意在核对一下", "yi zai he dui yi xia", &["意在", "核对", "一下"], &["yi zai", "he dui", "yi xia"]),
            mk("在家看一下", "zai jia kan yi xia", &["在", "家", "看一下"], &["zai", "jia", "kan yi xia"]),
            // Round 1 P1-3 & Carbon P0-1/P1-2 guards: directional/resultative `V下` (`坐下/写下/放下/拍下`),
            // lexical adverb `私下`, and 2-char locative/temporal nouns (`前面/后面/七点/下午`) whose
            // first char has high `char_pmi(c0, '一')` (`前一/后一/七一/下一`) without a real word bigram.
            mk("他在坐下", "ta zai zuo xia", &["他在", "坐下"], &["ta zai", "zuo xia"]),
            mk("他在写下", "ta zai xie xia", &["他在", "写下"], &["ta zai", "xie xia"]),
            mk("他在放下", "ta zai fang xia", &["他在", "放下"], &["ta zai", "fang xia"]),
            mk("他在拍下", "ta zai pai xia", &["他在", "拍下"], &["ta zai", "pai xia"]),
            mk("你在私下", "ni zai si xia", &["你在", "私下"], &["ni zai", "si xia"]),
            mk("我在前面下", "wo zai qian mian xia", &["我在", "前面", "下"], &["wo zai", "qian mian", "xia"]),
            mk("我在后面下", "wo zai hou mian xia", &["我在", "后面", "下"], &["wo zai", "hou mian", "xia"]),
            mk("我在七点下", "wo zai qi dian xia", &["我在", "七点", "下"], &["wo zai", "qi dian", "xia"]),
            mk("我在下午下", "wo zai xia wu xia", &["我在", "下午", "下"], &["wo zai", "xia wu", "xia"]),
        ];
        for g in &guards {
            let res = progressive_delimitative_and_cataphoric_xia_penalty(
                &lex, &lm, g, 20.0, -15.0, 0.0, 0.70, 0.50, 1.15, &pool_scores, (c1, c2), None, true,
                &mut stem_cache, &mut weight_cache,
            ).unwrap();
            assert_eq!(res, (0.0, false), "guard {} must receive (0.0, false), got {res:?}", g.term);
        }
    }

    #[test]
    fn dangling_cataphoric_yixia_penalizes_clause_final_verbs_but_protects_bounds_and_right_context() {
        let entries = vec![
            SourceEntry { term: "你在".into(), pinyin: "ni zai".into(), weight: 488_000.0 },
            SourceEntry { term: "请".into(), pinyin: "qing".into(), weight: 500_000.0 },
            SourceEntry { term: "确认".into(), pinyin: "que ren".into(), weight: 200_000.0 },
            SourceEntry { term: "确认以下".into(), pinyin: "que ren yi xia".into(), weight: 42_600.0 },
            SourceEntry { term: "确认一下".into(), pinyin: "que ren yi xia".into(), weight: 1_238.8 },
            SourceEntry { term: "一下".into(), pinyin: "yi xia".into(), weight: 600_000.0 },
            SourceEntry { term: "以下".into(), pinyin: "yi xia".into(), weight: 500_000.0 },
            SourceEntry { term: "一万元".into(), pinyin: "yi wan yuan".into(), weight: 50_000.0 },
            SourceEntry { term: "三年".into(), pinyin: "san nian".into(), weight: 80_000.0 },
            SourceEntry { term: "零度".into(), pinyin: "ling du".into(), weight: 30_000.0 },
            SourceEntry { term: "县".into(), pinyin: "xian".into(), weight: 100_000.0 },
            SourceEntry { term: "导出".into(), pinyin: "dao chu".into(), weight: 150_000.0 },
            SourceEntry { term: "导出一下".into(), pinyin: "dao chu yi xia".into(), weight: 500.0 },
            SourceEntry { term: "使用".into(), pinyin: "shi yong".into(), weight: 300_000.0 },
            SourceEntry { term: "使用一下".into(), pinyin: "shi yong yi xia".into(), weight: 800.0 },
            SourceEntry { term: "支持".into(), pinyin: "zhi chi".into(), weight: 300_000.0 },
            SourceEntry { term: "支持一下".into(), pinyin: "zhi chi yi xia".into(), weight: 1_200.0 },
            // Round 1 P0-2 guards: >=3-char nouns/roles/durations before `以下` whose trailing
            // char (`生/任/裁/钟`) would otherwise trigger `再生/再任/再裁` if sliced cross-word.
            SourceEntry { term: "五十分钟".into(), pinyin: "wu shi fen zhong".into(), weight: 40_000.0 },
            SourceEntry { term: "分钟".into(), pinyin: "fen zhong".into(), weight: 200_000.0 },
            SourceEntry { term: "研究生".into(), pinyin: "yan jiu sheng".into(), weight: 250_000.0 },
            SourceEntry { term: "大学生".into(), pinyin: "da xue sheng".into(), weight: 300_000.0 },
            SourceEntry { term: "小学生".into(), pinyin: "xiao xue sheng".into(), weight: 250_000.0 },
            SourceEntry { term: "副主任".into(), pinyin: "fu zhu ren".into(), weight: 150_000.0 },
            SourceEntry { term: "副总裁".into(), pinyin: "fu zong cai".into(), weight: 150_000.0 },
            SourceEntry { term: "生".into(), pinyin: "sheng".into(), weight: 400_000.0 },
            SourceEntry { term: "再生".into(), pinyin: "zai sheng".into(), weight: 60_000.0 },
            SourceEntry { term: "任".into(), pinyin: "ren".into(), weight: 300_000.0 },
            SourceEntry { term: "再任".into(), pinyin: "zai ren".into(), weight: 10_000.0 },
            SourceEntry { term: "裁".into(), pinyin: "cai".into(), weight: 100_000.0 },
            SourceEntry { term: "再裁".into(), pinyin: "zai cai".into(), weight: 5_000.0 },
            SourceEntry { term: "提供".into(), pinyin: "ti gong".into(), weight: 300_000.0 },
            SourceEntry { term: "在提供".into(), pinyin: "zai ti gong".into(), weight: 23_445.0 },
            SourceEntry { term: "提供一下".into(), pinyin: "ti gong yi xia".into(), weight: 5_796.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(HybridLmBuildInput {
                words: vec![("<unk>".into(), 1e-6, 0.9), ("<s>".into(), 1e-4, 0.9)],
                chars: vec![('\0', 1e-6, 0.9), ('\x01', 1e-4, 0.9)],
                word_bigrams: vec![],
                word_trigrams: vec![],
                char_bigrams: vec![],
                char_trigrams: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        let (c1, c2) = lm.char_context_state("");
        let pool_scores = HashMap::new();
        let mut stem_cache = HashMap::new();
        let mut weight_cache = HashMap::new();
        let mk = |term: &str, py: &str, terms: &[&str], tpy: &[&str]| Candidate {
            stable_id: 1,
            term: term.into(),
            pinyin: py.into(),
            weight: 10.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: py.split_ascii_whitespace().count(),
                total_syllables: py.split_ascii_whitespace().count(),
            },
            terms: terms.iter().map(|s| (*s).into()).collect(),
            term_pinyin: tpy.iter().map(|s| (*s).into()).collect(),
        };

        let c_niqueren = mk("你在确认以下", "ni zai que ren yi xia", &["你在", "确认以下"], &["ni zai", "que ren yi xia"]);
        let (p_ni, ch_ni) = progressive_delimitative_and_cataphoric_xia_penalty(
            &lex, &lm, &c_niqueren, 20.0, -15.0, 0.0, 0.70, 0.50, 1.15, &pool_scores, (c1, c2), None, true,
            &mut stem_cache, &mut weight_cache,
        ).unwrap();
        assert!(p_ni > 7.5 && ch_ni, "你在确认以下$ must receive hard M2-A chimera + glued_excess, got ({p_ni}, {ch_ni})");

        let c_qingqueren = mk("请确认以下", "qing que ren yi xia", &["请", "确认以下"], &["qing", "que ren yi xia"]);
        let (p_qing, ch_qing) = progressive_delimitative_and_cataphoric_xia_penalty(
            &lex, &lm, &c_qingqueren, 20.0, -15.0, 0.0, 0.70, 0.50, 1.15, &pool_scores, (c1, c2), None, true,
            &mut stem_cache, &mut weight_cache,
        ).unwrap();
        assert!(p_qing > 7.5 && ch_qing, "请确认以下$ must receive hard M2-A chimera, got ({p_qing}, {ch_qing})");

        // Right context (`内容` or `：`) disables right_closed -> 0.0.
        for right_ctx in ["内容", "：", ":"] {
            let right_closed = neural_closure_mode(right_ctx) != NeuralClosureMode::None
                && !right_ctx.trim_start().starts_with(['：', ':']);
            assert!(!right_closed, "right_ctx={right_ctx:?} must set right_closed=false");
            let res = progressive_delimitative_and_cataphoric_xia_penalty(
                &lex, &lm, &c_qingqueren, 20.0, -15.0, 0.0, 0.70, 0.50, 1.15, &pool_scores, (c1, c2), None, right_closed,
                &mut stem_cache, &mut weight_cache,
            ).unwrap();
            assert_eq!(res, (0.0, false));
        }

        // Quantitative / temporal / hierarchical bounds AND bare 4-syllable tech-doc `V以下`
        // (`导出以下 / 使用以下 / 支持以下`) MUST return (0.0, false).
        let bounds = [
            mk("一万元以下", "yi wan yuan yi xia", &["一万元", "以下"], &["yi wan yuan", "yi xia"]),
            mk("三年以下", "san nian yi xia", &["三年", "以下"], &["san nian", "yi xia"]),
            mk("零度以下", "ling du yi xia", &["零度", "以下"], &["ling du", "yi xia"]),
            mk("县以下", "xian yi xia", &["县", "以下"], &["xian", "yi xia"]),
            mk("导出以下", "dao chu yi xia", &["导出", "以下"], &["dao chu", "yi xia"]),
            mk("使用以下", "shi yong yi xia", &["使用", "以下"], &["shi yong", "yi xia"]),
            mk("支持以下", "zhi chi yi xia", &["支持", "以下"], &["zhi chi", "yi xia"]),
            mk("五十分钟以下", "wu shi fen zhong yi xia", &["五十分钟", "以下"], &["wu shi fen zhong", "yi xia"]),
            mk("研究生以下", "yan jiu sheng yi xia", &["研究生", "以下"], &["yan jiu sheng", "yi xia"]),
            mk("大学生以下", "da xue sheng yi xia", &["大学生", "以下"], &["da xue sheng", "yi xia"]),
            mk("小学生以下", "xiao xue sheng yi xia", &["小学生", "以下"], &["xiao xue sheng", "yi xia"]),
            mk("副主任以下", "fu zhu ren yi xia", &["副主任", "以下"], &["fu zhu ren", "yi xia"]),
            mk("副总裁以下", "fu zong cai yi xia", &["副总裁", "以下"], &["fu zong cai", "yi xia"]),
        ];
        for b in &bounds {
            let res = progressive_delimitative_and_cataphoric_xia_penalty(
                &lex, &lm, b, 20.0, -15.0, 0.0, 0.70, 0.50, 1.15, &pool_scores, (c1, c2), None, true,
                &mut stem_cache, &mut weight_cache,
            ).unwrap();
            assert_eq!(res, (0.0, false), "bound {} must return (0.0, false), got {res:?}", b.term);
        }

        // Glued 3-char `在<V>` before `以下` (`在提供|以下`) MUST still trigger M2-A.
        let c_zaitigong = mk("在提供以下", "zai ti gong yi xia", &["在提供", "以下"], &["zai ti gong", "yi xia"]);
        let (p_ztg, ch_ztg) = progressive_delimitative_and_cataphoric_xia_penalty(
            &lex, &lm, &c_zaitigong, 20.0, -15.0, 0.0, 0.70, 0.50, 1.15, &pool_scores, (c1, c2), None, true,
            &mut stem_cache, &mut weight_cache,
        ).unwrap();
        assert!(p_ztg >= 4.5 && ch_ztg, "在提供|以下$ must trigger M2-A chimera, got ({p_ztg}, {ch_ztg})");
    }

    #[test]
    fn stage25_and_stage3_handle_recall_only_exact_displaced_rank0_order_and_zai_frame_sibling() {
        let entries = vec![
            SourceEntry { term: "在".into(), pinyin: "zai".into(), weight: 9_000_000.0 },
            SourceEntry { term: "再".into(), pinyin: "zai".into(), weight: 1_200_000.0 },
            SourceEntry { term: "对比".into(), pinyin: "dui bi".into(), weight: 200_000.0 },
            SourceEntry { term: "下".into(), pinyin: "xia".into(), weight: 500_000.0 },
            SourceEntry { term: "你再".into(), pinyin: "ni zai".into(), weight: 91_000.0 },
            SourceEntry { term: "你在".into(), pinyin: "ni zai".into(), weight: 488_000.0 },
            SourceEntry { term: "看下".into(), pinyin: "kan xia".into(), weight: 50_000.0 },
        ];
        let lex = Lexicon::from_bytes(encode(&entries).unwrap()).unwrap();
        let lm = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(HybridLmBuildInput {
                words: vec![("<unk>".into(), 1e-6, 0.9), ("<s>".into(), 1e-4, 0.9)],
                chars: vec![('\0', 1e-6, 0.9), ('\x01', 1e-4, 0.9)],
                word_bigrams: vec![],
                word_trigrams: vec![],
                char_bigrams: vec![],
                char_trigrams: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        let personal = HashSet::new();

        // 1. RecallOnly pseudo-Exact unbinding on >= 4 syllables (`zai` phrases) vs short/Trusted/non-zai-4char Exact preservation.
        let exact_res = CandidateResolution {
            kind: CandidateResolutionKind::Exact,
            consumed_input_bytes: "nizaikanxia".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![Candidate {
                stable_id: 1,
                term: "你再看下".into(),
                pinyin: "ni zai kan xia".into(),
                weight: 1875.5,
                score_kind: CandidateScoreKind::LexiconFrequency,
                source_role: LexiconLayerRole::RecallOnly,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 4,
                    total_syllables: 4,
                },
                terms: vec!["你再看下".into()],
                term_pinyin: vec!["ni zai kan xia".into()],
            }],
        };
        let mut wt_recall_only = HashMap::new();
        wt_recall_only.insert("你再看下".to_owned(), false);
        assert!(!has_trusted_or_short_exact_anchor(&exact_res, &wt_recall_only, 4));
        assert!(has_trusted_or_short_exact_anchor(&exact_res, &wt_recall_only, 3));
        let mut wt_trusted = HashMap::new();
        wt_trusted.insert("一举两得".to_owned(), true);
        assert!(has_trusted_or_short_exact_anchor(&exact_res, &wt_trusted, 4));

        // 2. Stage 3 displaced rank0 ordering: low-scoring non-Trusted-whole rank0 must NOT jump
        //    ahead of a stronger clean rival (#2 > #3 by final_score).
        let mk_rc = |id: u64, term: &str, py: &str, terms: &[&str], tpy: &[&str], cov: usize, score: f32, pr: Option<usize>| RankedCandidate {
            candidate: Candidate {
                stable_id: id,
                term: term.into(),
                pinyin: py.into(),
                weight: score,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: cov,
                    total_syllables: py.split_ascii_whitespace().count(),
                },
                terms: terms.iter().map(|s| (*s).into()).collect(),
                term_pinyin: tpy.iter().map(|s| (*s).into()).collect(),
            },
            source: CandidateSource::Primary,
            primary_rank: pr,
            lexical_score: score,
            char_lp: -10.0,
            unknown_chars: false,
            covered_syllables: cov,
            stage1_score: score,
            struct_bonus: 0.0,
            neural_score: 0.0,
            neural_evaluated: false,
            neural_closure: None,
            neural_eos: None,
            neural_closure_bonus: 0.0,
            user_score: 0.0,
            subword_user_score: 0.0,
            final_score: score,
            is_personal: false,
            has_whole_entry: false,
            chimera_penalized: false,
            spoken_total_bonus: 0.0,
        };
        let mut c_top = mk_rc(1, "你再确认一下", "ni zai que ren yi xia", &["你再", "确认", "一下"], &["ni zai", "que ren", "yi xia"], 6, -33.0, Some(2));
        c_top.neural_closure = Some(-1.0);
        c_top.neural_eos = Some(-1.8);
        let c_rival = mk_rc(2, "你在确认一下", "ni zai que ren yi xia", &["你在", "确认", "一下"], &["ni zai", "que ren", "yi xia"], 6, -34.0, Some(1));
        let mut c_rank0 = mk_rc(3, "你在确认以下", "ni zai que ren yi xia", &["你在", "确认以下"], &["ni zai", "que ren yi xia"], 6, -38.5, Some(0));
        c_rank0.neural_closure = Some(-4.5);
        c_rank0.neural_eos = Some(-6.3);
        let res_dec = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "nizaiquerenyixia".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_rank0.candidate.clone()],
        };
        let rows_dec = vec![(c_rank0.candidate.clone(), "nizaiquerenyixia".len())];
        let mut req = base_request(&lex, &lm, &personal, "nizaiquerenyixia", &res_dec, &rows_dec);
        req.limit = 10;
        let out = stage3_format_window(&req, vec![c_rank0, c_rival, c_top], &HashMap::new(), 2, 6).unwrap();
        let terms: Vec<&str> = out.iter().map(|(c, _)| c.term.as_str()).collect();
        assert_eq!(terms[0], "你再确认一下");
        assert_eq!(terms[1], "你在确认一下", "stronger clean rival must precede collapsed displaced rank0, got {terms:?}");
        assert_eq!(terms[2], "你在确认以下", "displaced rank0 within fallback_window stays retained in score order, got {terms:?}");

        // 3. Stage 3 `is_zai_frame_sibling` preserves `再对比下` at #2 behind `在对比下` even when
        //    gap (5.1) slightly exceeds comp_window (4.8) but stays within comp_window + 2.5 (7.3).
        let c_zai1 = mk_rc(10, "在对比下", "zai dui bi xia", &["在", "对比", "下"], &["zai", "dui bi", "xia"], 2, -30.0, Some(0));
        let c_zai2 = mk_rc(11, "再对比下", "zai dui bi xia", &["再", "对比", "下"], &["zai", "dui bi", "xia"], 2, -35.1, Some(1));
        let res_zai = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "zaiduibixia".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_zai1.candidate.clone(), c_zai2.candidate.clone()],
        };
        let rows_zai = vec![
            (c_zai1.candidate.clone(), "zaiduibixia".len()),
            (c_zai2.candidate.clone(), "zaiduibixia".len()),
        ];
        let mut req_zai = base_request(&lex, &lm, &personal, "zaiduibixia", &res_zai, &rows_zai);
        req_zai.limit = 10;
        let out_zai = stage3_format_window(&req_zai, vec![c_zai1, c_zai2], &HashMap::new(), 0, 4).unwrap();
        let terms_zai: Vec<&str> = out_zai.iter().map(|(c, _)| c.term.as_str()).collect();
        assert_eq!(&terms_zai[0..2], &["在对比下", "再对比下"], "got {terms_zai:?}");

        // 4. Coordinating-conjunction split-word PMI suppression fires ONLY after `<Pron>在/在/再`
        //    (`你在|和|对虾` splitting `核对`), protecting legitimate coordination (`和|朝鲜`, `网联|和|电动`).
        let coord_entries = vec![
            SourceEntry { term: "和".into(), pinyin: "he".into(), weight: 500_000.0 },
            SourceEntry { term: "朝鲜".into(), pinyin: "chao xian".into(), weight: 200_000.0 },
            SourceEntry { term: "何超".into(), pinyin: "he chao".into(), weight: 100_000.0 },
            SourceEntry { term: "贤".into(), pinyin: "xian".into(), weight: 50_000.0 },
            SourceEntry { term: "网联".into(), pinyin: "wang lian".into(), weight: 80_000.0 },
            SourceEntry { term: "电动".into(), pinyin: "dian dong".into(), weight: 200_000.0 },
            SourceEntry { term: "核电".into(), pinyin: "he dian".into(), weight: 120_000.0 },
            SourceEntry { term: "动".into(), pinyin: "dong".into(), weight: 100_000.0 },
            SourceEntry { term: "你在".into(), pinyin: "ni zai".into(), weight: 488_000.0 },
            SourceEntry { term: "我在".into(), pinyin: "wo zai".into(), weight: 500_000.0 },
            SourceEntry { term: "他在".into(), pinyin: "ta zai".into(), weight: 500_000.0 },
            SourceEntry { term: "核对".into(), pinyin: "he dui".into(), weight: 150_000.0 },
            SourceEntry { term: "核对一下".into(), pinyin: "he dui yi xia".into(), weight: 3_000.0 },
            SourceEntry { term: "对虾".into(), pinyin: "dui xia".into(), weight: 2_018.0 },
            SourceEntry { term: "下".into(), pinyin: "xia".into(), weight: 500_000.0 },
            SourceEntry { term: "合适".into(), pinyin: "he shi".into(), weight: 200_000.0 },
            SourceEntry { term: "室友".into(), pinyin: "shi you".into(), weight: 15_000.0 },
            SourceEntry { term: "有".into(), pinyin: "you".into(), weight: 500_000.0 },
            SourceEntry { term: "合同".into(), pinyin: "he tong".into(), weight: 200_000.0 },
            SourceEntry { term: "同伴".into(), pinyin: "tong ban".into(), weight: 15_000.0 },
            SourceEntry { term: "版".into(), pinyin: "ban".into(), weight: 100_000.0 },
        ];
        let coord_lex = Lexicon::from_bytes(encode(&coord_entries).unwrap()).unwrap();
        let coord_lm = HybridLanguageModel::from_bytes(
            encode_hybrid_lm(HybridLmBuildInput {
                words: vec![
                    ("<unk>".into(), 1e-6, 0.9),
                    ("<s>".into(), 1e-4, 0.9),
                    ("和".into(), 0.05, 0.5),
                    ("朝鲜".into(), 0.01, 0.5),
                    ("网联".into(), 0.01, 0.5),
                    ("电动".into(), 0.01, 0.5),
                    ("你在".into(), 0.04, 0.5),
                    ("对虾".into(), 0.005, 0.5),
                ],
                chars: vec![
                    ('\0', 1e-6, 0.9),
                    ('\x01', 1e-4, 0.9),
                    ('和', 0.05, 0.5),
                    ('朝', 0.02, 0.5),
                    ('鲜', 0.02, 0.5),
                    ('何', 0.02, 0.5),
                    ('超', 0.02, 0.5),
                    ('贤', 0.02, 0.5),
                    ('网', 0.02, 0.5),
                    ('联', 0.02, 0.5),
                    ('电', 0.02, 0.5),
                    ('动', 0.02, 0.5),
                    ('核', 0.02, 0.5),
                    ('你', 0.04, 0.5),
                    ('在', 0.06, 0.5),
                    ('对', 0.03, 0.5),
                    ('虾', 0.01, 0.5),
                    ('下', 0.04, 0.5),
                ],
                // Positive PMI for all three pairs so we can observe exact suppression vs preservation.
                word_bigrams: vec![
                    (2, 3, 0.40, 0.2), // 和 -> 朝鲜
                    (2, 5, 0.40, 0.2), // 和 -> 电动
                    (2, 7, 0.40, 0.2), // 和 -> 对虾
                ],
                word_trigrams: vec![],
                char_bigrams: vec![],
                char_trigrams: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        let slots = StructuredContextSlots::default();
        // 4a. `和|朝鲜` (leading `i == 0`) keeps full positive PMI even with `何超|贤` in pool.
        let c_he_cx = mk_rc(20, "和朝鲜", "he chao xian", &["和", "朝鲜"], &["he", "chao xian"], 2, 10.0, Some(0)).candidate;
        let c_hechao = mk_rc(21, "何超贤", "he chao xian", &["何超", "贤"], &["he chao", "xian"], 2, 10.0, Some(1)).candidate;
        let bl_cx = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "hechaoxian".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_he_cx.clone(), c_hechao.clone()],
        };
        let rows_cx = vec![(c_he_cx.clone(), "hechaoxian".len()), (c_hechao.clone(), "hechaoxian".len())];
        let req_cx = base_request(&coord_lex, &coord_lm, &personal, "hechaoxian", &bl_cx, &rows_cx);
        let crows_cx: Vec<(usize, &Candidate)> = rows_cx.iter().enumerate().map(|(i, (c, _))| (i, c)).collect();
        let (scored_cx, _, _) = stage1_collect_and_score(&req_cx, &crows_cx, "", "", 0.0, false, false, 3, &slots).unwrap();
        let s_he_cx = scored_cx.iter().find(|r| r.candidate.term == "和朝鲜").unwrap();
        let expected_cx_pmi = coord_lm.score_word_pmi_with_state(None, 1, &c_he_cx.terms);
        assert!(expected_cx_pmi > 1.0);
        assert!(
            (s_he_cx.stage1_score - (s_he_cx.lexical_score + 0.70 * s_he_cx.char_lp + 0.50 * expected_cx_pmi)).abs() < 0.05,
            "和|朝鲜 must retain full positive PMI, s1={} lex={} clp={} pmi={}",
            s_he_cx.stage1_score, s_he_cx.lexical_score, s_he_cx.char_lp, expected_cx_pmi
        );
        // 4b. `网联|和|电动` (noun left conjunct) keeps full positive PMI even with `核电` in pool.
        let c_wl_dd = mk_rc(22, "网联和电动", "wang lian he dian dong", &["网联", "和", "电动"], &["wang lian", "he", "dian dong"], 4, 15.0, Some(0)).candidate;
        let c_wl_hd = mk_rc(23, "网联核电动", "wang lian he dian dong", &["网联", "核电", "动"], &["wang lian", "he dian", "dong"], 4, 15.0, Some(1)).candidate;
        let bl_wl = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "wanglianhediandong".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_wl_dd.clone(), c_wl_hd.clone()],
        };
        let rows_wl = vec![(c_wl_dd.clone(), "wanglianhediandong".len()), (c_wl_hd.clone(), "wanglianhediandong".len())];
        let req_wl = base_request(&coord_lex, &coord_lm, &personal, "wanglianhediandong", &bl_wl, &rows_wl);
        let crows_wl: Vec<(usize, &Candidate)> = rows_wl.iter().enumerate().map(|(i, (c, _))| (i, c)).collect();
        let (scored_wl, _, _) = stage1_collect_and_score(&req_wl, &crows_wl, "", "", 0.0, false, false, 5, &slots).unwrap();
        let s_wl_dd = scored_wl.iter().find(|r| r.candidate.term == "网联和电动").unwrap();
        let expected_wl_pmi = coord_lm.score_word_pmi_with_state(None, 1, &c_wl_dd.terms);
        assert!(expected_wl_pmi > 1.0);
        assert!(
            (s_wl_dd.stage1_score - (s_wl_dd.lexical_score + 0.70 * s_wl_dd.char_lp + 0.50 * expected_wl_pmi)).abs() < 0.05,
            "网联|和|电动 must retain full positive PMI"
        );
        // 4c. `你在|和|对虾` (preceded by `你在`, splitting `核对`) MUST suppress stolen `和->对虾` PMI.
        let c_ni_dx = mk_rc(24, "你在和对虾", "ni zai he dui xia", &["你在", "和", "对虾"], &["ni zai", "he", "dui xia"], 4, 15.0, Some(0)).candidate;
        let c_ni_hd = mk_rc(25, "你在核对下", "ni zai he dui xia", &["你在", "核对", "下"], &["ni zai", "he dui", "xia"], 4, 15.0, Some(1)).candidate;
        let bl_dx = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "nizaiheduixia".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_ni_dx.clone(), c_ni_hd.clone()],
        };
        let rows_dx = vec![(c_ni_dx.clone(), "nizaiheduixia".len()), (c_ni_hd.clone(), "nizaiheduixia".len())];
        let req_dx = base_request(&coord_lex, &coord_lm, &personal, "nizaiheduixia", &bl_dx, &rows_dx);
        let crows_dx: Vec<(usize, &Candidate)> = rows_dx.iter().enumerate().map(|(i, (c, _))| (i, c)).collect();
        let (scored_dx, _, _) = stage1_collect_and_score(&req_dx, &crows_dx, "", "", 0.0, false, false, 5, &slots).unwrap();
        let s_ni_dx = scored_dx.iter().find(|r| r.candidate.term == "你在和对虾").unwrap();
        let raw_dx_pmi = coord_lm.score_word_pmi_with_state(None, 1, &c_ni_dx.terms);
        assert!(raw_dx_pmi > 1.0);
        assert!(
            s_ni_dx.stage1_score < s_ni_dx.lexical_score + 0.70 * s_ni_dx.char_lp + 0.05,
            "你在|和|对虾 must suppress stolen positive PMI (raw_pmi={raw_dx_pmi}), got s1={} vs base={}",
            s_ni_dx.stage1_score, s_ni_dx.lexical_score + 0.70 * s_ni_dx.char_lp
        );
        assert!(
            s_ni_dx.chimera_penalized,
            "你在|和|对虾 splitting delimitative verb 核对 with xia tail must mark chimera"
        );
        // 4c-2. Merged 2-syl `他们|在和|对虾` and singleton-split `他们|在|和|对|虾`
        //       splitting `核对|下` MUST both mark chimera.
        let c_tm_dx = mk_rc(240, "他们在和对虾", "ta men zai he dui xia", &["他们", "在和", "对虾"], &["ta men", "zai he", "dui xia"], 6, 15.0, Some(0)).candidate;
        let c_tm_dx_split = mk_rc(242, "他们在和对虾", "ta men zai he dui xia", &["他们", "在", "和", "对", "虾"], &["ta men", "zai", "he", "dui", "xia"], 6, 15.0, Some(1)).candidate;
        let c_tm_hd = mk_rc(241, "他们在核对下", "ta men zai he dui xia", &["他们", "在", "核对", "下"], &["ta men", "zai", "he dui", "xia"], 6, 15.0, Some(2)).candidate;
        let bl_tmdx = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "tamenzaiheduixia".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_tm_dx.clone(), c_tm_hd.clone()],
        };
        let rows_tmdx = vec![(c_tm_dx.clone(), "tamenzaiheduixia".len()), (c_tm_hd.clone(), "tamenzaiheduixia".len())];
        let req_tmdx = base_request(&coord_lex, &coord_lm, &personal, "tamenzaiheduixia", &bl_tmdx, &rows_tmdx);
        let crows_tmdx: Vec<(usize, &Candidate)> = rows_tmdx.iter().enumerate().map(|(i, (c, _))| (i, c)).collect();
        let (scored_tmdx, _, _) = stage1_collect_and_score(&req_tmdx, &crows_tmdx, "", "", 0.0, false, false, 6, &slots).unwrap();
        let s_tm_dx = scored_tmdx.iter().find(|r| r.candidate.term == "他们在和对虾").unwrap();
        assert!(
            s_tm_dx.chimera_penalized,
            "他们|在和|对虾 splitting delimitative verb 核对 with xia tail must mark chimera"
        );
        let bl_tmdx_s = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "tamenzaiheduixia".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_tm_dx_split.clone(), c_tm_hd.clone()],
        };
        let rows_tmdx_s = vec![(c_tm_dx_split.clone(), "tamenzaiheduixia".len()), (c_tm_hd.clone(), "tamenzaiheduixia".len())];
        let req_tmdx_s = base_request(&coord_lex, &coord_lm, &personal, "tamenzaiheduixia", &bl_tmdx_s, &rows_tmdx_s);
        let crows_tmdx_s: Vec<(usize, &Candidate)> = rows_tmdx_s.iter().enumerate().map(|(i, (c, _))| (i, c)).collect();
        let (scored_tmdx_s, _, _) = stage1_collect_and_score(&req_tmdx_s, &crows_tmdx_s, "", "", 0.0, false, false, 6, &slots).unwrap();
        let s_tm_dx_s = scored_tmdx_s.iter().find(|r| r.candidate.term == "他们在和对虾").unwrap();
        assert!(
            s_tm_dx_s.chimera_penalized,
            "他们|在|和|对|虾 splitting delimitative verb 核对 with xia tail must mark chimera"
        );

        // 4d. Round 2 P0-1 guard: incremental `<Pron>在|和|<人物>$` (`我在和室友`, `他在和同伴`)
        //     must NEVER be marked `chimera_penalized` even when `合适`/`合同` is in pool.
        let c_wo_sy = mk_rc(26, "我在和室友", "wo zai he shi you", &["我在", "和", "室友"], &["wo zai", "he", "shi you"], 4, 15.0, Some(0)).candidate;
        let c_wo_hs = mk_rc(27, "我在合适有", "wo zai he shi you", &["我在", "合适", "有"], &["wo zai", "he shi", "you"], 4, 15.0, Some(1)).candidate;
        let bl_sy = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "wozaiheshiyou".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_wo_sy.clone(), c_wo_hs.clone()],
        };
        let rows_sy = vec![(c_wo_sy.clone(), "wozaiheshiyou".len()), (c_wo_hs.clone(), "wozaiheshiyou".len())];
        let req_sy = base_request(&coord_lex, &coord_lm, &personal, "wozaiheshiyou", &bl_sy, &rows_sy);
        let crows_sy: Vec<(usize, &Candidate)> = rows_sy.iter().enumerate().map(|(i, (c, _))| (i, c)).collect();
        let (scored_sy, _, _) = stage1_collect_and_score(&req_sy, &crows_sy, "", "", 0.0, false, false, 5, &slots).unwrap();
        let s_wo_sy = scored_sy.iter().find(|r| r.candidate.term == "我在和室友").unwrap();
        assert!(!s_wo_sy.chimera_penalized, "我在|和|室友 must NOT be chimera-penalized");

        let c_ta_tb = mk_rc(28, "他在和同伴", "ta zai he tong ban", &["他在", "和", "同伴"], &["ta zai", "he", "tong ban"], 4, 15.0, Some(0)).candidate;
        let c_ta_ht = mk_rc(29, "他在合同版", "ta zai he tong ban", &["他在", "合同", "版"], &["ta zai", "he tong", "ban"], 4, 15.0, Some(1)).candidate;
        let bl_tb = CandidateResolution {
            kind: CandidateResolutionKind::Decoded,
            consumed_input_bytes: "tazaihetongban".len(),
            correction_count: 0,
            correction_cost: 0,
            correction: None,
            candidates: vec![c_ta_tb.clone(), c_ta_ht.clone()],
        };
        let rows_tb = vec![(c_ta_tb.clone(), "tazaihetongban".len()), (c_ta_ht.clone(), "tazaihetongban".len())];
        let req_tb = base_request(&coord_lex, &coord_lm, &personal, "tazaihetongban", &bl_tb, &rows_tb);
        let crows_tb: Vec<(usize, &Candidate)> = rows_tb.iter().enumerate().map(|(i, (c, _))| (i, c)).collect();
        let (scored_tb, _, _) = stage1_collect_and_score(&req_tb, &crows_tb, "", "", 0.0, false, false, 5, &slots).unwrap();
        let s_ta_tb = scored_tb.iter().find(|r| r.candidate.term == "他在和同伴").unwrap();
        assert!(!s_ta_tb.chimera_penalized, "他在|和|同伴 must NOT be chimera-penalized");

        // 5. Round 2 P1-2 guard: `apply_zai_twin_neural_prior_calibration` must NOT credit a
        //    `'再'` twin that only inherited the unscored `floor` (`neural_evaluated == false`),
        //    and MUST credit the exact neural gap when both twins have `neural_evaluated == true`.
        let mut r_zai_eval = mk_rc(30, "他在核对下", "ta zai he dui xia", &["他", "在", "核对", "下"], &["ta", "zai", "he dui", "xia"], 2, -65.0, Some(0));
        r_zai_eval.neural_score = -27.45;
        r_zai_eval.neural_evaluated = true;
        let mut r_zai2_floor = mk_rc(31, "他再核对下", "ta zai he dui xia", &["他", "再", "核对", "下"], &["ta", "zai", "he dui", "xia"], 2, -120.0, None);
        r_zai2_floor.neural_score = -55.0; // depressed fallback floor
        r_zai2_floor.neural_evaluated = false;
        let mut pair_floor = vec![r_zai_eval.clone(), r_zai2_floor];
        apply_zai_twin_neural_prior_calibration(&mut pair_floor, &[true, false], 2.25, false);
        assert!(
            (pair_floor[1].final_score - (-120.0)).abs() < 1e-4,
            "unscored floor twin (neural_evaluated=false) must receive 0.0 boost, got {}",
            pair_floor[1].final_score
        );

        let mut r_zai2_eval = mk_rc(32, "他再核对下", "ta zai he dui xia", &["他", "再", "核对", "下"], &["ta", "zai", "he dui", "xia"], 2, -76.08, None);
        r_zai2_eval.neural_score = -33.91;
        r_zai2_eval.neural_evaluated = true;
        // 5b. Carbon P1-2: with Han left context (`han_ctx = true`), calibration must stay 0.0.
        let mut pair_ctx = vec![r_zai_eval.clone(), r_zai2_eval.clone()];
        apply_zai_twin_neural_prior_calibration(&mut pair_ctx, &[true, false], 2.25, true);
        assert!((pair_ctx[1].final_score - (-76.08)).abs() < 1e-4);

        // 5c. Carbon P1-2: when closure is active and `zai2.neural_closure < zai.neural_closure - 0.5`,
        //     calibration must respect the neural `<eos>` veto (0.0 boost).
        let mut r_zai_clo = r_zai_eval.clone();
        r_zai_clo.neural_closure = Some(-2.87);
        let mut r_zai2_bad_clo = r_zai2_eval.clone();
        r_zai2_bad_clo.neural_closure = Some(-5.21);
        let mut pair_bad_clo = vec![r_zai_clo.clone(), r_zai2_bad_clo];
        apply_zai_twin_neural_prior_calibration(&mut pair_bad_clo, &[true, false], 2.25, false);
        assert!((pair_bad_clo[1].final_score - (-76.08)).abs() < 1e-4);

        // 5d. Carbon P1-2: 1st/2nd person (`你再核对下`) must NOT receive 3rd-person BOS boost.
        let mut r_ni_zai = mk_rc(33, "你在核对下", "ni zai he dui xia", &["你在", "核对", "下"], &["ni zai", "he dui", "xia"], 4, -60.0, Some(0));
        r_ni_zai.neural_score = -25.0;
        r_ni_zai.neural_evaluated = true;
        let mut r_ni_zai2 = mk_rc(34, "你再核对下", "ni zai he dui xia", &["你再", "核对", "下"], &["ni zai", "he dui", "xia"], 4, -65.0, None);
        r_ni_zai2.neural_score = -29.0;
        r_ni_zai2.neural_evaluated = true;
        let mut pair_ni = vec![r_ni_zai, r_ni_zai2];
        apply_zai_twin_neural_prior_calibration(&mut pair_ni, &[true, false], 2.25, false);
        assert!((pair_ni[1].final_score - (-65.0)).abs() < 1e-4);

        // 5e. Cold-start 3rd-person evaluated twin with healthy closure (`c2 >= c1 - 0.5`) receives bounded boost.
        let mut r_zai2_ok_clo = r_zai2_eval;
        r_zai2_ok_clo.neural_closure = Some(-3.10);
        let mut pair_eval = vec![r_zai_clo, r_zai2_ok_clo];
        apply_zai_twin_neural_prior_calibration(&mut pair_eval, &[true, false], 2.25, false);
        let expected_boost = (2.25 * (-27.45_f32 - (-33.91_f32))).clamp(0.0, 11.5);
        assert!(
            (pair_eval[1].final_score - (-76.08 + expected_boost)).abs() < 1e-3,
            "evaluated 3rd-person BOS twin pair must receive bounded neural prior offset {expected_boost}, got {}",
            pair_eval[1].final_score - (-76.08)
        );
    }
}
