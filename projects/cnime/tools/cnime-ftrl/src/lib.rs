mod binary;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

use ime_context::ContextFeaturesV2;

pub use binary::{FEATURE_SCHEMA_V1, FEATURE_SCHEMA_V2, FEATURE_SCHEMA_V3};

const MAX_DATA_ROWS: usize = 100_000_000;
const MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_DIMENSION: usize = 1 << 22;
const END_BOUNDARY_INDEX_MAGIC: &[u8; 8] = b"CNIMEEND";
const END_BOUNDARY_RECORD_BYTES: usize = 12;
pub const END_BOUNDARY_MIN_OBSERVATIONS: u64 = 32;
const END_BOUNDARY_SMOOTHING: f64 = 8.0;
const END_BOUNDARY_MAX_ABS_LOG_ODDS: f64 = 3.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub case_id: String,
    pub split: String,
    pub domain: String,
    pub source_group: String,
    pub context: String,
    pub pinyin: String,
    pub target: String,
    pub candidate: String,
    pub stable_id: u64,
    pub base_weight: f32,
    pub base_rank: usize,
    pub source_class: String,
    pub input_mode: String,
    pub correction_kind: String,
    pub correction_cost: u16,
    pub correction_count: u8,
    pub segment_count: usize,
    pub ngram_scores: [f32; 5],
}

#[derive(Debug, Clone, Copy)]
pub struct CandidateGenerationFeatures<'a> {
    pub context: &'a str,
    pub raw_pinyin: &'a str,
    pub candidate: &'a str,
    pub base_weight: f32,
    pub base_rank: usize,
    pub input_mode: &'a str,
    pub correction_kind: &'a str,
    pub correction_cost: u16,
    pub correction_count: u8,
    pub segment_count: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct ExactContextCandidate<'a> {
    pub term: &'a str,
    pub base_log_score: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EndBoundaryCounts {
    pub standalone: u64,
    pub continuation_start: u64,
}

/// Compact evidence that a one-character tail is a complete token at the current composition end.
///
/// The index deliberately stores only aggregate counts for one Unicode scalar. It cannot recreate
/// source sentences, and it does not decide a candidate by itself. The product layer combines its
/// smoothed log-odds with the decoder score while preserving the original Top-1.
#[derive(Clone, Debug)]
pub struct EndBoundaryIndex {
    entries: Vec<(u32, u32, u32)>,
}

impl EndBoundaryIndex {
    #[must_use]
    pub fn from_counts(counts: impl IntoIterator<Item = (char, EndBoundaryCounts)>) -> Self {
        let mut merged = BTreeMap::<char, EndBoundaryCounts>::new();
        for (character, counts) in counts {
            if !is_han(character) {
                continue;
            }
            let entry = merged.entry(character).or_default();
            entry.standalone = entry.standalone.saturating_add(counts.standalone);
            entry.continuation_start = entry
                .continuation_start
                .saturating_add(counts.continuation_start);
        }
        let entries = merged
            .into_iter()
            .filter(|(character, counts)| {
                is_han(*character)
                    && counts.standalone.saturating_add(counts.continuation_start)
                        >= END_BOUNDARY_MIN_OBSERVATIONS
            })
            .map(|(character, counts)| {
                (
                    character as u32,
                    counts.standalone.min(u64::from(u32::MAX)) as u32,
                    counts.continuation_start.min(u64::from(u32::MAX)) as u32,
                )
            })
            .collect::<Vec<_>>();
        Self { entries }
    }

    pub fn read(path: &Path) -> io::Result<Self> {
        let bytes = fs::read(path)?;
        if bytes.len() < 16 || &bytes[..8] != END_BOUNDARY_INDEX_MAGIC {
            return Err(input_error("invalid end-boundary index header"));
        }
        let count = u64::from_le_bytes(bytes[8..16].try_into().unwrap()) as usize;
        if bytes.len() != 16 + count.saturating_mul(END_BOUNDARY_RECORD_BYTES) {
            return Err(input_error("invalid end-boundary index length"));
        }
        let mut entries = Vec::with_capacity(count);
        for record in bytes[16..].chunks_exact(END_BOUNDARY_RECORD_BYTES) {
            let scalar = u32::from_le_bytes(record[..4].try_into().unwrap());
            let standalone = u32::from_le_bytes(record[4..8].try_into().unwrap());
            let continuation_start = u32::from_le_bytes(record[8..12].try_into().unwrap());
            let character = char::from_u32(scalar)
                .filter(|character| is_han(*character))
                .ok_or_else(|| input_error("invalid end-boundary index character"))?;
            if u64::from(standalone).saturating_add(u64::from(continuation_start))
                < END_BOUNDARY_MIN_OBSERVATIONS
            {
                return Err(input_error("under-supported end-boundary index entry"));
            }
            entries.push((character as u32, standalone, continuation_start));
        }
        if entries.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
            return Err(input_error("end-boundary index is not strictly sorted"));
        }
        Ok(Self { entries })
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn counts(&self, character: char) -> Option<EndBoundaryCounts> {
        self.entries
            .binary_search_by_key(&(character as u32), |entry| entry.0)
            .ok()
            .map(|index| EndBoundaryCounts {
                standalone: u64::from(self.entries[index].1),
                continuation_start: u64::from(self.entries[index].2),
            })
    }

    /// Returns smoothed log-odds of a single Han character being a complete token rather than the
    /// start of a longer token. Multi-character tails intentionally remain for the language model.
    #[must_use]
    pub fn completion_log_odds(&self, terminal_term: &str) -> Option<f64> {
        let mut characters = terminal_term.chars();
        let character = characters.next()?;
        if characters.next().is_some() {
            return None;
        }
        let counts = self.counts(character)?;
        Some(
            ((counts.standalone as f64 + END_BOUNDARY_SMOOTHING)
                / (counts.continuation_start as f64 + END_BOUNDARY_SMOOTHING))
                .ln()
                .clamp(
                    -END_BOUNDARY_MAX_ABS_LOG_ODDS,
                    END_BOUNDARY_MAX_ABS_LOG_ODDS,
                ),
        )
    }
}

pub fn build_end_boundary_index(source: &Path, output: &Path) -> io::Result<usize> {
    let mut counts = BTreeMap::<char, EndBoundaryCounts>::new();
    for raw in BufReader::new(File::open(source)?).lines() {
        let raw = raw?;
        if raw.len() > MAX_LINE_BYTES {
            return Err(input_error("end-boundary source line exceeds size limit"));
        }
        for token in raw.split_whitespace() {
            let mut characters = token.chars();
            let Some(first) = characters.next() else {
                continue;
            };
            if !is_han(first) || !characters.clone().all(is_han) {
                continue;
            }
            let entry = counts.entry(first).or_default();
            if characters.next().is_none() {
                entry.standalone = entry.standalone.saturating_add(1);
            } else {
                entry.continuation_start = entry.continuation_start.saturating_add(1);
            }
        }
    }
    let index = EndBoundaryIndex::from_counts(counts);
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut writer = File::create(output)?;
    writer.write_all(END_BOUNDARY_INDEX_MAGIC)?;
    writer.write_all(&(index.entries.len() as u64).to_le_bytes())?;
    for (scalar, standalone, continuation_start) in &index.entries {
        writer.write_all(&scalar.to_le_bytes())?;
        writer.write_all(&standalone.to_le_bytes())?;
        writer.write_all(&continuation_start.to_le_bytes())?;
    }
    Ok(index.entries.len())
}

pub const EXACT_CONTEXT_MIN_GAIN: f64 = 0.85;
pub const EXACT_CONTEXT_MIN_DELTA: f64 = 0.62;
pub const EXACT_CONTEXT_MAX_BASE_LOG_SCORE_GAP: f64 = 3.0;
pub const EXACT_CONTEXT_BASE_GAP_PENALTY: f64 = 0.15;
pub const EXACT_CONTEXT_MIN_GUARD_DELTA: f64 = -0.225;
const EXACT_CONTEXT_INDEX_MAGIC: &[u8; 8] = b"CNIMCTX1";

#[derive(Debug, Clone)]
pub struct ExactContextIndex {
    hashes: Vec<u64>,
}

impl ExactContextIndex {
    #[must_use]
    pub fn from_phrases<'a>(phrases: impl IntoIterator<Item = &'a str>) -> Self {
        let mut hashes = phrases
            .into_iter()
            .map(context_phrase_hash)
            .collect::<Vec<_>>();
        hashes.sort_unstable();
        hashes.dedup();
        Self { hashes }
    }

    pub fn read(path: &Path) -> io::Result<Self> {
        let bytes = fs::read(path)?;
        if bytes.len() < 16 || &bytes[..8] != EXACT_CONTEXT_INDEX_MAGIC {
            return Err(input_error("invalid exact-context index header"));
        }
        let count = u64::from_le_bytes(bytes[8..16].try_into().unwrap()) as usize;
        if bytes.len() != 16 + count.saturating_mul(8) {
            return Err(input_error("invalid exact-context index length"));
        }
        let mut hashes = bytes[16..]
            .chunks_exact(8)
            .map(|chunk| u64::from_le_bytes(chunk.try_into().unwrap()))
            .collect::<Vec<_>>();
        if hashes.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(input_error("exact-context index is not strictly sorted"));
        }
        hashes.shrink_to_fit();
        Ok(Self { hashes })
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.hashes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }

    #[must_use]
    pub fn supports(&self, context: &str, candidate: &str) -> bool {
        if candidate.chars().count() != 1 {
            return false;
        }
        let suffix = context
            .chars()
            .rev()
            .take_while(|character| is_han(*character))
            .take(2)
            .collect::<Vec<_>>();
        if suffix.is_empty() {
            return false;
        }
        for width in (1..=suffix.len()).rev() {
            let mut phrase = suffix[..width].iter().rev().collect::<String>();
            phrase.push_str(candidate);
            if self
                .hashes
                .binary_search(&context_phrase_hash(&phrase))
                .is_ok()
            {
                return true;
            }
        }
        false
    }
}

pub fn build_exact_context_index(source: &Path, output: &Path) -> io::Result<usize> {
    let mut hashes = Vec::new();
    for raw in BufReader::new(File::open(source)?).lines() {
        let tokens = raw?
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if !(2..=3).contains(&tokens.len()) || tokens.iter().any(|token| token.chars().count() != 1)
        {
            continue;
        }
        for start in 0..tokens.len() - 1 {
            hashes.push(context_phrase_hash(&tokens[start..].concat()));
        }
    }
    hashes.sort_unstable();
    hashes.dedup();
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut writer = File::create(output)?;
    writer.write_all(EXACT_CONTEXT_INDEX_MAGIC)?;
    writer.write_all(&(hashes.len() as u64).to_le_bytes())?;
    for hash in &hashes {
        writer.write_all(&hash.to_le_bytes())?;
    }
    Ok(hashes.len())
}

fn context_phrase_hash(value: &str) -> u64 {
    fnv1a(
        [b"exact-context-phrase\0".as_slice(), value.as_bytes()]
            .concat()
            .as_slice(),
    )
}

fn is_han(character: char) -> bool {
    matches!(character as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff)
}

#[derive(Debug, Clone)]
pub struct FtrlConfig {
    pub dimension: usize,
    pub epochs: usize,
    pub alpha: f32,
    pub beta: f32,
    pub l1: f32,
    pub l2: f32,
}

impl Default for FtrlConfig {
    fn default() -> Self {
        Self {
            dimension: 1 << 18,
            epochs: 8,
            alpha: 0.08,
            beta: 1.0,
            l1: 0.1,
            l2: 1.0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrainReport {
    pub train_cases: usize,
    pub train_rows: usize,
    pub positive_rows: usize,
    pub epochs: usize,
    pub dimension: usize,
    pub nonzero_weights: usize,
    pub final_log_loss: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub dimension: usize,
    pub feature_schema: u32,
    pub weights: Vec<(u32, f32)>,
}

impl Model {
    pub fn score(&self, row: &Row) -> f64 {
        let mut score = 0.0_f64;
        for feature in hashed_features(row, self.dimension, self.feature_schema) {
            if let Ok(position) = self
                .weights
                .binary_search_by_key(&(feature.index as u32), |(index, _)| *index)
            {
                score += f64::from(self.weights[position].1 * feature.value);
            }
        }
        sigmoid(score)
    }

    pub fn explain(&self, row: &Row) -> Vec<Explanation> {
        let mut result = Vec::new();
        for feature in named_features(row, self.feature_schema) {
            let index = feature_index(&feature.name, self.dimension) as u32;
            let weight = self
                .weights
                .binary_search_by_key(&index, |(stored, _)| *stored)
                .ok()
                .map(|position| self.weights[position].1)
                .unwrap_or(0.0);
            result.push(Explanation {
                name: feature.name,
                value: feature.value,
                weight,
                contribution: feature.value * weight,
            });
        }
        result.sort_by(|left, right| {
            right
                .contribution
                .abs()
                .partial_cmp(&left.contribution.abs())
                .unwrap_or(Ordering::Equal)
                .then_with(|| left.name.cmp(&right.name))
        });
        result
    }

    /// Scores one real decoder candidate with the same schema used during offline training.
    ///
    /// The keystroke protocol intentionally carries no application/domain label. Product
    /// generation therefore uses the frozen `unknown` domain and relies on global correction,
    /// candidate, pinyin and bounded left-context features.
    pub fn score_generation(&self, features: CandidateGenerationFeatures<'_>) -> f64 {
        self.score(&Row {
            case_id: "product-generation".to_owned(),
            split: "product".to_owned(),
            domain: "unknown".to_owned(),
            source_group: "product-generation".to_owned(),
            context: features.context.to_owned(),
            pinyin: features.raw_pinyin.to_owned(),
            target: String::new(),
            candidate: features.candidate.to_owned(),
            stable_id: 1,
            base_weight: features.base_weight,
            base_rank: features.base_rank,
            source_class: "licensed".to_owned(),
            input_mode: features.input_mode.to_owned(),
            correction_kind: features.correction_kind.to_owned(),
            correction_cost: features.correction_cost,
            correction_count: features.correction_count,
            segment_count: features.segment_count,
            ngram_scores: [0.0; 5],
        })
    }

    /// Measures only the conditional evidence at the boundary between the recent clause and a
    /// candidate's first character. Subtracting the context-free logit removes global character
    /// frequency, so this score can be observed in shadow without changing the production list.
    #[must_use]
    pub fn head_boundary_gain(
        &self,
        context: &str,
        first_pinyin: &str,
        first_character: char,
    ) -> f64 {
        let candidate = first_character.to_string();
        let contextual = self.score_generation(CandidateGenerationFeatures {
            context,
            raw_pinyin: first_pinyin,
            candidate: &candidate,
            base_weight: 1.0,
            base_rank: 1,
            input_mode: "head-boundary",
            correction_kind: "none",
            correction_cost: 0,
            correction_count: 0,
            segment_count: 1,
        });
        let prior = self.score_generation(CandidateGenerationFeatures {
            context: "",
            raw_pinyin: first_pinyin,
            candidate: &candidate,
            base_weight: 1.0,
            base_rank: 1,
            input_mode: "head-boundary",
            correction_kind: "none",
            correction_cost: 0,
            correction_count: 0,
            segment_count: 1,
        });
        probability_logit(contextual) - probability_logit(prior)
    }
}

fn probability_logit(probability: f64) -> f64 {
    let bounded = probability.clamp(1e-9, 1.0 - 1e-9);
    (bounded / (1.0 - bounded)).ln()
}

fn exact_generation_probability(
    model: &Model,
    context: &str,
    pinyin: &str,
    candidate: &str,
) -> f64 {
    model.score_generation(CandidateGenerationFeatures {
        context,
        raw_pinyin: pinyin,
        candidate,
        base_weight: 1.0,
        base_rank: 1,
        input_mode: "exact",
        correction_kind: "none",
        correction_cost: 0,
        correction_count: 0,
        segment_count: 1,
    })
}

fn exact_context_gain(model: &Model, context: &str, pinyin: &str, candidate: &str) -> f64 {
    let contextual = exact_generation_probability(model, context, pinyin, candidate);
    let prior = exact_generation_probability(model, "", pinyin, candidate);
    probability_logit(contextual) - probability_logit(prior)
}

#[must_use]
pub fn select_exact_context_candidate(
    model: &Model,
    guard_model: Option<&Model>,
    context_index: Option<&ExactContextIndex>,
    context: &str,
    pinyin: &str,
    candidates: &[ExactContextCandidate<'_>],
) -> usize {
    if context.is_empty() || candidates.len() < 2 {
        return 0;
    }
    let Some(context_index) = context_index else {
        return 0;
    };
    let base_log_score = candidates[0].base_log_score;
    let scores = candidates
        .iter()
        .map(|candidate| {
            let base_log_gap = (base_log_score - candidate.base_log_score).max(0.0);
            if base_log_gap > EXACT_CONTEXT_MAX_BASE_LOG_SCORE_GAP {
                return None;
            }
            let gain = exact_context_gain(model, context, pinyin, candidate.term);
            let fused = gain - EXACT_CONTEXT_BASE_GAP_PENALTY * base_log_gap;
            (gain.is_finite() && fused.is_finite()).then_some((gain, fused))
        })
        .collect::<Vec<_>>();
    let Some((base_gain, base_score)) = scores.first().copied().flatten() else {
        return 0;
    };
    let Some((selected_index, (selected_gain, selected_score))) = scores
        .iter()
        .enumerate()
        .filter_map(|(index, score)| score.map(|value| (index, value)))
        .max_by(|left, right| {
            left.1
                .1
                .total_cmp(&right.1.1)
                .then_with(|| right.0.cmp(&left.0))
        })
    else {
        return 0;
    };
    if selected_index > 0
        && selected_gain >= EXACT_CONTEXT_MIN_GAIN
        && selected_score - base_score >= EXACT_CONTEXT_MIN_DELTA
        && selected_gain > base_gain
    {
        if !context_index.supports(context, candidates[selected_index].term) {
            return 0;
        }
        if let Some(guard) = guard_model {
            let base_guard = exact_context_gain(guard, context, pinyin, candidates[0].term);
            let selected_guard =
                exact_context_gain(guard, context, pinyin, candidates[selected_index].term);
            if selected_guard - base_guard < EXACT_CONTEXT_MIN_GUARD_DELTA {
                return 0;
            }
        }
        selected_index
    } else {
        0
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExactContextReport {
    pub cases: usize,
    pub top1: usize,
    pub base_top1: usize,
    pub improved: usize,
    pub regressed: usize,
    pub activated: usize,
}

pub fn evaluate_exact_context(
    rows: &[Row],
    model: &Model,
    guard_model: Option<&Model>,
    context_index: Option<&ExactContextIndex>,
    split: &str,
) -> io::Result<ExactContextReport> {
    let mut grouped = BTreeMap::<&str, Vec<&Row>>::new();
    for row in rows
        .iter()
        .filter(|row| split == "all" || row.split == split)
    {
        grouped.entry(&row.case_id).or_default().push(row);
    }
    let mut report = ExactContextReport::default();
    for (_case_id, mut case_rows) in grouped {
        case_rows.sort_by_key(|row| row.base_rank);
        let first = case_rows[0];
        let candidates = case_rows
            .iter()
            .map(|row| ExactContextCandidate {
                term: &row.candidate,
                // Frozen exact-context evaluation rows carry dictionary frequencies.
                base_log_score: f64::from(row.base_weight.max(f32::MIN_POSITIVE)).ln(),
            })
            .collect::<Vec<_>>();
        let selected = select_exact_context_candidate(
            model,
            guard_model,
            context_index,
            &first.context,
            &first.pinyin,
            &candidates,
        );
        let base_correct = case_rows[0].candidate == first.target;
        let selected_correct = case_rows[selected].candidate == first.target;
        report.cases += 1;
        report.base_top1 += usize::from(base_correct);
        report.top1 += usize::from(selected_correct);
        report.improved += usize::from(!base_correct && selected_correct);
        report.regressed += usize::from(base_correct && !selected_correct);
        report.activated += usize::from(selected > 0);
    }
    Ok(report)
}

pub fn write_exact_context_report(
    path: &Path,
    split: &str,
    report: &ExactContextReport,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        path,
        format!(
            concat!(
                "{{\n  \"schema\":\"cnime-exact-context-evaluation-v1\",\n",
                "  \"split\":\"{}\",\n  \"cases\":{},\n",
                "  \"model_top1\":{:.8},\n  \"base_top1\":{:.8},\n",
                "  \"improved\":{},\n  \"regressed\":{},\n",
                "  \"activated\":{},\n  \"unchanged\":{}\n}}\n"
            ),
            clean_json(split),
            report.cases,
            ratio(report.top1, report.cases),
            ratio(report.base_top1, report.cases),
            report.improved,
            report.regressed,
            report.activated,
            report.cases.saturating_sub(report.activated),
        ),
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct Explanation {
    pub name: String,
    pub value: f32,
    pub weight: f32,
    pub contribution: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScoreReport {
    pub cases: usize,
    pub top1: usize,
    pub recall3: usize,
    pub reciprocal_rank_sum: f64,
    pub base_top1: usize,
    pub base_recall3: usize,
    pub base_reciprocal_rank_sum: f64,
    pub improved_cases: usize,
    pub regressed_cases: usize,
    pub log_loss_sum: f64,
    pub brier_sum: f64,
    confidence_count: [usize; 10],
    confidence_sum: [f64; 10],
    confidence_correct: [usize; 10],
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DataAudit {
    pub cases: usize,
    pub source_groups: usize,
    pub splits: BTreeMap<String, usize>,
    pub domains: BTreeMap<String, usize>,
    pub source_classes: BTreeMap<String, usize>,
    pub promotion_blockers: Vec<String>,
}

impl DataAudit {
    #[must_use]
    pub fn eligible_for_product_quality_claim(&self) -> bool {
        self.promotion_blockers.is_empty()
    }
}

impl ScoreReport {
    pub fn mrr(&self) -> f64 {
        if self.cases == 0 {
            0.0
        } else {
            self.reciprocal_rank_sum / self.cases as f64
        }
    }

    pub fn base_mrr(&self) -> f64 {
        if self.cases == 0 {
            0.0
        } else {
            self.base_reciprocal_rank_sum / self.cases as f64
        }
    }

    pub fn log_loss(&self) -> f64 {
        if self.cases == 0 {
            0.0
        } else {
            self.log_loss_sum / self.cases as f64
        }
    }

    pub fn brier(&self) -> f64 {
        if self.cases == 0 {
            0.0
        } else {
            self.brier_sum / self.cases as f64
        }
    }

    pub fn expected_calibration_error(&self) -> f64 {
        if self.cases == 0 {
            return 0.0;
        }
        self.confidence_count
            .iter()
            .enumerate()
            .filter(|(_, count)| **count > 0)
            .map(|(index, count)| {
                let accuracy = self.confidence_correct[index] as f64 / *count as f64;
                let confidence = self.confidence_sum[index] / *count as f64;
                (accuracy - confidence).abs() * *count as f64 / self.cases as f64
            })
            .sum()
    }
}

#[derive(Debug, Clone)]
struct NamedFeature {
    name: String,
    value: f32,
}

#[derive(Debug, Clone, Copy)]
struct Feature {
    index: usize,
    value: f32,
}

pub fn read_rows(path: &Path) -> io::Result<Vec<Row>> {
    let reader = BufReader::new(File::open(path)?);
    let mut rows = Vec::new();
    for (line_index, raw_line) in reader.lines().enumerate() {
        let line = raw_line?;
        if line.len() > MAX_LINE_BYTES {
            return Err(invalid(format!(
                "{}:{} line exceeds size limit",
                path.display(),
                line_index + 1
            )));
        }
        if line_index == 0 && line.starts_with("case_id\tsplit\t") {
            continue;
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if rows.len() >= MAX_DATA_ROWS {
            return Err(invalid("dataset row count exceeds limit"));
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if !matches!(fields.len(), 11 | 17 | 22) {
            return Err(invalid(format!(
                "{}:{} expected 11 legacy, 17 v2, or 22 n-gram TSV columns",
                path.display(),
                line_index + 1
            )));
        }
        let stable_id = u64::from_str_radix(fields[8], 16).map_err(|error| {
            invalid(format!(
                "{}:{} invalid stable ID: {error}",
                path.display(),
                line_index + 1
            ))
        })?;
        let base_weight = fields[9].parse::<f32>().map_err(|error| {
            invalid(format!(
                "{}:{} invalid base weight: {error}",
                path.display(),
                line_index + 1
            ))
        })?;
        let base_rank = fields[10].parse::<usize>().map_err(|error| {
            invalid(format!(
                "{}:{} invalid base rank: {error}",
                path.display(),
                line_index + 1
            ))
        })?;
        let (
            source_class,
            input_mode,
            correction_kind,
            correction_cost,
            correction_count,
            segment_count,
        ) = if fields.len() >= 17 {
            (
                fields[11].to_owned(),
                fields[12].to_owned(),
                fields[13].to_owned(),
                fields[14].parse::<u16>().map_err(|error| {
                    invalid(format!(
                        "{}:{} invalid correction cost: {error}",
                        path.display(),
                        line_index + 1
                    ))
                })?,
                fields[15].parse::<u8>().map_err(|error| {
                    invalid(format!(
                        "{}:{} invalid correction count: {error}",
                        path.display(),
                        line_index + 1
                    ))
                })?,
                fields[16].parse::<usize>().map_err(|error| {
                    invalid(format!(
                        "{}:{} invalid segment count: {error}",
                        path.display(),
                        line_index + 1
                    ))
                })?,
            )
        } else {
            (
                "synthetic".to_owned(),
                "exact".to_owned(),
                "none".to_owned(),
                0,
                0,
                1,
            )
        };
        let mut ngram_scores = [0.0_f32; 5];
        if fields.len() == 22 {
            for (index, value) in fields[17..22].iter().enumerate() {
                ngram_scores[index] = value.parse::<f32>().map_err(|error| {
                    invalid(format!(
                        "{}:{} invalid n-gram score: {error}",
                        path.display(),
                        line_index + 1
                    ))
                })?;
            }
        }
        if [0_usize, 1, 2, 3, 5, 6, 7]
            .into_iter()
            .any(|index| fields[index].is_empty())
            || !base_weight.is_finite()
            || base_weight < 0.0
            || base_rank == 0
            || !matches!(
                source_class.as_str(),
                "synthetic" | "licensed" | "consented-deidentified"
            )
            || !matches!(input_mode.as_str(), "exact" | "typo" | "correction")
            || !matches!(
                correction_kind.as_str(),
                "none"
                    | "keyboard-neighbor"
                    | "transposition"
                    | "missing-letter"
                    | "extra-letter"
                    | "fuzzy-initial"
                    | "fuzzy-final"
            )
            || correction_count > 2
            || (correction_count == 0) != (correction_cost == 0)
            || segment_count == 0
            || segment_count > 16
            || ngram_scores
                .iter()
                .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
        {
            return Err(invalid(format!(
                "{}:{} contains empty or invalid fields",
                path.display(),
                line_index + 1
            )));
        }
        rows.push(Row {
            case_id: fields[0].to_owned(),
            split: fields[1].to_owned(),
            domain: fields[2].to_owned(),
            source_group: fields[3].to_owned(),
            context: fields[4].to_owned(),
            pinyin: fields[5].to_owned(),
            target: fields[6].to_owned(),
            candidate: fields[7].to_owned(),
            stable_id,
            base_weight,
            base_rank,
            source_class,
            input_mode,
            correction_kind,
            correction_cost,
            correction_count,
            segment_count,
            ngram_scores,
        });
    }
    validate_cases(&rows)?;
    Ok(rows)
}

pub fn audit_rows(rows: &[Row]) -> DataAudit {
    let mut audit = DataAudit::default();
    let mut seen = BTreeSet::<&str>::new();
    let mut source_groups = BTreeSet::<&str>::new();
    for row in rows {
        if !seen.insert(row.case_id.as_str()) {
            continue;
        }
        audit.cases += 1;
        source_groups.insert(row.source_group.as_str());
        *audit.splits.entry(row.split.clone()).or_default() += 1;
        *audit.domains.entry(row.domain.clone()).or_default() += 1;
        *audit
            .source_classes
            .entry(row.source_class.clone())
            .or_default() += 1;
    }
    audit.source_groups = source_groups.len();
    if audit.source_classes.get("synthetic").copied().unwrap_or(0) > 0 {
        audit
            .promotion_blockers
            .push("dataset contains synthetic cases".to_owned());
    }
    if audit.domains.len() < 5 {
        audit
            .promotion_blockers
            .push("fewer than five evaluated domains".to_owned());
    }
    if audit.splits.get("train").copied().unwrap_or(0) < 10_000 {
        audit
            .promotion_blockers
            .push("fewer than 10000 training cases".to_owned());
    }
    if audit.splits.get("test").copied().unwrap_or(0) < 1_000 {
        audit
            .promotion_blockers
            .push("fewer than 1000 frozen test cases".to_owned());
    }
    audit
}

pub fn write_data_audit(path: &Path, audit: &DataAudit) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        path,
        format!(
            concat!(
                "{{\n  \"schema\":\"cnime-ranking-data-audit-v1\",\n",
                "  \"cases\":{},\n  \"source_groups\":{},\n",
                "  \"splits\":{},\n  \"domains\":{},\n  \"source_classes\":{},\n",
                "  \"eligible_for_product_quality_claim\":{},\n",
                "  \"promotion_blockers\":{}\n}}\n"
            ),
            audit.cases,
            audit.source_groups,
            json_counts(&audit.splits),
            json_counts(&audit.domains),
            json_counts(&audit.source_classes),
            audit.eligible_for_product_quality_claim(),
            json_strings(&audit.promotion_blockers)
        ),
    )
}

fn validate_cases(rows: &[Row]) -> io::Result<()> {
    let mut cases: BTreeMap<&str, Vec<&Row>> = BTreeMap::new();
    for row in rows {
        if !matches!(row.split.as_str(), "train" | "validation" | "test") {
            return Err(invalid(format!(
                "case {} has unsupported split {}",
                row.case_id, row.split
            )));
        }
        cases.entry(&row.case_id).or_default().push(row);
    }
    let mut source_splits = BTreeMap::<&str, &str>::new();
    let mut example_splits = BTreeMap::<(&str, &str, &str, &str), &str>::new();
    for (case_id, rows) in cases {
        let first = rows[0];
        if rows.iter().any(|row| {
            row.split != first.split
                || row.domain != first.domain
                || row.context != first.context
                || row.pinyin != first.pinyin
                || row.target != first.target
                || row.source_class != first.source_class
                || row.input_mode != first.input_mode
                || row.correction_kind != first.correction_kind
                || row.correction_cost != first.correction_cost
                || row.correction_count != first.correction_count
                || row.segment_count != first.segment_count
        }) {
            return Err(invalid(format!("case {case_id} has inconsistent rows")));
        }
        let unique: BTreeSet<&str> = rows.iter().map(|row| row.candidate.as_str()).collect();
        if unique.len() != rows.len() || !unique.contains(first.target.as_str()) {
            return Err(invalid(format!(
                "case {case_id} has duplicate candidates or missing target"
            )));
        }
        if source_splits
            .insert(&first.source_group, &first.split)
            .is_some_and(|split| split != first.split)
        {
            return Err(invalid(format!(
                "source group {} crosses dataset splits",
                first.source_group
            )));
        }
        let example = (
            first.domain.as_str(),
            first.context.as_str(),
            first.pinyin.as_str(),
            first.target.as_str(),
        );
        if example_splits
            .insert(example, &first.split)
            .is_some_and(|split| split != first.split)
        {
            return Err(invalid(format!(
                "example content for case {case_id} crosses dataset splits"
            )));
        }
    }
    Ok(())
}

pub fn train(rows: &[Row], config: &FtrlConfig) -> io::Result<(Model, TrainReport)> {
    validate_config(config)?;
    let train_rows: Vec<&Row> = rows.iter().filter(|row| row.split == "train").collect();
    if train_rows.is_empty() {
        return Err(input_error("dataset contains no train rows"));
    }
    let mut z = vec![0.0_f32; config.dimension];
    let mut n = vec![0.0_f32; config.dimension];
    let positive_rows = train_rows
        .iter()
        .filter(|row| row.candidate == row.target)
        .count();
    let train_cases: BTreeSet<&str> = train_rows.iter().map(|row| row.case_id.as_str()).collect();
    let mut final_loss = 0.0_f64;
    for epoch in 0..config.epochs {
        let mut loss = 0.0_f64;
        for row in &train_rows {
            let features = hashed_features(row, config.dimension, FEATURE_SCHEMA_V3);
            let mut raw = 0.0_f64;
            for feature in &features {
                raw += f64::from(weight_at(feature.index, &z, &n, config) * feature.value);
            }
            let prediction = sigmoid(raw).clamp(1e-7, 1.0 - 1e-7);
            let label = if row.candidate == row.target {
                1.0
            } else {
                0.0
            };
            loss += -(label * prediction.ln() + (1.0 - label) * (1.0 - prediction).ln());
            for feature in features {
                let gradient = (prediction as f32 - label as f32) * feature.value;
                let old_n = n[feature.index];
                let new_n = old_n + gradient * gradient;
                let sigma = (new_n.sqrt() - old_n.sqrt()) / config.alpha;
                let weight = weight_at(feature.index, &z, &n, config);
                z[feature.index] += gradient - sigma * weight;
                n[feature.index] = new_n;
            }
        }
        if epoch + 1 == config.epochs {
            final_loss = loss / train_rows.len() as f64;
        }
    }
    let weights: Vec<(u32, f32)> = (0..config.dimension)
        .filter_map(|index| {
            let weight = weight_at(index, &z, &n, config);
            (weight != 0.0).then_some((index as u32, weight))
        })
        .collect();
    let report = TrainReport {
        train_cases: train_cases.len(),
        train_rows: train_rows.len(),
        positive_rows,
        epochs: config.epochs,
        dimension: config.dimension,
        nonzero_weights: weights.len(),
        final_log_loss: final_loss,
    };
    Ok((
        Model {
            dimension: config.dimension,
            feature_schema: FEATURE_SCHEMA_V3,
            weights,
        },
        report,
    ))
}

fn weight_at(index: usize, z: &[f32], n: &[f32], config: &FtrlConfig) -> f32 {
    if z[index].abs() <= config.l1 {
        return 0.0;
    }
    let sign = if z[index] < 0.0 { -1.0 } else { 1.0 };
    -(z[index] - sign * config.l1) / ((config.beta + n[index].sqrt()) / config.alpha + config.l2)
}

pub fn write_model(path: &Path, model: &Model) -> io::Result<()> {
    binary::write(path, model)
}

/// The same model in the version-2 bitmap layout (smaller on disk, identical weights once read).
pub fn write_compact_model(path: &Path, model: &Model) -> io::Result<()> {
    binary::write_compact(path, model)
}

pub fn read_model(path: &Path) -> io::Result<Model> {
    binary::read(path)
}

pub fn write_train_report(path: &Path, report: &TrainReport) -> io::Result<()> {
    fs::write(
        path,
        format!(
            concat!(
                "{{\n  \"schema_version\":1,\n  \"train_cases\":{},\n",
                "  \"train_rows\":{},\n  \"positive_rows\":{},\n",
                "  \"epochs\":{},\n  \"dimension\":{},\n",
                "  \"nonzero_weights\":{},\n  \"final_log_loss\":{:.8}\n}}\n"
            ),
            report.train_cases,
            report.train_rows,
            report.positive_rows,
            report.epochs,
            report.dimension,
            report.nonzero_weights,
            report.final_log_loss
        ),
    )
}

pub fn write_predictions(
    path: &Path,
    rows: &[Row],
    model: &Model,
    split: &str,
) -> io::Result<ScoreReport> {
    let selected: Vec<&Row> = rows
        .iter()
        .filter(|row| split == "all" || row.split == split)
        .collect();
    if selected.is_empty() {
        return Err(input_error(format!(
            "dataset contains no rows for split {split}"
        )));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut output = String::from("case_id\tdomain\texpected\tcandidate\tscore\n");
    let mut scores = Vec::with_capacity(selected.len());
    for row in selected {
        let score = model.score(row);
        output.push_str(&format!(
            "{}\t{}\t{}\t{}\t{:.9}\n",
            clean_tsv(&row.case_id),
            clean_tsv(&row.domain),
            clean_tsv(&row.target),
            clean_tsv(&row.candidate),
            score
        ));
        scores.push((row, score));
    }
    fs::write(path, output)?;
    Ok(score_rows(&scores))
}

fn score_rows(rows: &[(&Row, f64)]) -> ScoreReport {
    let mut grouped: BTreeMap<&str, Vec<(&Row, f64)>> = BTreeMap::new();
    for (row, score) in rows {
        grouped.entry(&row.case_id).or_default().push((row, *score));
    }
    let mut report = ScoreReport {
        cases: grouped.len(),
        ..ScoreReport::default()
    };
    for (_, mut candidates) in grouped {
        let score_sum = candidates
            .iter()
            .map(|(_, score)| score.max(1e-12))
            .sum::<f64>()
            .max(1e-12);
        let target_probability = candidates
            .iter()
            .find(|(row, _)| row.candidate == row.target)
            .map_or(1e-12, |(_, score)| score.max(1e-12) / score_sum);
        report.log_loss_sum += -target_probability.max(1e-12).ln();
        report.brier_sum += candidates
            .iter()
            .map(|(row, score)| {
                let probability = score.max(1e-12) / score_sum;
                let label = if row.candidate == row.target {
                    1.0
                } else {
                    0.0
                };
                (probability - label).powi(2)
            })
            .sum::<f64>();
        candidates.sort_by(|(left_row, left_score), (right_row, right_score)| {
            right_score
                .partial_cmp(left_score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| left_row.candidate.cmp(&right_row.candidate))
        });
        if let Some(position) = candidates
            .iter()
            .position(|(row, _)| row.candidate == row.target)
        {
            let rank = position + 1;
            let base_rank = candidates[position].0.base_rank;
            if rank == 1 {
                report.top1 += 1;
            }
            if rank <= 3 {
                report.recall3 += 1;
            }
            report.reciprocal_rank_sum += 1.0 / rank as f64;
            if base_rank == 1 {
                report.base_top1 += 1;
            }
            if base_rank <= 3 {
                report.base_recall3 += 1;
            }
            report.base_reciprocal_rank_sum += 1.0 / base_rank as f64;
            report.improved_cases += usize::from(rank < base_rank);
            report.regressed_cases += usize::from(rank > base_rank);

            let confidence = candidates[0].1.max(1e-12) / score_sum;
            let bin = ((confidence * 10.0).floor() as usize).min(9);
            report.confidence_count[bin] += 1;
            report.confidence_sum[bin] += confidence;
            report.confidence_correct[bin] += usize::from(rank == 1);
        }
    }
    report
}

pub fn write_score_report(path: &Path, split: &str, report: &ScoreReport) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        path,
        format!(
            concat!(
                "{{\n  \"schema\":\"cnime-ftrl-evaluation-v1\",\n",
                "  \"split\":\"{}\",\n  \"cases\":{},\n",
                "  \"model\":{{\"top1\":{:.8},\"recall_at_3\":{:.8},\"mrr\":{:.8}}},\n",
                "  \"base\":{{\"top1\":{:.8},\"recall_at_3\":{:.8},\"mrr\":{:.8}}},\n",
                "  \"paired\":{{\"improved\":{},\"regressed\":{},\"unchanged\":{}}},\n",
                "  \"calibration\":{{\"log_loss\":{:.8},\"brier\":{:.8},\"ece_10\":{:.8}}}\n",
                "}}\n"
            ),
            clean_json(split),
            report.cases,
            ratio(report.top1, report.cases),
            ratio(report.recall3, report.cases),
            report.mrr(),
            ratio(report.base_top1, report.cases),
            ratio(report.base_recall3, report.cases),
            report.base_mrr(),
            report.improved_cases,
            report.regressed_cases,
            report
                .cases
                .saturating_sub(report.improved_cases + report.regressed_cases),
            report.log_loss(),
            report.brier(),
            report.expected_calibration_error()
        ),
    )
}

fn named_features(row: &Row, feature_schema: u32) -> Vec<NamedFeature> {
    let mut features = vec![
        NamedFeature {
            name: "bias".to_owned(),
            value: 1.0,
        },
        NamedFeature {
            name: "base_log1p".to_owned(),
            value: row.base_weight.ln_1p(),
        },
        NamedFeature {
            name: "base_rank_reciprocal".to_owned(),
            value: 1.0 / row.base_rank as f32,
        },
        NamedFeature {
            name: "candidate_chars".to_owned(),
            value: row.candidate.chars().count() as f32,
        },
        NamedFeature {
            name: "correction_cost_100".to_owned(),
            value: f32::from(row.correction_cost) / 100.0,
        },
        NamedFeature {
            name: "correction_count".to_owned(),
            value: f32::from(row.correction_count),
        },
        NamedFeature {
            name: "segment_count".to_owned(),
            value: row.segment_count as f32,
        },
        NamedFeature {
            name: format!("candidate={}", row.candidate),
            value: 1.0,
        },
        NamedFeature {
            name: format!("domain={}|candidate={}", row.domain, row.candidate),
            value: 1.0,
        },
        NamedFeature {
            name: format!("pinyin={}|candidate={}", row.pinyin, row.candidate),
            value: 1.0,
        },
        NamedFeature {
            name: format!("input_mode={}|candidate={}", row.input_mode, row.candidate),
            value: 1.0,
        },
        NamedFeature {
            name: format!(
                "correction={}|candidate={}",
                row.correction_kind, row.candidate
            ),
            value: 1.0,
        },
        NamedFeature {
            name: format!("segments={}|candidate={}", row.segment_count, row.candidate),
            value: 1.0,
        },
    ];
    for (index, score) in row.ngram_scores.iter().enumerate() {
        if *score <= 0.0 {
            continue;
        }
        features.push(NamedFeature {
            name: format!("ngram_order_{}", index + 1),
            value: *score,
        });
        features.push(NamedFeature {
            name: format!("ngram_order_{}|candidate={}", index + 1, row.candidate),
            value: *score,
        });
    }
    let context_chars: Vec<char> = row.context.chars().collect();
    features.push(NamedFeature {
        name: format!(
            "context_len_bucket={}|candidate={}",
            context_length_bucket(context_chars.len()),
            row.candidate
        ),
        value: 1.0,
    });
    if context_chars.is_empty() {
        features.push(NamedFeature {
            name: format!("context_empty|candidate={}", row.candidate),
            value: 1.0,
        });
    } else {
        for length in [1_usize, 2, 3, 4, 6, 8] {
            if context_chars.len() < length {
                continue;
            }
            let suffix: String = context_chars[context_chars.len() - length..]
                .iter()
                .collect();
            features.push(NamedFeature {
                name: format!("suffix{length}={suffix}|candidate={}", row.candidate),
                value: 1.0,
            });
        }
    }
    push_character_backoff_features(&mut features, &context_chars, &row.candidate);
    if feature_schema >= FEATURE_SCHEMA_V2 {
        push_context_v2_features(&mut features, row);
    }
    if feature_schema >= FEATURE_SCHEMA_V3 {
        push_head_boundary_features(&mut features, row);
    }
    features
}

fn push_head_boundary_features(features: &mut Vec<NamedFeature>, row: &Row) {
    let Some(first_character) = row.candidate.chars().next() else {
        return;
    };
    let Some(first_pinyin) = row.pinyin.split_ascii_whitespace().next() else {
        return;
    };
    let context = ContextFeaturesV2::extract(&row.context);
    features.push(NamedFeature {
        name: format!("head_candidate={first_character}"),
        value: 1.0,
    });
    features.push(NamedFeature {
        name: format!("head_pinyin={first_pinyin}|candidate={first_character}"),
        value: 1.0,
    });
    for suffix in context.unit_suffixes() {
        features.push(NamedFeature {
            name: format!(
                "head_context_v2_suffix={suffix}|pinyin={first_pinyin}|candidate={first_character}"
            ),
            value: 1.0,
        });
    }
}

fn push_context_v2_features(features: &mut Vec<NamedFeature>, row: &Row) {
    let context = ContextFeaturesV2::extract(&row.context);
    features.push(NamedFeature {
        name: format!("context_v2_schema|candidate={}", row.candidate),
        value: 1.0,
    });
    features.push(NamedFeature {
        name: format!(
            "context_v2_units={}|candidate={}",
            context_length_bucket(context.units().len()),
            row.candidate
        ),
        value: 1.0,
    });
    features.push(NamedFeature {
        name: format!(
            "context_v2_ascii={}|numeric={}|candidate={}",
            context.ascii_runs().min(3),
            context.numeric_runs().min(3),
            row.candidate
        ),
        value: 1.0,
    });
    for suffix in context.unit_suffixes() {
        features.push(NamedFeature {
            name: format!("context_v2_suffix={suffix}|candidate={}", row.candidate),
            value: 1.0,
        });
    }
    let normalized = context.normalized_clause().chars().collect::<Vec<_>>();
    push_character_backoff_features(features, &normalized, &row.candidate);
}

/// Character n-grams provide a boundary-independent backoff shared by token-level
/// training and composition-time scoring. For example, a training row with context
/// `一个` and candidate `词` emits the same `char3=一个词` evidence that is available
/// when a decoder path groups the surface as `下 | 一个词`.
fn push_character_backoff_features(
    features: &mut Vec<NamedFeature>,
    context_chars: &[char],
    candidate: &str,
) {
    let candidate_chars = candidate.chars().collect::<Vec<_>>();
    if candidate_chars.is_empty() {
        return;
    }
    let context_start = context_chars.len().saturating_sub(2);
    let mut combined = context_chars[context_start..].to_vec();
    let boundary = combined.len();
    combined.extend(&candidate_chars);
    for order in [2_usize, 3] {
        if combined.len() < order {
            continue;
        }
        for start in 0..=combined.len() - order {
            if start + order <= boundary {
                continue;
            }
            let value = combined[start..start + order].iter().collect::<String>();
            features.push(NamedFeature {
                name: format!("char{order}={value}"),
                value: 1.0,
            });
        }
    }
}

fn hashed_features(row: &Row, dimension: usize, feature_schema: u32) -> Vec<Feature> {
    let mut merged: BTreeMap<usize, f32> = BTreeMap::new();
    for feature in named_features(row, feature_schema) {
        *merged
            .entry(feature_index(&feature.name, dimension))
            .or_default() += feature.value;
    }
    merged
        .into_iter()
        .map(|(index, value)| Feature { index, value })
        .collect()
}

fn feature_index(name: &str, dimension: usize) -> usize {
    (fnv1a(name.as_bytes()) as usize) % dimension
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn context_length_bucket(length: usize) -> &'static str {
    match length {
        0 => "0",
        1..=4 => "1-4",
        5..=8 => "5-8",
        9..=16 => "9-16",
        17..=32 => "17-32",
        _ => "33+",
    }
}

fn sigmoid(value: f64) -> f64 {
    if value >= 0.0 {
        1.0 / (1.0 + (-value.min(40.0)).exp())
    } else {
        let exp = value.max(-40.0).exp();
        exp / (1.0 + exp)
    }
}

fn validate_config(config: &FtrlConfig) -> io::Result<()> {
    if config.dimension < 256 || config.dimension > MAX_DIMENSION {
        return Err(input_error(format!(
            "dimension must be between 256 and {MAX_DIMENSION}"
        )));
    }
    if config.epochs == 0 || config.epochs > 1_000 {
        return Err(input_error("epochs must be between 1 and 1000"));
    }
    if !config.alpha.is_finite()
        || !config.beta.is_finite()
        || !config.l1.is_finite()
        || !config.l2.is_finite()
        || config.alpha <= 0.0
        || config.beta < 0.0
        || config.l1 < 0.0
        || config.l2 < 0.0
    {
        return Err(input_error("invalid FTRL hyperparameters"));
    }
    Ok(())
}

fn clean_tsv(value: &str) -> String {
    value.replace(['\t', '\r', '\n'], " ")
}

fn clean_json(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn json_counts(values: &BTreeMap<String, usize>) -> String {
    format!(
        "{{{}}}",
        values
            .iter()
            .map(|(key, value)| format!("\"{}\":{value}", clean_json(key)))
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn json_strings(values: &[String]) -> String {
    format!(
        "[{}]",
        values
            .iter()
            .map(|value| format!("\"{}\"", clean_json(value)))
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn ratio(value: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        value as f64 / total as f64
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn input_error(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temporary_file(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "cnime-ftrl-{name}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn row(case: &str, context: &str, target: &str, candidate: &str, rank: usize) -> Row {
        Row {
            case_id: case.into(),
            split: "train".into(),
            domain: "mixed".into(),
            source_group: "fixture".into(),
            context: context.into(),
            pinyin: "xian jin".into(),
            target: target.into(),
            candidate: candidate.into(),
            stable_id: rank as u64,
            base_weight: match candidate {
                "先进" => 300.0,
                "现金" => 200.0,
                _ => 100.0,
            },
            base_rank: rank,
            source_class: "synthetic".into(),
            input_mode: "exact".into(),
            correction_kind: "none".into(),
            correction_cost: 0,
            correction_count: 0,
            segment_count: 1,
            ngram_scores: [0.0; 5],
        }
    }

    #[test]
    fn reads_order_specific_ngram_scores_from_v3_rows() {
        let path = temporary_file("ngram-v3.tsv");
        let rows = [
            "case_id\tsplit\tdomain\tsource_group\tcontext\tpinyin\ttarget\tcandidate\tstable_id\tbase_weight\tbase_rank\tsource_class\tinput_mode\tcorrection_kind\tcorrection_cost\tcorrection_count\tsegment_count\tngram_1\tngram_2\tngram_3\tngram_4\tngram_5",
            "case-a\ttrain\tmixed\tfixture\t系统使用\txian jin\t先进\t先进\t1\t300\t1\tsynthetic\texact\tnone\t0\t0\t1\t0.1\t0.2\t0.3\t0.4\t0.5",
            "case-a\ttrain\tmixed\tfixture\t系统使用\txian jin\t先进\t现金\t2\t200\t2\tsynthetic\texact\tnone\t0\t0\t1\t0.5\t0.4\t0.3\t0.2\t0.1",
        ]
        .join("\n");
        fs::write(&path, rows).unwrap();

        let parsed = read_rows(&path).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].ngram_scores, [0.1, 0.2, 0.3, 0.4, 0.5]);
        assert_eq!(parsed[1].ngram_scores, [0.5, 0.4, 0.3, 0.2, 0.1]);

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn character_backoff_crosses_word_boundaries_without_full_phrase_features() {
        let fixture = row("char-backoff", "一个", "词", "词", 1);
        let names = named_features(&fixture, FEATURE_SCHEMA_V1)
            .into_iter()
            .map(|feature| feature.name)
            .collect::<BTreeSet<_>>();
        assert!(names.contains("char2=个词"));
        assert!(names.contains("char3=一个词"));
        assert!(!names.iter().any(|name| name.contains("下一个词")));
    }

    #[test]
    fn context_v2_features_are_schema_gated_and_normalize_ascii() {
        let fixture = row("context-v2", "默认的Top1，", "有时需要", "有时需要", 1);
        let legacy = named_features(&fixture, FEATURE_SCHEMA_V1)
            .into_iter()
            .map(|feature| feature.name)
            .collect::<BTreeSet<_>>();
        let v2 = named_features(&fixture, FEATURE_SCHEMA_V2)
            .into_iter()
            .map(|feature| feature.name)
            .collect::<BTreeSet<_>>();
        assert!(!legacy.iter().any(|name| name.starts_with("context_v2_")));
        assert!(v2.iter().any(|name| name.contains("<alnum>")));
        assert!(
            !v2.iter()
                .filter(|name| name.starts_with("context_v2_"))
                .any(|name| name.contains("Top1"))
        );
    }

    #[test]
    fn head_boundary_features_share_context_evidence_across_full_candidates() {
        let mut first = row("head-a", "于是", "又发现了新问题", "又发现了新问题", 1);
        let mut second = row("head-b", "于是", "又开始检查", "又开始检查", 1);
        first.pinyin = "you fa xian le xin wen ti".to_owned();
        second.pinyin = "you kai shi jian cha".to_owned();
        first_head_feature_assertions(&first, &second);
    }

    fn first_head_feature_assertions(first: &Row, second: &Row) {
        let legacy = named_features(first, FEATURE_SCHEMA_V2)
            .into_iter()
            .map(|feature| feature.name)
            .collect::<BTreeSet<_>>();
        let first_v3 = named_features(first, FEATURE_SCHEMA_V3)
            .into_iter()
            .map(|feature| feature.name)
            .collect::<BTreeSet<_>>();
        let second_v3 = named_features(second, FEATURE_SCHEMA_V3)
            .into_iter()
            .map(|feature| feature.name)
            .collect::<BTreeSet<_>>();
        let shared = "head_context_v2_suffix=于\u{1f}是|pinyin=you|candidate=又";

        assert!(!legacy.iter().any(|name| name.starts_with("head_")));
        assert!(first_v3.contains(shared));
        assert!(second_v3.contains(shared));
        assert!(
            !first_v3
                .iter()
                .filter(|name| name.starts_with("head_"))
                .any(|name| name.contains("又发现了新问题"))
        );
    }

    #[test]
    fn exact_context_index_is_required_and_matches_only_hashed_phrase_membership() {
        let index = ExactContextIndex::from_phrases(["不是词", "到此"]);
        assert!(index.supports("很多都不是", "词"));
        assert!(index.supports("事情到", "此"));
        assert!(!index.supports("很多都不是", "此"));
        assert!(!index.supports("很多都不是", "词语"));
    }

    #[test]
    fn end_boundary_index_round_trips_aggregate_token_evidence() {
        let source = temporary_file("end-boundary.tokens.txt");
        let output = temporary_file("end-boundary.bin");
        let mut lines = Vec::new();
        for _ in 0..40 {
            lines.push("猫 毛 冒险 面貌".to_owned());
        }
        for _ in 0..40 {
            lines.push("猫 猫咪 毛病 冒充".to_owned());
        }
        fs::write(&source, lines.join("\n")).unwrap();

        assert_eq!(build_end_boundary_index(&source, &output).unwrap(), 4);
        let index = EndBoundaryIndex::read(&output).unwrap();
        assert_eq!(index.len(), 4);
        assert_eq!(
            index.counts('猫'),
            Some(EndBoundaryCounts {
                standalone: 80,
                continuation_start: 40,
            })
        );
        assert!(index.completion_log_odds("猫") > index.completion_log_odds("毛"));
        assert_eq!(index.completion_log_odds("猫咪"), None);
        assert_eq!(index.completion_log_odds("貌"), None);

        fs::remove_file(source).unwrap();
        fs::remove_file(output).unwrap();
    }

    #[test]
    fn trains_ranks_explains_and_round_trips() {
        let mut rows = Vec::new();
        for (case, context, target) in [
            ("a", "系统使用", "先进"),
            ("b", "项目采用", "先进"),
            ("c", "柜台提取", "现金"),
            ("d", "账户保留足够", "现金"),
        ] {
            for (rank, candidate) in ["先进", "现金", "现今"].into_iter().enumerate() {
                rows.push(row(case, context, target, candidate, rank + 1));
            }
        }
        let config = FtrlConfig {
            dimension: 4096,
            epochs: 30,
            l1: 0.0,
            ..FtrlConfig::default()
        };
        let (model, report) = train(&rows, &config).unwrap();
        assert_eq!(report.train_cases, 4);
        let cash = rows
            .iter()
            .find(|row| row.case_id == "c" && row.candidate == "现金")
            .unwrap();
        let advanced = rows
            .iter()
            .find(|row| row.case_id == "c" && row.candidate == "先进")
            .unwrap();
        assert!(model.score(cash) > model.score(advanced));
        assert!(
            model
                .explain(cash)
                .iter()
                .any(|item| item.name.contains("提取"))
        );

        let path = temporary_file("model.bin");
        write_model(&path, &model).unwrap();
        let loaded = read_model(&path).unwrap();
        assert!((loaded.score(cash) - model.score(cash)).abs() < 1e-8);
        fs::remove_file(&path).unwrap();

        // The bitmap layout reads back the identical weights and is rejected when damaged.
        write_compact_model(&path, &loaded).unwrap();
        let compact = read_model(&path).unwrap();
        assert_eq!(compact.dimension, loaded.dimension);
        assert_eq!(compact.feature_schema, loaded.feature_schema);
        assert_eq!(compact.weights, loaded.weights);
        let mut damaged = fs::read(&path).unwrap();
        let last = damaged.len() - 1;
        damaged[last] ^= 1;
        fs::write(&path, damaged).unwrap();
        assert!(read_model(&path).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_source_groups_or_identical_examples_crossing_splits() {
        let mut rows = vec![
            row("train-a", "系统使用", "先进", "先进", 1),
            row("train-a", "系统使用", "先进", "现金", 2),
            row("test-a", "柜台提取", "现金", "先进", 1),
            row("test-a", "柜台提取", "现金", "现金", 2),
        ];
        for row in &mut rows[2..] {
            row.split = "test".into();
        }
        assert!(validate_cases(&rows).is_err());

        for row in &mut rows[2..] {
            row.source_group = "test-fixture".into();
            row.context = "系统使用".into();
            row.target = "先进".into();
        }
        assert!(validate_cases(&rows).is_err());
    }

    #[test]
    fn evaluation_reports_paired_base_delta_and_calibration() {
        let advanced = row("a", "柜台提取", "现金", "先进", 1);
        let cash = row("a", "柜台提取", "现金", "现金", 2);
        let report = score_rows(&[(&advanced, 0.1), (&cash, 0.9)]);

        assert_eq!(report.cases, 1);
        assert_eq!(report.top1, 1);
        assert_eq!(report.base_top1, 0);
        assert_eq!(report.improved_cases, 1);
        assert_eq!(report.regressed_cases, 0);
        assert!(report.log_loss() < 0.2);
        assert!(report.brier() < 0.03);
        assert!(report.expected_calibration_error() <= 0.11);
    }

    #[test]
    fn product_generation_uses_the_frozen_unknown_domain_schema() {
        let mut fixture = row("generation", "账户需要", "现金", "先进", 2);
        fixture.domain = "unknown".to_owned();
        fixture.pinyin = "xianjijn".to_owned();
        fixture.input_mode = "typo".to_owned();
        fixture.correction_kind = "extra-letter".to_owned();
        fixture.correction_cost = 180;
        fixture.correction_count = 1;
        fixture.segment_count = 2;
        let model = Model {
            dimension: 1 << 10,
            feature_schema: FEATURE_SCHEMA_V1,
            weights: vec![(feature_index("bias", 1 << 10) as u32, 1.0)],
        };
        let offline = model.score(&fixture);
        let product = model.score_generation(CandidateGenerationFeatures {
            context: &fixture.context,
            raw_pinyin: &fixture.pinyin,
            candidate: &fixture.candidate,
            base_weight: fixture.base_weight,
            base_rank: fixture.base_rank,
            input_mode: &fixture.input_mode,
            correction_kind: &fixture.correction_kind,
            correction_cost: fixture.correction_cost,
            correction_count: fixture.correction_count,
            segment_count: fixture.segment_count,
        });
        assert_eq!(offline, product);
    }
}
