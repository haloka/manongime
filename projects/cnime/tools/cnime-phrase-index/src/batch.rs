use crate::{Candidate, CompactPhraseIndex, process_memory};
use cnime_ngram::runtime::Int8ShortlistRanker;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

const CORE_POOL_LIMIT: usize = 512;
const POOL_LIMIT: usize = 640;
const LEGACY_SHORTLIST_FEATURES: usize = 4096;
const R11_SHORTLIST_FEATURES: usize = 8192;
const NOVEL_SHORTLIST_FEATURES: usize = 65_535;
const R11_FUSION_CALIBRATION_SCHEMA: &str = "cnime-nextword-r11-fusion-calibration-v1";
const PRODUCT_CONTEXT_SUFFIX_CHARS: usize = 16;
const PRODUCT_PREDICTION_CACHE_ENTRIES: usize = 64;

#[derive(Clone, Debug, Serialize)]
pub struct ProductPrediction {
    pub term: String,
    pub span: u8,
    pub rank: usize,
    pub heuristic_score: f64,
}

#[derive(Debug)]
pub struct ProductNextwordRuntime {
    index: CompactPhraseIndex,
    ranker: Int8ShortlistRanker,
    calibration: FusionCalibration,
    tokenizer: Option<ProductTokenizer>,
    prediction_cache: Mutex<VecDeque<PredictionCacheEntry>>,
}

#[derive(Clone, Debug)]
struct PredictionCacheEntry {
    domain: String,
    context_tokens: Vec<String>,
    limit_per_span: usize,
    predictions: Vec<ProductPrediction>,
}

impl ProductNextwordRuntime {
    pub fn open(
        index_path: &Path,
        ranker_path: &Path,
        calibration_path: &Path,
        expected_ranker_sha256: &str,
    ) -> io::Result<Self> {
        Self::open_with_tokenizer(
            index_path,
            ranker_path,
            calibration_path,
            expected_ranker_sha256,
            None,
        )
    }

    pub fn open_with_tokenizer(
        index_path: &Path,
        ranker_path: &Path,
        calibration_path: &Path,
        expected_ranker_sha256: &str,
        tokenizer_path: Option<&Path>,
    ) -> io::Result<Self> {
        let index = CompactPhraseIndex::open(index_path)?;
        let ranker = Int8ShortlistRanker::read(ranker_path)?;
        let calibration = FusionCalibration::read(calibration_path)?;
        if !matches!(ranker.feature_schema(), 1 | 2)
            || !matches!(
                (ranker.feature_schema(), ranker.feature_count()),
                (1, R11_SHORTLIST_FEATURES) | (2, NOVEL_SHORTLIST_FEATURES)
            )
            || calibration.feature_schema != ranker.feature_schema()
            || !calibration
                .ranker_sha256
                .eq_ignore_ascii_case(expected_ranker_sha256)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "product nextword ranker and calibration are incompatible",
            ));
        }
        Ok(Self {
            index,
            ranker,
            calibration,
            tokenizer: tokenizer_path.map(ProductTokenizer::read).transpose()?,
            prediction_cache: Mutex::new(VecDeque::with_capacity(PRODUCT_PREDICTION_CACHE_ENTRIES)),
        })
    }

    pub fn mapped_bytes(&self) -> usize {
        self.index.mapped_bytes()
    }

    pub fn ranker_feature_count(&self) -> usize {
        self.ranker.feature_count()
    }

    pub fn ranker_feature_schema(&self) -> u32 {
        self.ranker.feature_schema()
    }

    pub fn tokenizer_vocabulary_size(&self) -> usize {
        self.tokenizer
            .as_ref()
            .map_or(0, |tokenizer| tokenizer.len())
    }

    pub fn tokenize_context(&self, context: &str) -> Vec<String> {
        self.tokenizer.as_ref().map_or_else(
            || fallback_context_tokens(context),
            |tokenizer| tokenizer.tokenize_suffix(context),
        )
    }

    pub fn predict(
        &self,
        domain: &str,
        context_tokens: &[String],
        span: u8,
        limit: usize,
    ) -> io::Result<Vec<ProductPrediction>> {
        self.predict_spans(domain, context_tokens, &[span], limit)
    }

    /// Predicts all supported output spans while building the retrieval union only once.
    ///
    /// Product decode needs one-, two-, and three-token evidence for the same context. Keeping
    /// that request atomic avoids repeating the mmap lookups and shortlist construction three
    /// times on every keystroke.
    pub fn predict_all(
        &self,
        domain: &str,
        context_tokens: &[String],
        limit_per_span: usize,
    ) -> io::Result<Vec<ProductPrediction>> {
        if let Some(predictions) = self
            .prediction_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|entry| {
                entry.domain == domain
                    && entry.context_tokens == context_tokens
                    && entry.limit_per_span == limit_per_span
            })
            .map(|entry| entry.predictions.clone())
        {
            return Ok(predictions);
        }
        let predictions = self.predict_spans(domain, context_tokens, &[1, 2, 3], limit_per_span)?;
        let mut cache = self
            .prediction_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.len() == PRODUCT_PREDICTION_CACHE_ENTRIES {
            cache.pop_front();
        }
        cache.push_back(PredictionCacheEntry {
            domain: domain.to_owned(),
            context_tokens: context_tokens.to_vec(),
            limit_per_span,
            predictions: predictions.clone(),
        });
        Ok(predictions)
    }

    /// Returns cheap observed continuation evidence for an already tokenized word context.
    ///
    /// Abbreviation decoding needs to compare many lattice edges and cannot run the full
    /// 512-candidate shortlist model for every partial state. This bounded lookup reuses only the
    /// direct one- through four-token phrase-index sections; the ordinary nextword API remains the
    /// final product reranker for full-pinyin candidates.
    pub fn continuation_scores(
        &self,
        context_tokens: &[String],
    ) -> io::Result<Vec<ProductPrediction>> {
        if context_tokens.is_empty()
            || context_tokens
                .iter()
                .any(|token| token.is_empty() || token.chars().count() > 64)
        {
            return Ok(Vec::new());
        }
        let mut scores = HashMap::<(String, u8), f64>::new();
        for order in 1..=context_tokens.len().min(4) {
            let section = order as u32;
            for candidate in self.index.query_limit(
                section,
                &context_tokens[context_tokens.len() - order..],
                256,
            )? {
                let evidence = source_weight(&format!("word{order}"))
                    * f64::from(candidate.score_q)
                    / 63.0
                    / (4.0 + candidate.rank as f64);
                *scores.entry((candidate.term, candidate.span)).or_default() += evidence;
            }
        }
        let mut ranked = scores
            .into_iter()
            .map(|((term, span), heuristic_score)| ProductPrediction {
                term,
                span,
                rank: 0,
                heuristic_score,
            })
            .collect::<Vec<_>>();
        ranked.sort_by(|left, right| {
            right
                .heuristic_score
                .total_cmp(&left.heuristic_score)
                .then_with(|| left.term.cmp(&right.term))
                .then_with(|| left.span.cmp(&right.span))
        });
        ranked.truncate(256);
        for (rank, prediction) in ranked.iter_mut().enumerate() {
            prediction.rank = rank + 1;
        }
        Ok(ranked)
    }

    fn predict_spans(
        &self,
        domain: &str,
        context_tokens: &[String],
        spans: &[u8],
        limit_per_span: usize,
    ) -> io::Result<Vec<ProductPrediction>> {
        if domain.is_empty()
            || context_tokens.is_empty()
            || spans.is_empty()
            || spans.iter().any(|span| !matches!(span, 1..=3))
            || !(1..=POOL_LIMIT).contains(&limit_per_span)
            || context_tokens
                .iter()
                .any(|token| token.is_empty() || token.chars().count() > 64)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid product nextword request",
            ));
        }
        let case = BatchCase {
            schema: "cnime-nextword-product-request-v1".to_owned(),
            case_id: "product".to_owned(),
            split: "product".to_owned(),
            domain: domain.to_owned(),
            context_tokens: context_tokens.to_vec(),
            gold: Gold {
                two: None,
                three: None,
            },
            baseline: Vec::new(),
            hybrid: Vec::new(),
        };
        let pools = build_pools(&self.index, &case)?;
        let mut predictions = Vec::with_capacity(spans.len() * limit_per_span);
        for &span in spans {
            let mut selected = select_pool(&pools[&span]);
            if span == 2 {
                rerank_selected_pool(
                    &case,
                    span,
                    &mut selected,
                    &self.ranker,
                    ResidualRerankConfig {
                        general_scale: self.calibration.residual_scale(domain),
                        novel_scale: self.calibration.novel_scale(domain),
                        novel_activation_margin: self.calibration.novel_activation_margin,
                        novel_maximum_base_margin: self.calibration.novel_maximum_base_margin,
                    },
                )?;
            }
            predictions.extend(selected.into_iter().take(limit_per_span).enumerate().map(
                |(rank, candidate)| ProductPrediction {
                    term: candidate.term,
                    span,
                    rank: rank + 1,
                    heuristic_score: candidate.heuristic,
                },
            ));
        }
        Ok(predictions)
    }
}

#[derive(Debug)]
struct ProductTokenizer {
    frequencies: HashMap<String, f64>,
    total_frequency_ln: f64,
    maximum_token_characters: usize,
}

impl ProductTokenizer {
    fn read(path: &Path) -> io::Result<Self> {
        Self::from_reader(File::open(path)?)
    }

    fn from_reader(reader: impl Read) -> io::Result<Self> {
        let mut frequencies = HashMap::<String, f64>::new();
        let mut maximum_token_characters = 1_usize;
        let mut lines = BufReader::new(reader).lines();
        if lines.next().transpose()?.as_deref() != Some("id\ttoken\ttrain_count") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid product tokenizer vocabulary header",
            ));
        }
        for line in lines {
            let line = line?;
            let mut fields = line.split('\t');
            let Some(_id) = fields.next() else { continue };
            let Some(token) = fields.next() else { continue };
            let Some(count) = fields.next() else { continue };
            if fields.next().is_some()
                || token.starts_with('<')
                || token.chars().any(char::is_whitespace)
            {
                continue;
            }
            let characters = token.chars().count();
            let Ok(count) = count.parse::<u64>() else {
                continue;
            };
            if count == 0 || !(1..=PRODUCT_CONTEXT_SUFFIX_CHARS).contains(&characters) {
                continue;
            }
            maximum_token_characters = maximum_token_characters.max(characters);
            frequencies
                .entry(token.to_owned())
                .and_modify(|value| *value += count as f64)
                .or_insert(count as f64);
        }
        if frequencies.len() < 16 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "product tokenizer vocabulary is too small",
            ));
        }
        let total_frequency = frequencies.values().sum::<f64>();
        if !total_frequency.is_finite() || total_frequency <= 0.0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "product tokenizer vocabulary has invalid frequencies",
            ));
        }
        Ok(Self {
            frequencies,
            total_frequency_ln: total_frequency.ln(),
            maximum_token_characters,
        })
    }

    fn len(&self) -> usize {
        self.frequencies.len()
    }

    fn tokenize_suffix(&self, context: &str) -> Vec<String> {
        let segment = context
            .rsplit(is_product_context_boundary)
            .next()
            .unwrap_or_default()
            .trim();
        if segment.is_empty() {
            return Vec::new();
        }
        if segment.chars().any(char::is_whitespace) {
            return fallback_context_tokens(segment);
        }
        let characters = segment.chars().collect::<Vec<_>>();
        let suffix = &characters[characters
            .len()
            .saturating_sub(PRODUCT_CONTEXT_SUFFIX_CHARS)..];
        if suffix
            .iter()
            .all(|character| character.is_ascii_alphanumeric())
        {
            return vec![suffix.iter().collect()];
        }

        let mut best_scores = vec![f64::NEG_INFINITY; suffix.len() + 1];
        let mut best_ends = vec![0_usize; suffix.len()];
        best_scores[suffix.len()] = 0.0;
        for start in (0..suffix.len()).rev() {
            let maximum_end = (start + self.maximum_token_characters).min(suffix.len());
            for end in start + 1..=maximum_end {
                let token = suffix[start..end].iter().collect::<String>();
                let frequency = self
                    .frequencies
                    .get(&token)
                    .copied()
                    .or_else(|| (end == start + 1).then_some(1.0));
                let Some(frequency) = frequency else { continue };
                let score = frequency.ln() - self.total_frequency_ln + best_scores[end];
                if score > best_scores[start] {
                    best_scores[start] = score;
                    best_ends[start] = end;
                }
            }
        }

        let mut output = Vec::new();
        let mut start = 0_usize;
        while start < suffix.len() {
            let end = best_ends[start].max(start + 1).min(suffix.len());
            output.push(suffix[start..end].iter().collect());
            start = end;
        }
        output
    }
}

fn is_product_context_boundary(character: char) -> bool {
    matches!(
        character,
        '\n' | '\r'
            | '.'
            | ','
            | '!'
            | '?'
            | ';'
            | ':'
            | '。'
            | '，'
            | '！'
            | '？'
            | '；'
            | '：'
            | '…'
    )
}

fn fallback_context_tokens(context: &str) -> Vec<String> {
    let segment = context
        .rsplit(is_product_context_boundary)
        .next()
        .unwrap_or_default()
        .trim();
    if segment.is_empty() {
        return Vec::new();
    }
    let whitespace = segment.split_whitespace().collect::<Vec<_>>();
    if whitespace.len() > 1 {
        return whitespace
            .into_iter()
            .rev()
            .scan(PRODUCT_CONTEXT_SUFFIX_CHARS, |remaining, token| {
                if *remaining == 0 {
                    return None;
                }
                let characters = token.chars().collect::<Vec<_>>();
                if characters.len() > *remaining {
                    return None;
                }
                *remaining -= characters.len();
                Some(token.to_owned())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
    }
    let characters = segment.chars().collect::<Vec<_>>();
    let suffix = &characters[characters
        .len()
        .saturating_sub(PRODUCT_CONTEXT_SUFFIX_CHARS)..];
    if suffix.len() <= 4 {
        suffix.iter().map(char::to_string).collect()
    } else {
        let prefix_end = suffix.len() - 3;
        std::iter::once(suffix[..prefix_end].iter().collect())
            .chain(suffix[prefix_end..].iter().map(char::to_string))
            .collect()
    }
}

#[derive(Clone, Debug, Deserialize)]
struct FusionCalibration {
    schema: String,
    feature_schema: u32,
    general_residual_scale: f32,
    #[serde(default)]
    domain_residual_scales: BTreeMap<String, f32>,
    #[serde(default)]
    novel_residual_scale: f32,
    #[serde(default)]
    novel_activation_margin: f32,
    #[serde(default)]
    novel_maximum_base_margin: Option<f32>,
    #[serde(default)]
    domain_novel_residual_scales: BTreeMap<String, f32>,
    ranker_sha256: String,
}

impl FusionCalibration {
    fn read(path: &Path) -> io::Result<Self> {
        let calibration: Self = serde_json::from_reader(BufReader::new(File::open(path)?))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if calibration.schema != R11_FUSION_CALIBRATION_SCHEMA
            || !matches!(calibration.feature_schema, 1 | 2)
            || !calibration.general_residual_scale.is_finite()
            || !(0.0..=1.0).contains(&calibration.general_residual_scale)
            || calibration.ranker_sha256.len() != 64
            || !calibration
                .ranker_sha256
                .bytes()
                .all(|value| value.is_ascii_hexdigit())
            || calibration
                .domain_residual_scales
                .iter()
                .any(|(domain, scale)| {
                    domain == "bank-query" || !scale.is_finite() || !(0.0..=1.0).contains(scale)
                })
            || !calibration.novel_residual_scale.is_finite()
            || !(0.0..=1.0).contains(&calibration.novel_residual_scale)
            || !calibration.novel_activation_margin.is_finite()
            || !(0.0..=64.0).contains(&calibration.novel_activation_margin)
            || calibration
                .novel_maximum_base_margin
                .is_some_and(|value| !value.is_finite() || !(0.0..=64.0).contains(&value))
            || calibration
                .domain_novel_residual_scales
                .iter()
                .any(|(domain, scale)| {
                    domain == "bank-query" || !scale.is_finite() || !(0.0..=1.0).contains(scale)
                })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid R11 fusion calibration",
            ));
        }
        Ok(calibration)
    }

    fn residual_scale(&self, domain: &str) -> f32 {
        self.domain_residual_scales
            .get(domain)
            .copied()
            .unwrap_or(self.general_residual_scale)
    }

    fn novel_scale(&self, domain: &str) -> f32 {
        self.domain_novel_residual_scales
            .get(domain)
            .copied()
            .unwrap_or(self.novel_residual_scale)
    }
}

#[derive(Debug, Deserialize)]
struct Gold {
    two: Option<String>,
    three: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Baseline {
    term: String,
    #[serde(default)]
    base_weight: f64,
    #[serde(default = "default_rank")]
    rank: usize,
    #[serde(default = "default_span")]
    span: u8,
    #[serde(default = "default_ngram")]
    source: String,
}

fn default_rank() -> usize {
    128
}

fn default_span() -> u8 {
    1
}

fn default_ngram() -> String {
    "ngram".to_owned()
}

#[derive(Debug, Deserialize)]
struct Hybrid {
    term: String,
    log_probability: f64,
    span: u8,
}

#[derive(Debug, Deserialize)]
struct BatchCase {
    schema: String,
    case_id: String,
    split: String,
    domain: String,
    context_tokens: Vec<String>,
    gold: Gold,
    baseline: Vec<Baseline>,
    hybrid: Vec<Hybrid>,
}

#[derive(Clone, Debug)]
struct Evidence {
    score: f64,
    rank: usize,
}

#[derive(Clone, Debug)]
struct State {
    term: String,
    heuristic: f64,
    sources: BTreeMap<String, Evidence>,
}

impl State {
    fn new(term: String) -> Self {
        Self {
            term,
            heuristic: 0.0,
            sources: BTreeMap::new(),
        }
    }

    fn add(&mut self, source: String, score: f64, rank: usize) {
        let entry = self
            .sources
            .entry(source.clone())
            .or_insert(Evidence { score, rank });
        entry.score = entry.score.max(score);
        entry.rank = entry.rank.min(rank);
        self.heuristic = self.heuristic.max(source_weight(&source) * score);
    }

    fn finish(&mut self) {
        self.heuristic = self
            .sources
            .iter()
            .map(|(source, evidence)| source_weight(source) * evidence.score)
            .fold(0.0_f64, f64::max);
        let families = self
            .sources
            .keys()
            .map(|source| source_family(source))
            .collect::<BTreeSet<_>>();
        self.heuristic += 0.025 * families.len().saturating_sub(1) as f64;
    }
}

fn source_family(source: &str) -> &str {
    source.split_once('@').map_or(source, |value| value.0)
}

fn source_weight(source: &str) -> f64 {
    match source_family(source) {
        "word4" => 1.00,
        "word3" => 0.96,
        "word2" => 0.91,
        "word1" => 0.78,
        "char16" => 0.74,
        "char8" => 0.68,
        "char4" => 0.60,
        "domain" => 0.34,
        "global" => 0.16,
        "ngram" => 0.88,
        "ngram_multi" => 0.86,
        "chain2" => 0.92,
        "chain3" => 0.86,
        "bridge2" => 1.00,
        "bridge3" => 0.96,
        "direct_multi2" => 1.02,
        "direct_multi3" => 0.98,
        "context2_multi2" => 1.08,
        "context2_multi3" => 1.04,
        "context3_multi2" => 1.12,
        "context3_multi3" => 1.08,
        "context4_multi2" => 1.16,
        "context4_multi3" => 1.12,
        "direct_multi2_tail" => 0.84,
        "direct_multi3_tail" => 0.80,
        "context2_multi2_tail" => 0.88,
        "context2_multi3_tail" => 0.84,
        "direct_multi2_assoc" => 0.92,
        "direct_multi3_assoc" => 0.88,
        "context2_multi2_assoc" => 0.96,
        "context2_multi3_assoc" => 0.92,
        "context3_multi2_assoc" => 1.00,
        "context3_multi3_assoc" => 0.96,
        "context4_multi2_assoc" => 1.04,
        "context4_multi3_assoc" => 1.00,
        "domain_direct_multi2_assoc" => 1.00,
        "domain_direct_multi3_assoc" => 0.96,
        "domain_context2_multi2_assoc" => 1.04,
        "domain_context2_multi3_assoc" => 1.00,
        "hybrid" => 0.90,
        _ => 0.5,
    }
}

fn is_core_reserve_family(family: &str, prefix: &str) -> bool {
    family.starts_with(prefix) && !family.ends_with("_assoc") && !family.ends_with("_tail")
}

fn is_extension_family(family: &str) -> bool {
    family.ends_with("_assoc") || family.ends_with("_tail")
}

fn merge_query(
    bucket: &mut HashMap<String, State>,
    source: String,
    values: Vec<Candidate>,
    seed_score: Option<f64>,
) {
    let seed_factor = seed_score.map_or(1.0, |score| 0.55 + 0.45 * score.clamp(0.0, 1.0));
    for value in values {
        let score = f64::from(value.score_q) / 63.0 * seed_factor;
        bucket
            .entry(value.term.clone())
            .or_insert_with(|| State::new(value.term))
            .add(source.clone(), score, value.rank);
    }
}

fn merge_query_spans(
    buckets: &mut HashMap<u8, HashMap<String, State>>,
    source: String,
    values: Vec<Candidate>,
    seed_score: Option<f64>,
) {
    let seed_factor = seed_score.map_or(1.0, |score| 0.55 + 0.45 * score.clamp(0.0, 1.0));
    for value in values {
        let score = f64::from(value.score_q) / 63.0 * seed_factor;
        buckets
            .get_mut(&value.span)
            .unwrap()
            .entry(value.term.clone())
            .or_insert_with(|| State::new(value.term))
            .add(source.clone(), score, value.rank);
    }
}

fn sorted_states(values: &HashMap<String, State>) -> Vec<State> {
    let mut result = values.values().cloned().collect::<Vec<_>>();
    for value in &mut result {
        value.finish();
    }
    result.sort_by(compare_heuristic);
    result
}

fn compare_heuristic(left: &State, right: &State) -> Ordering {
    right
        .heuristic
        .total_cmp(&left.heuristic)
        .then_with(|| left.term.cmp(&right.term))
}

fn query_if_present(
    index: &CompactPhraseIndex,
    section: u32,
    key: &[String],
) -> io::Result<Vec<Candidate>> {
    if index.sections().any(|value| value.id == section) {
        index.query(section, key)
    } else {
        Ok(Vec::new())
    }
}

fn build_pools(
    index: &CompactPhraseIndex,
    case: &BatchCase,
) -> io::Result<HashMap<u8, Vec<State>>> {
    let mut buckets = HashMap::from([
        (1_u8, HashMap::<String, State>::new()),
        (2_u8, HashMap::<String, State>::new()),
        (3_u8, HashMap::<String, State>::new()),
    ]);
    for order in (1..=case.context_tokens.len().min(4)).rev() {
        merge_query_spans(
            &mut buckets,
            format!("word{order}"),
            index.query(
                order as u32,
                &case.context_tokens[case.context_tokens.len() - order..],
            )?,
            None,
        );
    }
    let context_chars = case.context_tokens[case.context_tokens.len().saturating_sub(4)..].concat();
    for (section, width) in [(5_u32, 4_usize), (6, 8), (7, 16)] {
        let start = context_chars
            .char_indices()
            .rev()
            .nth(width.saturating_sub(1))
            .map_or(0, |value| value.0);
        merge_query_spans(
            &mut buckets,
            format!("char{width}"),
            index.query(section, &[context_chars[start..].to_owned()])?,
            None,
        );
    }
    merge_query_spans(
        &mut buckets,
        "domain".to_owned(),
        index.query(8, std::slice::from_ref(&case.domain))?,
        None,
    );
    merge_query_spans(
        &mut buckets,
        "global".to_owned(),
        index.query(9, &[])?,
        None,
    );
    if let Some(last) = case.context_tokens.last() {
        for (span, section) in [(2_u8, 14_u32), (3, 15)] {
            merge_query(
                buckets.get_mut(&span).unwrap(),
                format!("direct_multi{span}"),
                index.query(section, std::slice::from_ref(last))?,
                None,
            );
        }
        for order in 2..=case.context_tokens.len().min(4) {
            for span in [2_u8, 3_u8] {
                let section = 16 + (order as u32 - 2) * 2 + u32::from(span - 2);
                merge_query(
                    buckets.get_mut(&span).unwrap(),
                    format!("context{order}_multi{span}"),
                    query_if_present(
                        index,
                        section,
                        &case.context_tokens[case.context_tokens.len() - order..],
                    )?,
                    None,
                );
            }
        }
        for (span, section) in [(2_u8, 30_u32), (3, 31)] {
            merge_query(
                buckets.get_mut(&span).unwrap(),
                format!("domain_direct_multi{span}_assoc"),
                query_if_present(index, section, &[case.domain.clone(), last.clone()])?,
                None,
            );
        }
        if case.context_tokens.len() >= 2 {
            let context = &case.context_tokens[case.context_tokens.len() - 2..];
            for (span, section) in [(2_u8, 32_u32), (3, 33)] {
                merge_query(
                    buckets.get_mut(&span).unwrap(),
                    format!("domain_context2_multi{span}_assoc"),
                    query_if_present(
                        index,
                        section,
                        &[case.domain.clone(), context[0].clone(), context[1].clone()],
                    )?,
                    None,
                );
            }
        }
        for (span, section) in [(2_u8, 22_u32), (3, 23)] {
            let suffix = if index.section_kind_tag(section) == Some(1) {
                "assoc"
            } else {
                "tail"
            };
            merge_query(
                buckets.get_mut(&span).unwrap(),
                format!("direct_multi{span}_{suffix}"),
                query_if_present(index, section, std::slice::from_ref(last))?,
                None,
            );
        }
        for order in 2..=case.context_tokens.len().min(4) {
            for span in [2_u8, 3_u8] {
                let section = 24 + (order as u32 - 2) * 2 + u32::from(span - 2);
                let suffix = if index.section_kind_tag(section) == Some(1) {
                    "assoc"
                } else {
                    "tail"
                };
                merge_query(
                    buckets.get_mut(&span).unwrap(),
                    format!("context{order}_multi{span}_{suffix}"),
                    query_if_present(
                        index,
                        section,
                        &case.context_tokens[case.context_tokens.len() - order..],
                    )?,
                    None,
                );
            }
        }
    }

    if !case.baseline.is_empty() {
        let observed_maximum = case
            .baseline
            .iter()
            .map(|row| row.base_weight)
            .fold(0.0_f64, f64::max);
        let maximum = if observed_maximum == 0.0 {
            1.0
        } else {
            observed_maximum
        };
        for row in &case.baseline {
            if let Some(bucket) = buckets.get_mut(&row.span) {
                bucket
                    .entry(row.term.clone())
                    .or_insert_with(|| State::new(row.term.clone()))
                    .add(
                        row.source.clone(),
                        (row.base_weight / maximum).max(0.0),
                        row.rank,
                    );
            }
        }
    }

    let seeds = sorted_states(buckets.get(&1).unwrap())
        .into_iter()
        .take(128)
        .collect::<Vec<_>>();
    if let Some(last) = case.context_tokens.last() {
        for (seed_index, seed) in seeds.iter().enumerate() {
            for (span, chain, bridge) in [(2_u8, 10_u32, 12_u32), (3, 11, 13)] {
                merge_query(
                    buckets.get_mut(&span).unwrap(),
                    format!("chain{span}@{seed_index}"),
                    index.query(chain, std::slice::from_ref(&seed.term))?,
                    Some(seed.heuristic),
                );
                merge_query(
                    buckets.get_mut(&span).unwrap(),
                    format!("bridge{span}@{seed_index}"),
                    index.query(bridge, &[last.clone(), seed.term.clone()])?,
                    Some(seed.heuristic),
                );
            }
        }
    }

    for span in [1_u8, 2, 3] {
        let prepared = case
            .hybrid
            .iter()
            .filter(|value| value.span == span)
            .map(|value| (value.term.clone(), value.log_probability / f64::from(span)))
            .collect::<Vec<_>>();
        let best = prepared
            .iter()
            .map(|value| value.1)
            .fold(f64::NEG_INFINITY, f64::max);
        for (rank, (term, geometric)) in prepared.into_iter().enumerate() {
            buckets
                .get_mut(&span)
                .unwrap()
                .entry(term.clone())
                .or_insert_with(|| State::new(term))
                .add(
                    "hybrid".to_owned(),
                    (geometric - best).clamp(-80.0, 0.0).exp(),
                    rank + 1,
                );
        }
    }
    Ok([1_u8, 2, 3]
        .into_iter()
        .map(|span| (span, sorted_states(buckets.get(&span).unwrap())))
        .collect())
}

fn source_rank_maps(candidates: &[State]) -> BTreeMap<String, HashMap<String, usize>> {
    let sources = candidates
        .iter()
        .flat_map(|candidate| candidate.sources.keys().cloned())
        .collect::<BTreeSet<_>>();
    sources
        .into_iter()
        .map(|source| {
            let mut ranked = candidates
                .iter()
                .filter_map(|candidate| {
                    candidate
                        .sources
                        .get(&source)
                        .map(|evidence| (candidate.term.clone(), evidence.score, evidence.rank))
                })
                .collect::<Vec<_>>();
            ranked.sort_by(|left, right| {
                right
                    .1
                    .total_cmp(&left.1)
                    .then_with(|| left.2.cmp(&right.2))
                    .then_with(|| left.0.cmp(&right.0))
            });
            (
                source,
                ranked
                    .into_iter()
                    .enumerate()
                    .map(|(rank, value)| (value.0, rank + 1))
                    .collect(),
            )
        })
        .collect()
}

fn select_unprotected_pool(candidates: &[State]) -> Vec<State> {
    let ranks = source_rank_maps(candidates);
    let heuristic_ranks = candidates
        .iter()
        .enumerate()
        .map(|(rank, value)| (value.term.clone(), rank + 1))
        .collect::<HashMap<_, _>>();
    let mut rrf = candidates
        .iter()
        .map(|candidate| {
            let branch = ranks
                .iter()
                .filter_map(|(source, values)| {
                    values
                        .get(&candidate.term)
                        .map(|rank| source_weight(source).max(0.05) / (4.0 + *rank as f64))
                })
                .sum::<f64>();
            let score = branch + 0.5 / (4.0 + heuristic_ranks[&candidate.term] as f64);
            (score, candidate.clone())
        })
        .collect::<Vec<_>>();
    rrf.sort_by(|left, right| {
        right
            .0
            .total_cmp(&left.0)
            .then_with(|| compare_heuristic(&left.1, &right.1))
    });
    rrf.truncate(CORE_POOL_LIMIT);

    let by_term = candidates
        .iter()
        .map(|value| (value.term.clone(), value.clone()))
        .collect::<HashMap<_, _>>();
    let mut selected = Vec::with_capacity(CORE_POOL_LIMIT);
    let mut seen = HashSet::new();
    let mut reserve = |prefix: &str, quota: usize, seed_limit: Option<usize>| {
        for (source, values) in &ranks {
            let family = source_family(source);
            if !is_core_reserve_family(family, prefix) {
                continue;
            }
            if let Some(limit) = seed_limit {
                let Some((_, seed)) = source.split_once('@') else {
                    continue;
                };
                if seed.parse::<usize>().map_or(true, |value| value >= limit) {
                    continue;
                }
            }
            let mut ranked = values.iter().collect::<Vec<_>>();
            ranked.sort_by(|left, right| left.1.cmp(right.1).then_with(|| left.0.cmp(right.0)));
            for (term, rank) in ranked {
                if *rank > quota || selected.len() >= CORE_POOL_LIMIT {
                    break;
                }
                if seen.insert(term.clone()) {
                    selected.push(by_term[term].clone());
                }
            }
        }
    };
    reserve("hybrid", 200, None);
    reserve("direct_multi", 128, None);
    reserve("context", 4, None);
    reserve("bridge", 6, Some(4));
    for (_, candidate) in rrf {
        if selected.len() >= CORE_POOL_LIMIT {
            break;
        }
        if seen.insert(candidate.term.clone()) {
            selected.push(candidate);
        }
    }
    selected
}

fn core_only_state(candidate: &State) -> Option<State> {
    let mut result = State::new(candidate.term.clone());
    for (source, evidence) in &candidate.sources {
        if !is_extension_family(source_family(source)) {
            result.add(source.clone(), evidence.score, evidence.rank);
        }
    }
    if result.sources.is_empty() {
        None
    } else {
        result.finish();
        Some(result)
    }
}

fn extension_signal(candidate: &State) -> Option<f64> {
    let values = candidate
        .sources
        .iter()
        .filter(|(source, _)| is_extension_family(source_family(source)))
        .map(|(source, evidence)| {
            source_weight(source) * evidence.score / (4.0 + evidence.rank as f64)
        })
        .collect::<Vec<_>>();
    (!values.is_empty()).then(|| values.into_iter().sum())
}

fn select_protected_pool(candidates: &[State]) -> Vec<State> {
    let core = candidates
        .iter()
        .filter_map(core_only_state)
        .collect::<Vec<_>>();
    let core_selected = select_unprotected_pool(&core);
    let mut selected = core_selected;
    let mut seen = selected
        .iter()
        .map(|candidate| candidate.term.clone())
        .collect::<HashSet<_>>();
    let mut additions = candidates
        .iter()
        .filter(|candidate| {
            !seen.contains(&candidate.term) && extension_signal(candidate).is_some()
        })
        .cloned()
        .collect::<Vec<_>>();
    additions.sort_by(|left, right| {
        let left_signal = extension_signal(left).unwrap();
        let right_signal = extension_signal(right).unwrap();
        right_signal
            .total_cmp(&left_signal)
            .then_with(|| compare_heuristic(left, right))
    });
    for addition in additions {
        if selected.len() >= POOL_LIMIT {
            break;
        }
        if seen.insert(addition.term.clone()) {
            selected.push(addition);
        }
    }
    selected
}

fn select_pool(candidates: &[State]) -> Vec<State> {
    select_protected_pool(candidates)
}

fn feature_hash(value: &str, feature_count: usize) -> u16 {
    let hash = value
        .as_bytes()
        .iter()
        .fold(0xcbf29ce484222325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        });
    (hash % feature_count as u64) as u16
}

fn rank_bucket(rank: usize) -> usize {
    rank.max(1).next_power_of_two().min(256)
}

fn shortlist_features(
    case: &BatchCase,
    span: u8,
    candidate: &State,
    feature_count: usize,
    feature_schema: u32,
) -> Vec<(u16, i8)> {
    let mut values = vec![
        format!("domain:{}", case.domain),
        format!("span:{span}"),
        format!("term_chars:{}", candidate.term.chars().count().min(16)),
        format!("term:{}", candidate.term),
    ];
    if let Some(last) = case.context_tokens.last() {
        values.push(format!("ctx1:{last}"));
        values.push(format!("ctx1_term:{last}\0{}", candidate.term));
    }
    if case.context_tokens.len() >= 2 {
        let context = &case.context_tokens[case.context_tokens.len() - 2..];
        values.push(format!("ctx2:{}\0{}", context[0], context[1]));
        values.push(format!(
            "ctx2_term:{}\0{}\0{}",
            context[0], context[1], candidate.term
        ));
    }
    let mut extension = false;
    let mut domain_crosses = Vec::new();
    for (source, evidence) in &candidate.sources {
        let family = source_family(source);
        extension |= is_extension_family(family);
        values.push(format!("source:{family}"));
        values.push(format!(
            "source_rank:{family}:{}",
            rank_bucket(evidence.rank)
        ));
        if feature_schema >= 1 {
            domain_crosses.push(format!("domain_source:{}:{family}", case.domain));
            domain_crosses.push(format!(
                "domain_source_rank:{}:{family}:{}",
                case.domain,
                rank_bucket(evidence.rank)
            ));
        }
    }
    values.push(format!("source_count:{}", candidate.sources.len().min(4)));
    values.push(format!("extension:{}", usize::from(extension)));
    if feature_schema >= 1 {
        domain_crosses.push(format!("domain_term:{}\0{}", case.domain, candidate.term));
        domain_crosses.push(format!(
            "domain_extension:{}:{}",
            case.domain,
            usize::from(extension)
        ));
        domain_crosses.push(format!(
            "domain_source_count:{}:{}",
            case.domain,
            candidate.sources.len().min(4)
        ));
    }
    let mut features = values
        .iter()
        .map(|value| (feature_hash(value, LEGACY_SHORTLIST_FEATURES), 127))
        .collect::<Vec<_>>();
    if feature_schema >= 1 {
        features.extend(domain_crosses.iter().map(|value| {
            (
                LEGACY_SHORTLIST_FEATURES as u16
                    + feature_hash(value, R11_SHORTLIST_FEATURES - LEGACY_SHORTLIST_FEATURES),
                127,
            )
        }));
    }
    if feature_schema >= 2 {
        let first_character = candidate.term.chars().next().unwrap_or_default();
        let last_character = candidate.term.chars().next_back().unwrap_or_default();
        let mut novel_crosses = vec![
            format!("novel_term:{}", candidate.term),
            format!("novel_term_first:{first_character}"),
            format!("novel_term_last:{last_character}"),
            format!(
                "novel_term_chars:{}",
                candidate.term.chars().count().min(16)
            ),
        ];
        for (source, evidence) in &candidate.sources {
            novel_crosses.push(format!(
                "novel_source_term:{}\0{}\0{}",
                source_family(source),
                rank_bucket(evidence.rank),
                candidate.term
            ));
        }
        if let Some(last) = case.context_tokens.last() {
            novel_crosses.extend([
                format!("novel_ctx1_term:{last}\0{}", candidate.term),
                format!("novel_ctx1_first:{last}\0{first_character}"),
                format!("novel_ctx1_last:{last}\0{last_character}"),
            ]);
            for (source, evidence) in &candidate.sources {
                novel_crosses.push(format!(
                    "novel_ctx1_source_rank:{}\0{}\0{}",
                    last,
                    source_family(source),
                    rank_bucket(evidence.rank)
                ));
            }
        }
        if case.context_tokens.len() >= 2 {
            let context = &case.context_tokens[case.context_tokens.len() - 2..];
            novel_crosses.extend([
                format!(
                    "novel_ctx2_term:{}\0{}\0{}",
                    context[0], context[1], candidate.term
                ),
                format!(
                    "novel_ctx2_first:{}\0{}\0{first_character}",
                    context[0], context[1]
                ),
                format!(
                    "novel_ctx2_last:{}\0{}\0{last_character}",
                    context[0], context[1]
                ),
            ]);
            for (source, evidence) in &candidate.sources {
                novel_crosses.push(format!(
                    "novel_ctx2_source_rank:{}\0{}\0{}\0{}",
                    context[0],
                    context[1],
                    source_family(source),
                    rank_bucket(evidence.rank)
                ));
            }
        }
        features.extend(novel_crosses.iter().map(|value| {
            (
                R11_SHORTLIST_FEATURES as u16
                    + feature_hash(value, feature_count - R11_SHORTLIST_FEATURES),
                127,
            )
        }));
    }
    features
}

fn fuse_shortlist_score(
    domain: &str,
    heuristic: f32,
    learned: f32,
    feature_schema: u32,
    general_residual_scale: f32,
) -> f32 {
    if feature_schema >= 1 && domain != "bank-query" {
        heuristic + general_residual_scale * learned
    } else {
        learned
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ResidualRerankConfig {
    general_scale: f32,
    novel_scale: f32,
    novel_activation_margin: f32,
    novel_maximum_base_margin: Option<f32>,
}

fn rerank_selected_pool(
    case: &BatchCase,
    span: u8,
    selected: &mut [State],
    ranker: &Int8ShortlistRanker,
    config: ResidualRerankConfig,
) -> io::Result<()> {
    let ResidualRerankConfig {
        general_scale,
        novel_scale,
        novel_activation_margin,
        novel_maximum_base_margin,
    } = config;
    if ranker.feature_schema() >= 1
        && case.domain != "bank-query"
        && general_scale == 0.0
        && novel_scale == 0.0
    {
        return Ok(());
    }
    let components = selected
        .iter()
        .cloned()
        .map(|candidate| {
            let features = shortlist_features(
                case,
                span,
                &candidate,
                ranker.feature_count(),
                ranker.feature_schema(),
            );
            let (base_score, novel_score) =
                if ranker.feature_schema() >= 2 && case.domain != "bank-query" {
                    (
                        candidate.heuristic as f32
                            + general_scale * ranker.score_sparse_cross_base(&features)?,
                        ranker.score_sparse_novel(&features)?,
                    )
                } else {
                    let learned = if ranker.feature_schema() >= 1 && case.domain != "bank-query" {
                        ranker.score_sparse_cross(&features)?
                    } else if ranker.feature_schema() >= 2 {
                        ranker.score_sparse_without_novel(&features)?
                    } else {
                        ranker.score_sparse(&features)?
                    };
                    (
                        fuse_shortlist_score(
                            &case.domain,
                            candidate.heuristic as f32,
                            learned,
                            ranker.feature_schema(),
                            general_scale,
                        ),
                        0.0,
                    )
                };
            Ok((base_score, novel_score, candidate))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let residual_confident = if ranker.feature_schema() >= 2
        && case.domain != "bank-query"
        && novel_scale != 0.0
        && novel_activation_margin != 0.0
        && components.len() >= 2
    {
        let mut residuals = components
            .iter()
            .map(|(_, novel, _)| *novel)
            .collect::<Vec<_>>();
        residuals.sort_by(|left, right| right.total_cmp(left));
        residuals[0] - residuals[1] >= novel_activation_margin
    } else {
        novel_scale != 0.0
    };
    let baseline_uncertain = novel_maximum_base_margin.is_none_or(|maximum| {
        if components.len() < 2 {
            true
        } else {
            let mut bases = components
                .iter()
                .map(|(base, _, _)| *base)
                .collect::<Vec<_>>();
            bases.sort_by(|left, right| right.total_cmp(left));
            bases[0] - bases[1] <= maximum
        }
    });
    let novel_active = residual_confident && baseline_uncertain;
    let mut scored = components
        .into_iter()
        .map(|(base, novel, candidate)| {
            (
                base + if novel_active {
                    novel_scale * novel
                } else {
                    0.0
                },
                candidate,
            )
        })
        .collect::<Vec<_>>();
    scored.sort_by(|left, right| {
        right
            .0
            .total_cmp(&left.0)
            .then_with(|| compare_heuristic(&left.1, &right.1))
    });
    for (target, (_, candidate)) in selected.iter_mut().zip(scored) {
        *target = candidate;
    }
    Ok(())
}

#[derive(Default, Serialize)]
struct SpanMetrics {
    eligible: usize,
    raw_hits: usize,
    selected_hits: usize,
}

#[derive(Serialize)]
struct SourceDiagnostic {
    source: String,
    family: String,
    rank: usize,
    score: f64,
}

#[derive(Serialize)]
struct CaseHit {
    raw: bool,
    selected: bool,
    selected_rank: Option<usize>,
    source_families: Vec<String>,
    source_evidence: Vec<SourceDiagnostic>,
}

#[derive(Serialize)]
struct CaseResult {
    case_id: String,
    domain: String,
    two: Option<CaseHit>,
    three: Option<CaseHit>,
}

#[derive(Serialize)]
struct BatchReport {
    schema: String,
    milestone: String,
    split: String,
    cases: usize,
    two: SpanMetrics,
    three: SpanMetrics,
    case_results: Vec<CaseResult>,
    maximum_selected_pool_size: usize,
    elapsed_seconds: f64,
    cases_per_second: f64,
    checksum: String,
    membership_checksum: String,
    mapped_bytes: usize,
    peak_working_set_bytes: usize,
    test_read: bool,
    new_frozen_read: bool,
    r5_frozen_read: bool,
    r6_frozen_read: bool,
    r7_frozen_read: bool,
    r8_frozen_read: bool,
    r9_validation_read: bool,
    r9_frozen_read: bool,
    r10_validation_read: bool,
    r10_test_read: bool,
    r12_frozen_read: bool,
    r14_frozen_read: bool,
    int8_ranker_used: bool,
    int8_ranker_bytes: usize,
    int8_ranker_feature_count: usize,
    int8_ranker_feature_schema: u32,
    fusion_calibration_used: bool,
    fusion_calibration_bytes: usize,
    fusion_calibration_ranker_sha256: Option<String>,
    general_residual_scale: f32,
    domain_residual_scales: BTreeMap<String, f32>,
}

fn checksum_term(checksum: &mut u64, term: &str) {
    for byte in term.as_bytes() {
        *checksum ^= u64::from(*byte);
        *checksum = checksum.wrapping_mul(0x100000001b3);
    }
}

fn batch_protocol(schema: &str) -> Option<(&'static str, &'static str)> {
    match schema {
        "cnime-nextword-r5-rust-batch-case-v1" => Some((
            "cnime-nextword-r5-rust-batch-evaluation-v1",
            "M0.8/Q1.5-R5-03",
        )),
        "cnime-nextword-r6-rust-batch-case-v1" => Some((
            "cnime-nextword-r6-rust-batch-evaluation-v1",
            "M0.8/Q1.5-R6-04",
        )),
        "cnime-nextword-r7-rust-batch-case-v1" => Some((
            "cnime-nextword-r7-rust-batch-evaluation-v1",
            "M0.8/Q1.5-R7-07",
        )),
        "cnime-nextword-r8-rust-batch-case-v1" => Some((
            "cnime-nextword-r8-rust-batch-evaluation-v1",
            "M0.8/Q1.5-R8-07",
        )),
        "cnime-nextword-r9-rust-batch-case-v1" => Some((
            "cnime-nextword-r9-rust-batch-evaluation-v1",
            "M0.8/Q1.5-R9-07",
        )),
        "cnime-nextword-r10-rust-batch-case-v1" => Some((
            "cnime-nextword-r10-rust-batch-evaluation-v1",
            "M0.8/Q1.5-R10-07",
        )),
        "cnime-nextword-r12-rust-batch-case-v1" => Some((
            "cnime-nextword-r12-rust-batch-evaluation-v1",
            "M0.8/Q1.5-R12-04",
        )),
        "cnime-nextword-r13-rust-batch-case-v1" => Some((
            "cnime-nextword-r13-rust-batch-evaluation-v1",
            "M0.8/Q1.5-R13-07",
        )),
        "cnime-nextword-r13-backoff-rust-batch-case-v1" => Some((
            "cnime-nextword-r13-backoff-rust-batch-evaluation-v1",
            "M0.8/Q1.5-R13.1-05",
        )),
        "cnime-nextword-r14-rust-batch-case-v1" => Some((
            "cnime-nextword-r14-rust-batch-evaluation-v1",
            "M0.8/Q1.5-R14-05",
        )),
        _ => None,
    }
}

pub fn evaluate(
    index: &Path,
    input: &Path,
    output: &Path,
    ranker_path: Option<&Path>,
    calibration_path: Option<&Path>,
) -> io::Result<()> {
    let runtime = CompactPhraseIndex::open(index)?;
    let ranker = ranker_path.map(Int8ShortlistRanker::read).transpose()?;
    let calibration = calibration_path.map(FusionCalibration::read).transpose()?;
    if ranker.as_ref().is_some_and(|value| {
        (value.feature_schema() == 0 && value.feature_count() != LEGACY_SHORTLIST_FEATURES)
            || (value.feature_schema() == 1 && value.feature_count() != R11_SHORTLIST_FEATURES)
            || (value.feature_schema() == 2 && value.feature_count() != NOVEL_SHORTLIST_FEATURES)
            || value.feature_schema() > 2
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "INT8 shortlist ranker feature layout does not match its schema",
        ));
    }
    if calibration.as_ref().is_some_and(|calibration| {
        ranker.as_ref().is_none_or(|ranker| {
            !matches!(ranker.feature_schema(), 1 | 2)
                || calibration.feature_schema != ranker.feature_schema()
        })
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "fusion calibration does not match the shortlist ranker schema",
        ));
    }
    let default_general_residual_scale = calibration
        .as_ref()
        .map_or(1.0, |value| value.general_residual_scale);
    let reader = BufReader::new(File::open(input)?);
    let started = Instant::now();
    let mut cases = 0_usize;
    let mut split = None;
    let mut two = SpanMetrics::default();
    let mut three = SpanMetrics::default();
    let mut maximum_selected = 0_usize;
    let mut checksum = 0xcbf29ce484222325_u64;
    let mut membership_checksum = 0xcbf29ce484222325_u64;
    let mut protocol = None;
    let mut case_results = Vec::new();
    for (line_index, line) in reader.lines().enumerate() {
        let case: BatchCase = serde_json::from_str(&line?).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}:{}: {error}", input.display(), line_index + 1),
            )
        })?;
        let case_protocol = batch_protocol(&case.schema).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported Rust batch case schema",
            )
        })?;
        if protocol.is_some_and(|value| value != case_protocol) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Rust batch mixes protocol schemas",
            ));
        }
        protocol = Some(case_protocol);
        if split.as_ref().is_some_and(|value| value != &case.split) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Rust batch mixes splits",
            ));
        }
        split = Some(case.split.clone());
        checksum_term(&mut checksum, &case.case_id);
        let pools = build_pools(&runtime, &case)?;
        let mut case_two = None;
        let mut case_three = None;
        for (span, target, metrics) in [
            (2_u8, case.gold.two.as_ref(), &mut two),
            (3_u8, case.gold.three.as_ref(), &mut three),
        ] {
            let Some(target) = target else {
                continue;
            };
            metrics.eligible += 1;
            let raw = &pools[&span];
            let target_state = raw.iter().find(|value| &value.term == target);
            let raw_hit = target_state.is_some();
            metrics.raw_hits += usize::from(raw_hit);
            let mut selected = select_pool(raw);
            let mut membership = selected
                .iter()
                .map(|candidate| candidate.term.as_str())
                .collect::<Vec<_>>();
            membership.sort_unstable();
            checksum_term(&mut membership_checksum, &case.case_id);
            checksum_term(&mut membership_checksum, &span.to_string());
            for term in membership {
                checksum_term(&mut membership_checksum, term);
            }
            if span == 2
                && let Some(ranker) = &ranker
            {
                let general_scale = calibration
                    .as_ref()
                    .map_or(default_general_residual_scale, |value| {
                        value.residual_scale(&case.domain)
                    });
                let novel_scale = calibration
                    .as_ref()
                    .map_or(0.0, |value| value.novel_scale(&case.domain));
                let novel_activation_margin = calibration
                    .as_ref()
                    .map_or(0.0, |value| value.novel_activation_margin);
                let novel_maximum_base_margin = calibration
                    .as_ref()
                    .and_then(|value| value.novel_maximum_base_margin);
                rerank_selected_pool(
                    &case,
                    span,
                    &mut selected,
                    ranker,
                    ResidualRerankConfig {
                        general_scale,
                        novel_scale,
                        novel_activation_margin,
                        novel_maximum_base_margin,
                    },
                )?;
            }
            maximum_selected = maximum_selected.max(selected.len());
            let selected_rank = selected
                .iter()
                .position(|value| &value.term == target)
                .map(|rank| rank + 1);
            let selected_hit = selected_rank.is_some();
            metrics.selected_hits += usize::from(selected_hit);
            let result = CaseHit {
                raw: raw_hit,
                selected: selected_hit,
                selected_rank,
                source_families: target_state
                    .into_iter()
                    .flat_map(|value| value.sources.keys())
                    .map(|source| source_family(source).to_owned())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                source_evidence: target_state
                    .into_iter()
                    .flat_map(|value| value.sources.iter())
                    .map(|(source, evidence)| SourceDiagnostic {
                        source: source.clone(),
                        family: source_family(source).to_owned(),
                        rank: evidence.rank,
                        score: evidence.score,
                    })
                    .collect(),
            };
            match span {
                2 => case_two = Some(result),
                3 => case_three = Some(result),
                _ => unreachable!(),
            }
            for candidate in &selected {
                checksum_term(&mut checksum, &candidate.term);
            }
        }
        case_results.push(CaseResult {
            case_id: case.case_id,
            domain: case.domain,
            two: case_two,
            three: case_three,
        });
        cases += 1;
    }
    if cases == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Rust batch is empty",
        ));
    }
    let elapsed = started.elapsed().as_secs_f64();
    let memory = process_memory()?;
    let observed_split = split.unwrap();
    let (report_schema, milestone) = protocol.unwrap();
    let report = BatchReport {
        schema: report_schema.to_owned(),
        milestone: milestone.to_owned(),
        split: observed_split.clone(),
        cases,
        two,
        three,
        case_results,
        maximum_selected_pool_size: maximum_selected,
        elapsed_seconds: elapsed,
        cases_per_second: cases as f64 / elapsed,
        checksum: format!("{checksum:016x}"),
        membership_checksum: format!("{membership_checksum:016x}"),
        mapped_bytes: runtime.mapped_bytes(),
        peak_working_set_bytes: memory.peak_working_set_bytes,
        test_read: matches!(observed_split.as_str(), "test" | "r10-test"),
        new_frozen_read: matches!(
            observed_split.as_str(),
            "r5-frozen"
                | "r6-frozen"
                | "r7-frozen"
                | "r8-frozen"
                | "r9-frozen"
                | "r12-frozen"
                | "r14-frozen"
        ),
        r5_frozen_read: observed_split == "r5-frozen",
        r6_frozen_read: observed_split == "r6-frozen",
        r7_frozen_read: observed_split == "r7-frozen",
        r8_frozen_read: observed_split == "r8-frozen",
        r9_validation_read: observed_split == "r9-validation",
        r9_frozen_read: observed_split == "r9-frozen",
        r10_validation_read: observed_split == "r10-validation",
        r10_test_read: observed_split == "r10-test",
        r12_frozen_read: observed_split == "r12-frozen",
        r14_frozen_read: observed_split == "r14-frozen",
        int8_ranker_used: ranker.is_some(),
        int8_ranker_bytes: ranker_path
            .map(|path| path.metadata().map(|value| value.len() as usize))
            .transpose()?
            .unwrap_or(0),
        int8_ranker_feature_count: ranker
            .as_ref()
            .map_or(0, Int8ShortlistRanker::feature_count),
        int8_ranker_feature_schema: ranker
            .as_ref()
            .map_or(0, Int8ShortlistRanker::feature_schema),
        fusion_calibration_used: calibration.is_some(),
        fusion_calibration_bytes: calibration_path
            .map(|path| path.metadata().map(|value| value.len() as usize))
            .transpose()?
            .unwrap_or(0),
        fusion_calibration_ranker_sha256: calibration
            .as_ref()
            .map(|value| value.ranker_sha256.clone()),
        general_residual_scale: default_general_residual_scale,
        domain_residual_scales: calibration
            .as_ref()
            .map_or_else(BTreeMap::new, |value| value.domain_residual_scales.clone()),
    };
    let mut writer = BufWriter::new(File::create(output)?);
    serde_json::to_writer_pretty(&mut writer, &report)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn product_tokenizer_reproduces_training_word_boundaries_on_a_bounded_suffix() {
        let vocabulary = concat!(
            "id\ttoken\ttrain_count\n",
            "0\t<unk>\t0\n",
            "1\t机器\t1000\n",
            "2\t学习\t900\n",
            "3\t机器学习\t1\n",
            "4\t很多\t800\n",
            "5\t都\t700\n",
            "6\t不是\t850\n",
            "7\t这\t500\n",
            "8\t是\t500\n",
            "9\t一\t500\n",
            "10\t段\t500\n",
            "11\t需要\t600\n",
            "12\t保留\t600\n",
            "13\t最近\t600\n",
            "14\t字符\t600\n",
            "15\t证据\t600\n",
            "16\t的\t1000\n",
            "17\t很长\t600\n",
            "18\t上下文\t700\n",
            "19\t内容\t700\n",
            "20\t前文\t500\n",
        );
        let tokenizer =
            ProductTokenizer::from_reader(Cursor::new(vocabulary)).expect("tokenizer vocabulary");
        assert_eq!(tokenizer.tokenize_suffix("机器学习"), ["机器", "学习"]);
        assert_eq!(
            tokenizer.tokenize_suffix("前文。很多都不是"),
            ["很多", "都", "不是"]
        );
        let bounded = tokenizer.tokenize_suffix("这是一段需要保留最近字符证据的很长上下文内容");
        assert_eq!(
            bounded.concat().chars().count(),
            PRODUCT_CONTEXT_SUFFIX_CHARS
        );
        assert_eq!(
            tokenizer.tokenize_suffix("machine learning context"),
            ["learning", "context"]
        );
    }

    #[test]
    fn source_family_keeps_seeded_branches_together() {
        assert_eq!(source_family("bridge2@7"), "bridge2");
        assert_eq!(source_family("direct_multi2_tail"), "direct_multi2_tail");
    }

    #[test]
    fn tail_weights_are_lower_than_head_weights() {
        assert!(source_weight("direct_multi2_tail") < source_weight("direct_multi2"));
        assert!(source_weight("context2_multi3_tail") < source_weight("context2_multi3"));
    }

    #[test]
    fn batch_protocol_accepts_versioned_r5_through_r14() {
        assert_eq!(
            batch_protocol("cnime-nextword-r6-rust-batch-case-v1"),
            Some((
                "cnime-nextword-r6-rust-batch-evaluation-v1",
                "M0.8/Q1.5-R6-04"
            ))
        );
        assert_eq!(
            batch_protocol("cnime-nextword-r7-rust-batch-case-v1"),
            Some((
                "cnime-nextword-r7-rust-batch-evaluation-v1",
                "M0.8/Q1.5-R7-07"
            ))
        );
        assert_eq!(
            batch_protocol("cnime-nextword-r8-rust-batch-case-v1"),
            Some((
                "cnime-nextword-r8-rust-batch-evaluation-v1",
                "M0.8/Q1.5-R8-07"
            ))
        );
        assert_eq!(
            batch_protocol("cnime-nextword-r9-rust-batch-case-v1"),
            Some((
                "cnime-nextword-r9-rust-batch-evaluation-v1",
                "M0.8/Q1.5-R9-07"
            ))
        );
        assert_eq!(
            batch_protocol("cnime-nextword-r10-rust-batch-case-v1"),
            Some((
                "cnime-nextword-r10-rust-batch-evaluation-v1",
                "M0.8/Q1.5-R10-07"
            ))
        );
        assert_eq!(
            batch_protocol("cnime-nextword-r12-rust-batch-case-v1"),
            Some((
                "cnime-nextword-r12-rust-batch-evaluation-v1",
                "M0.8/Q1.5-R12-04"
            ))
        );
        assert_eq!(
            batch_protocol("cnime-nextword-r13-rust-batch-case-v1"),
            Some((
                "cnime-nextword-r13-rust-batch-evaluation-v1",
                "M0.8/Q1.5-R13-07"
            ))
        );
        assert_eq!(
            batch_protocol("cnime-nextword-r13-backoff-rust-batch-case-v1"),
            Some((
                "cnime-nextword-r13-backoff-rust-batch-evaluation-v1",
                "M0.8/Q1.5-R13.1-05"
            ))
        );
        assert_eq!(
            batch_protocol("cnime-nextword-r14-rust-batch-case-v1"),
            Some((
                "cnime-nextword-r14-rust-batch-evaluation-v1",
                "M0.8/Q1.5-R14-05"
            ))
        );
    }

    #[test]
    fn association_and_tail_do_not_consume_core_reserves() {
        assert!(is_core_reserve_family("direct_multi2", "direct_multi"));
        assert!(!is_core_reserve_family(
            "direct_multi2_assoc",
            "direct_multi"
        ));
        assert!(!is_core_reserve_family("context2_multi3_tail", "context"));
        assert!(is_extension_family("domain_direct_multi2_assoc"));
        assert!(is_extension_family("domain_context2_multi2_assoc"));
    }

    #[test]
    fn extension_detection_distinguishes_core_sources() {
        assert!(is_extension_family("direct_multi2_assoc"));
        assert!(is_extension_family("context2_multi3_tail"));
        assert!(!is_extension_family("direct_multi2"));
    }

    #[test]
    fn r10_sparse_features_match_python_distillation() {
        let case = BatchCase {
            schema: "cnime-nextword-r10-rust-batch-case-v1".to_owned(),
            case_id: "fixture".to_owned(),
            split: "r10-validation".to_owned(),
            domain: "bank-query".to_owned(),
            context_tokens: vec!["请问".to_owned(), "怎么".to_owned()],
            gold: Gold {
                two: Some("怎么还款".to_owned()),
                three: None,
            },
            baseline: Vec::new(),
            hybrid: Vec::new(),
        };
        let mut candidate = State::new("怎么还款".to_owned());
        candidate.add("domain_direct_multi2_assoc".to_owned(), 1.0, 3);
        candidate.add("domain_context2_multi2_assoc".to_owned(), 1.0, 2);
        candidate.finish();
        let observed = shortlist_features(&case, 2, &candidate, 4096, 0)
            .into_iter()
            .map(|value| value.0)
            .collect::<Vec<_>>();
        assert_eq!(
            observed,
            vec![
                2974, 3145, 3723, 495, 2960, 721, 219, 600, 2880, 1469, 354, 2397, 1800, 931
            ]
        );
    }

    #[test]
    fn r11_sparse_features_add_candidate_dependent_domain_crosses() {
        let case = BatchCase {
            schema: "cnime-nextword-r10-rust-batch-case-v1".to_owned(),
            case_id: "r11-feature".to_owned(),
            split: "validation".to_owned(),
            domain: "technical-scholarly".to_owned(),
            context_tokens: vec!["机器".to_owned(), "学习".to_owned()],
            gold: Gold {
                two: Some("模型训练".to_owned()),
                three: None,
            },
            baseline: Vec::new(),
            hybrid: Vec::new(),
        };
        let mut candidate = State::new("模型训练".to_owned());
        candidate.add("direct_multi2_assoc".to_owned(), 1.0, 3);
        candidate.finish();
        let legacy = shortlist_features(&case, 2, &candidate, 4096, 0);
        let r11 = shortlist_features(&case, 2, &candidate, R11_SHORTLIST_FEATURES, 1);
        assert!(r11.len() > legacy.len());
        assert_eq!(
            r11.into_iter().map(|value| value.0).collect::<Vec<_>>(),
            vec![
                804, 3145, 3723, 1468, 540, 2082, 3317, 1493, 1741, 1244, 3105, 931, 8055, 7228,
                7816, 4959, 4315
            ]
        );
    }

    #[test]
    fn schema_two_duplicates_crosses_into_isolated_novel_partition() {
        let case = BatchCase {
            schema: "cnime-nextword-r15-rust-batch-case-v1".to_owned(),
            case_id: "r15-feature".to_owned(),
            split: "validation".to_owned(),
            domain: "conversation".to_owned(),
            context_tokens: vec!["机器".to_owned(), "学习".to_owned()],
            gold: Gold {
                two: Some("模型训练".to_owned()),
                three: None,
            },
            baseline: Vec::new(),
            hybrid: Vec::new(),
        };
        let mut candidate = State::new("模型训练".to_owned());
        candidate.add("direct_multi2_assoc".to_owned(), 1.0, 3);
        candidate.finish();
        let features = shortlist_features(&case, 2, &candidate, NOVEL_SHORTLIST_FEATURES, 2);
        assert_eq!(
            features.iter().map(|value| value.0).collect::<Vec<_>>(),
            vec![
                1978, 3145, 3723, 1468, 540, 2082, 3317, 1493, 1741, 1244, 3105, 931, 7469, 4160,
                7828, 6985, 6805, 62422, 37809, 52174, 48921, 19001, 20011, 19157, 34217, 57810,
                29323, 36050, 31022, 62783,
            ]
        );
        assert!(
            features
                .iter()
                .any(|(index, _)| (4096..8192).contains(index))
        );
        assert!(features.iter().any(|(index, _)| *index >= 8192));
    }

    #[test]
    fn r11_fusion_calibration_only_scales_general_residuals() {
        assert_eq!(
            fuse_shortlist_score("conversation", 0.75, -0.4, 1, 0.125),
            0.7
        );
        assert_eq!(
            fuse_shortlist_score("bank-query", 0.75, -0.4, 1, 0.125),
            -0.4
        );
        assert_eq!(
            fuse_shortlist_score("conversation", 0.75, -0.4, 0, 0.125),
            -0.4
        );
    }

    #[test]
    fn zero_general_residual_scale_preserves_exact_heuristic_order() {
        let case = BatchCase {
            schema: "cnime-nextword-r10-rust-batch-case-v1".to_owned(),
            case_id: "r11-zero-scale".to_owned(),
            split: "validation".to_owned(),
            domain: "office-governance".to_owned(),
            context_tokens: vec!["现有".to_owned(), "顺序".to_owned()],
            gold: Gold {
                two: Some("保持不变".to_owned()),
                three: None,
            },
            baseline: Vec::new(),
            hybrid: Vec::new(),
        };
        let mut selected = vec![
            State::new("保持不变".to_owned()),
            State::new("不得扰动".to_owned()),
        ];
        selected[0].heuristic = 0.50000001;
        selected[1].heuristic = 0.5;
        let ranker = Int8ShortlistRanker::new_with_schema(
            vec![0; R11_SHORTLIST_FEATURES],
            1.0,
            1.0 / 127.0,
            1.0,
            1,
        )
        .unwrap();
        rerank_selected_pool(
            &case,
            2,
            &mut selected,
            &ranker,
            ResidualRerankConfig::default(),
        )
        .unwrap();
        assert_eq!(selected[0].term, "保持不变");
        assert_eq!(selected[1].term, "不得扰动");
    }

    #[test]
    fn novel_activation_margin_keeps_baseline_until_residual_is_confident() {
        let case = BatchCase {
            schema: "cnime-nextword-r15-rust-batch-case-v1".to_owned(),
            case_id: "r15-activation-margin".to_owned(),
            split: "validation".to_owned(),
            domain: "conversation".to_owned(),
            context_tokens: vec!["小说".to_owned(), "语境".to_owned()],
            gold: Gold {
                two: Some("原先候选".to_owned()),
                three: None,
            },
            baseline: Vec::new(),
            hybrid: Vec::new(),
        };
        let mut baseline = vec![
            State::new("原先候选".to_owned()),
            State::new("教师候选".to_owned()),
        ];
        baseline[0].heuristic = 1.0;
        baseline[1].heuristic = 0.99;
        let target_feature = R11_SHORTLIST_FEATURES
            + usize::from(feature_hash(
                "novel_term:教师候选",
                NOVEL_SHORTLIST_FEATURES - R11_SHORTLIST_FEATURES,
            ));
        let first_features =
            shortlist_features(&case, 2, &baseline[0], NOVEL_SHORTLIST_FEATURES, 2);
        assert!(
            !first_features
                .iter()
                .any(|(index, _)| usize::from(*index) == target_feature)
        );
        let mut weights = vec![0; NOVEL_SHORTLIST_FEATURES];
        weights[target_feature] = 100;
        let ranker = Int8ShortlistRanker::new_with_schema_and_novel_scale(
            weights,
            1.0,
            1.0 / 127.0,
            1.0,
            2,
            Some(0.01),
        )
        .unwrap();

        let mut gated = baseline.clone();
        rerank_selected_pool(
            &case,
            2,
            &mut gated,
            &ranker,
            ResidualRerankConfig {
                novel_scale: 1.0,
                novel_activation_margin: 2.0,
                ..ResidualRerankConfig::default()
            },
        )
        .unwrap();
        assert_eq!(gated[0].term, "原先候选");

        let mut certain_baseline = baseline.clone();
        rerank_selected_pool(
            &case,
            2,
            &mut certain_baseline,
            &ranker,
            ResidualRerankConfig {
                novel_scale: 1.0,
                novel_activation_margin: 0.5,
                novel_maximum_base_margin: Some(0.005),
                ..ResidualRerankConfig::default()
            },
        )
        .unwrap();
        assert_eq!(certain_baseline[0].term, "原先候选");

        let mut active = baseline;
        rerank_selected_pool(
            &case,
            2,
            &mut active,
            &ranker,
            ResidualRerankConfig {
                novel_scale: 1.0,
                novel_activation_margin: 0.5,
                novel_maximum_base_margin: Some(0.1),
                ..ResidualRerankConfig::default()
            },
        )
        .unwrap();
        assert_eq!(active[0].term, "教师候选");
    }

    #[test]
    fn protected_pool_keeps_core_and_appends_extension() {
        let mut candidates = Vec::new();
        for index in 0..CORE_POOL_LIMIT {
            let mut candidate = State::new(format!("core-{index:03}"));
            candidate.add(
                "char16".to_owned(),
                if index + 1 == CORE_POOL_LIMIT {
                    0.0
                } else {
                    1.0
                },
                index + 1,
            );
            candidate.finish();
            candidates.push(candidate);
        }
        let mut extension = State::new("new-boundary".to_owned());
        extension.add("direct_multi2_assoc".to_owned(), 1.0, 1);
        extension.finish();
        candidates.push(extension);

        let selected = select_protected_pool(&candidates);
        assert_eq!(selected.len(), CORE_POOL_LIMIT + 1);
        assert!(selected.iter().any(|value| value.term == "core-000"));
        assert!(selected.iter().any(|value| value.term == "new-boundary"));
        assert_eq!(
            selected
                .iter()
                .filter(|value| value.term.starts_with("core-"))
                .count(),
            CORE_POOL_LIMIT
        );
    }
}
