use std::time::Instant;

use ime_model_api::{
    CandidateScore, MAX_STRUCTURED_CANDIDATE_CHARS, MAX_STRUCTURED_CANDIDATES,
    MAX_STRUCTURED_CONTEXT_CHARS, STRUCTURED_PATH_FEATURE_DIM, StructuredRankRequest,
    StructuredRankResponse,
};
use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::{Tensor, TensorElementType};
use serde::Deserialize;

use super::{
    MODEL_FILE_BYTES_HARD, ModelIdentity, ModelPackagePaths, OrtModelError, Vocab,
    initialize_runtime, read_json, tensor_schema_matches, validate_identity, validate_regular_file,
};

const FEATURE_SCHEMA: &str = "structured-listwise-v2";
const RAW_PINYIN_VOCAB_SIZE: usize = 28;
const EXPECTED_INPUTS: [&str; 12] = [
    "context_ids",
    "context_lengths",
    "raw_pinyin_ids",
    "raw_pinyin_lengths",
    "candidate_ids",
    "candidate_lengths",
    "candidate_pinyin_ids",
    "candidate_pinyin_lengths",
    "word_boundary_after",
    "correction_ids",
    "path_features",
    "candidate_mask",
];
const EXPECTED_OUTPUT: &str = "scores";

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StructuredModelConfig {
    schema_version: u32,
    feature_schema: String,
    architecture: String,
    char_vocab_size: usize,
    pinyin_vocab_size: usize,
    raw_pinyin_vocab_size: usize,
    embedding_dim: usize,
    hidden_dim: usize,
    layers: usize,
    heads: usize,
    dropout: f32,
    max_context: usize,
    max_raw_pinyin: usize,
    max_candidate_chars: usize,
    max_candidate_syllables: usize,
    max_candidates: usize,
    path_feature_dim: usize,
    #[serde(default)]
    selective_gate_threshold: f32,
}

impl StructuredModelConfig {
    fn validate(&self) -> Result<(), OrtModelError> {
        if self.schema_version != 2
            || self.feature_schema != FEATURE_SCHEMA
            || !matches!(
                self.architecture.as_str(),
                "transformer" | "transformer-residual-v3"
            )
            || self.char_vocab_size < 3
            || self.pinyin_vocab_size < 3
            || self.raw_pinyin_vocab_size != RAW_PINYIN_VOCAB_SIZE
            || self.embedding_dim == 0
            || self.hidden_dim == 0
            || self.layers == 0
            || self.heads == 0
            || !self.hidden_dim.is_multiple_of(self.heads)
            || !self.dropout.is_finite()
            || !(0.0..1.0).contains(&self.dropout)
            || !(1..=MAX_STRUCTURED_CONTEXT_CHARS).contains(&self.max_context)
            || !(1..=64).contains(&self.max_raw_pinyin)
            || !(1..=MAX_STRUCTURED_CANDIDATE_CHARS).contains(&self.max_candidate_chars)
            || !(1..=16).contains(&self.max_candidate_syllables)
            || !(2..=MAX_STRUCTURED_CANDIDATES).contains(&self.max_candidates)
            || self.path_feature_dim != STRUCTURED_PATH_FEATURE_DIM
            || !self.selective_gate_threshold.is_finite()
            || !(0.0..=10.0).contains(&self.selective_gate_threshold)
        {
            return Err(OrtModelError::InvalidConfig);
        }
        Ok(())
    }
}

pub struct StructuredOrtRanker {
    session: Session,
    config: StructuredModelConfig,
    vocab: Vocab,
    identity: ModelIdentity,
}

impl std::fmt::Debug for StructuredOrtRanker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StructuredOrtRanker")
            .field("config", &self.config)
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl StructuredOrtRanker {
    pub fn load(
        paths: &ModelPackagePaths,
        identity: ModelIdentity,
        threads: usize,
    ) -> Result<Self, OrtModelError> {
        if !(1..=2).contains(&threads) {
            return Err(OrtModelError::ThreadCount(threads));
        }
        validate_regular_file(&paths.runtime, None)?;
        validate_regular_file(&paths.model, Some(MODEL_FILE_BYTES_HARD))?;
        validate_regular_file(&paths.config, None)?;
        validate_regular_file(&paths.vocab, None)?;
        initialize_runtime(&paths.runtime)?;
        let config: StructuredModelConfig = read_json(&paths.config)?;
        config.validate()?;
        let vocab: Vocab = read_json(&paths.vocab)?;
        vocab.validate_sizes(config.char_vocab_size, config.pinyin_vocab_size)?;
        validate_identity(&identity)?;
        let session = Session::builder()
            .map_err(OrtModelError::runtime)?
            .with_intra_threads(threads)
            .map_err(OrtModelError::runtime)?
            .with_inter_threads(1)
            .map_err(OrtModelError::runtime)?
            .with_parallel_execution(false)
            .map_err(OrtModelError::runtime)?
            .with_intra_op_spinning(false)
            .map_err(OrtModelError::runtime)?
            .with_inter_op_spinning(false)
            .map_err(OrtModelError::runtime)?
            .with_optimization_level(GraphOptimizationLevel::All)
            .map_err(OrtModelError::runtime)?
            .commit_from_file(&paths.model)
            .map_err(OrtModelError::runtime)?;
        validate_structured_session_schema(&session)?;
        Ok(Self {
            session,
            config,
            vocab,
            identity,
        })
    }

    pub fn rank(
        &mut self,
        request: &StructuredRankRequest,
    ) -> Result<StructuredRankResponse, OrtModelError> {
        if request.left_context().chars().count() > self.config.max_context
            || request.raw_pinyin().len() > self.config.max_raw_pinyin
            || request.candidates().len() > self.config.max_candidates
            || request.candidates().iter().any(|candidate| {
                candidate.text().chars().count() > self.config.max_candidate_chars
                    || candidate.total_syllables() > self.config.max_candidate_syllables
            })
        {
            return Err(OrtModelError::RequestExceedsModelShape);
        }
        let context = encode_context(&self.vocab, request.left_context(), self.config.max_context);
        let raw_pinyin = request
            .raw_pinyin()
            .bytes()
            .map(|byte| i64::from(byte - b'a' + 1))
            .collect::<Vec<_>>();
        let candidate_count = request.candidates().len();
        let candidate_chars = request
            .candidates()
            .iter()
            .map(|candidate| candidate.text().chars().count())
            .max()
            .unwrap_or(1);
        let candidate_syllables = request
            .candidates()
            .iter()
            .map(|candidate| candidate.total_syllables())
            .max()
            .unwrap_or(1);
        let mut candidate_ids = vec![0_i64; candidate_count * candidate_chars];
        let mut candidate_lengths = vec![1_i64; candidate_count];
        let mut candidate_pinyin_ids = vec![0_i64; candidate_count * candidate_syllables];
        let mut candidate_pinyin_lengths = vec![1_i64; candidate_count];
        let mut word_boundary_after = vec![false; candidate_count * candidate_syllables];
        let mut correction_ids = vec![0_i64; candidate_count];
        let mut path_features = vec![0_f32; candidate_count * STRUCTURED_PATH_FEATURE_DIM];
        for (index, candidate) in request.candidates().iter().enumerate() {
            let chars = candidate
                .text()
                .chars()
                .map(|character| self.vocab.char_id(character))
                .collect::<Vec<_>>();
            candidate_lengths[index] =
                i64::try_from(chars.len()).map_err(|_| OrtModelError::RequestExceedsModelShape)?;
            let char_start = index * candidate_chars;
            candidate_ids[char_start..char_start + chars.len()].copy_from_slice(&chars);

            let syllables = candidate
                .normalized_pinyin()
                .split_ascii_whitespace()
                .map(|syllable| self.vocab.pinyin_id(syllable))
                .collect::<Vec<_>>();
            candidate_pinyin_lengths[index] = i64::try_from(syllables.len())
                .map_err(|_| OrtModelError::RequestExceedsModelShape)?;
            let syllable_start = index * candidate_syllables;
            candidate_pinyin_ids[syllable_start..syllable_start + syllables.len()]
                .copy_from_slice(&syllables);
            word_boundary_after[syllable_start..syllable_start + syllables.len()]
                .copy_from_slice(candidate.word_boundary_after());
            correction_ids[index] = i64::from(candidate.correction_kind() as u8);
            let features = structured_features(request, candidate);
            let feature_start = index * STRUCTURED_PATH_FEATURE_DIM;
            path_features[feature_start..feature_start + STRUCTURED_PATH_FEATURE_DIM]
                .copy_from_slice(&features);
        }
        let context_len =
            i64::try_from(context.len()).map_err(|_| OrtModelError::RequestExceedsModelShape)?;
        let raw_pinyin_len =
            i64::try_from(raw_pinyin.len()).map_err(|_| OrtModelError::RequestExceedsModelShape)?;
        let started = Instant::now();
        let outputs = self
            .session
            .run(ort::inputs! {
                "context_ids" => Tensor::from_array(([1, context.len()], context)).map_err(OrtModelError::runtime)?,
                "context_lengths" => Tensor::from_array(([1], vec![context_len])).map_err(OrtModelError::runtime)?,
                "raw_pinyin_ids" => Tensor::from_array(([1, raw_pinyin.len()], raw_pinyin)).map_err(OrtModelError::runtime)?,
                "raw_pinyin_lengths" => Tensor::from_array(([1], vec![raw_pinyin_len])).map_err(OrtModelError::runtime)?,
                "candidate_ids" => Tensor::from_array(([1, candidate_count, candidate_chars], candidate_ids)).map_err(OrtModelError::runtime)?,
                "candidate_lengths" => Tensor::from_array(([1, candidate_count], candidate_lengths)).map_err(OrtModelError::runtime)?,
                "candidate_pinyin_ids" => Tensor::from_array(([1, candidate_count, candidate_syllables], candidate_pinyin_ids)).map_err(OrtModelError::runtime)?,
                "candidate_pinyin_lengths" => Tensor::from_array(([1, candidate_count], candidate_pinyin_lengths)).map_err(OrtModelError::runtime)?,
                "word_boundary_after" => Tensor::from_array(([1, candidate_count, candidate_syllables], word_boundary_after)).map_err(OrtModelError::runtime)?,
                "correction_ids" => Tensor::from_array(([1, candidate_count], correction_ids)).map_err(OrtModelError::runtime)?,
                "path_features" => Tensor::from_array(([1, candidate_count, STRUCTURED_PATH_FEATURE_DIM], path_features)).map_err(OrtModelError::runtime)?,
                "candidate_mask" => Tensor::from_array(([1, candidate_count], vec![true; candidate_count])).map_err(OrtModelError::runtime)?,
            })
            .map_err(OrtModelError::runtime)?;
        let output = outputs
            .get(EXPECTED_OUTPUT)
            .ok_or(OrtModelError::MissingScoresOutput)?;
        let (shape, values) = output
            .try_extract_tensor::<f32>()
            .map_err(OrtModelError::runtime)?;
        if shape.as_ref() != [1_i64, candidate_count as i64] || values.len() != candidate_count {
            return Err(OrtModelError::OutputShape {
                shape: shape.to_vec(),
                values: values.len(),
                expected: candidate_count,
            });
        }
        let mut calibrated_scores = values.to_vec();
        let baseline = request
            .candidates()
            .iter()
            .position(|candidate| candidate.generation_rank() == 1)
            .unwrap_or(0);
        apply_selective_gate(
            &mut calibrated_scores,
            baseline,
            self.config.selective_gate_threshold,
        );
        let scores = request
            .candidates()
            .iter()
            .zip(calibrated_scores)
            .map(|(candidate, score)| CandidateScore {
                stable_id: candidate.stable_id(),
                score,
            })
            .collect();
        StructuredRankResponse::new(
            request.request_id(),
            self.identity.model_id.clone(),
            self.identity.model_version.clone(),
            scores,
            u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
        )
        .map_err(|error| OrtModelError::InvalidModelOutput(error.to_string()))
    }
}

fn apply_selective_gate(scores: &mut [f32], baseline: usize, threshold: f32) {
    if threshold <= 0.0 || scores.is_empty() || baseline >= scores.len() {
        return;
    }
    let Some((winner, winner_score)) = scores
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, score)| score.is_finite())
        .max_by(|left, right| left.1.total_cmp(&right.1))
    else {
        return;
    };
    if winner != baseline
        && scores[baseline].is_finite()
        && winner_score - scores[baseline] < threshold
    {
        scores[baseline] = winner_score + 1.0e-5;
    }
}

fn encode_context(vocab: &Vocab, context: &str, maximum: usize) -> Vec<i64> {
    let values = context.chars().rev().take(maximum).collect::<Vec<_>>();
    if values.is_empty() {
        return vec![vocab.bos_char()];
    }
    values
        .into_iter()
        .rev()
        .map(|character| vocab.char_id(character))
        .collect()
}

fn structured_features(
    request: &StructuredRankRequest,
    candidate: &ime_model_api::StructuredRankCandidate,
) -> [f32; STRUCTURED_PATH_FEATURE_DIM] {
    let signed_log_score = candidate.base_score().signum() * candidate.base_score().abs().ln_1p();
    [
        signed_log_score,
        1.0 / candidate.generation_rank() as f32,
        candidate.consumed_input_bytes() as f32 / request.input_bytes() as f32,
        candidate.lexical_covered_syllables() as f32 / candidate.total_syllables() as f32,
        candidate.term_count() as f32 / 16.0,
        candidate.text().chars().count() as f32 / MAX_STRUCTURED_CANDIDATE_CHARS as f32,
        f32::from(candidate.correction_cost()) / 8.0,
        f32::from(candidate.correction_count()) / 2.0,
        candidate
            .decoder_rank()
            .map_or(0.0, |rank| 1.0 / rank as f32),
        candidate
            .product_rank()
            .map_or(0.0, |rank| 1.0 / rank as f32),
    ]
}

fn validate_structured_session_schema(session: &Session) -> Result<(), OrtModelError> {
    let expected = [
        ("context_ids", TensorElementType::Int64, 2, &[][..]),
        ("context_lengths", TensorElementType::Int64, 1, &[][..]),
        ("raw_pinyin_ids", TensorElementType::Int64, 2, &[][..]),
        ("raw_pinyin_lengths", TensorElementType::Int64, 1, &[][..]),
        ("candidate_ids", TensorElementType::Int64, 3, &[][..]),
        ("candidate_lengths", TensorElementType::Int64, 2, &[][..]),
        ("candidate_pinyin_ids", TensorElementType::Int64, 3, &[][..]),
        (
            "candidate_pinyin_lengths",
            TensorElementType::Int64,
            2,
            &[][..],
        ),
        ("word_boundary_after", TensorElementType::Bool, 3, &[][..]),
        ("correction_ids", TensorElementType::Int64, 2, &[][..]),
        (
            "path_features",
            TensorElementType::Float32,
            3,
            &[(2, STRUCTURED_PATH_FEATURE_DIM as i64)][..],
        ),
        ("candidate_mask", TensorElementType::Bool, 2, &[][..]),
    ];
    let inputs_valid = session.inputs().len() == EXPECTED_INPUTS.len()
        && session.inputs().iter().zip(expected).all(
            |(input, (name, element_type, rank, fixed_dimensions))| {
                input.name() == name
                    && tensor_schema_matches(input.dtype(), element_type, rank, fixed_dimensions)
            },
        );
    let output_valid = session.outputs().len() == 1
        && session.outputs()[0].name() == EXPECTED_OUTPUT
        && tensor_schema_matches(
            session.outputs()[0].dtype(),
            TensorElementType::Float32,
            2,
            &[],
        );
    if !inputs_valid || !output_valid {
        return Err(OrtModelError::InvalidSessionSchema);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_config_requires_the_locked_feature_contract() {
        let valid = StructuredModelConfig {
            schema_version: 2,
            feature_schema: FEATURE_SCHEMA.to_owned(),
            architecture: "transformer".to_owned(),
            char_vocab_size: 3,
            pinyin_vocab_size: 3,
            raw_pinyin_vocab_size: RAW_PINYIN_VOCAB_SIZE,
            embedding_dim: 64,
            hidden_dim: 128,
            layers: 2,
            heads: 4,
            dropout: 0.1,
            max_context: 512,
            max_raw_pinyin: 64,
            max_candidate_chars: 64,
            max_candidate_syllables: 16,
            max_candidates: 64,
            path_feature_dim: STRUCTURED_PATH_FEATURE_DIM,
            selective_gate_threshold: 0.0,
        };
        assert!(valid.validate().is_ok());
        let mut residual = valid.clone();
        residual.architecture = "transformer-residual-v3".to_owned();
        assert!(residual.validate().is_ok());
        let mut invalid_architecture = valid.clone();
        invalid_architecture.architecture = "unversioned-experiment".to_owned();
        assert_eq!(
            invalid_architecture.validate(),
            Err(OrtModelError::InvalidConfig)
        );
        let mut invalid = valid;
        invalid.path_feature_dim -= 1;
        assert_eq!(invalid.validate(), Err(OrtModelError::InvalidConfig));
    }

    #[test]
    fn structured_config_keeps_v2_files_backward_compatible() {
        let value = serde_json::json!({
            "schema_version": 2,
            "feature_schema": FEATURE_SCHEMA,
            "architecture": "transformer",
            "char_vocab_size": 3,
            "pinyin_vocab_size": 3,
            "raw_pinyin_vocab_size": RAW_PINYIN_VOCAB_SIZE,
            "embedding_dim": 64,
            "hidden_dim": 128,
            "layers": 2,
            "heads": 4,
            "dropout": 0.1,
            "max_context": 512,
            "max_raw_pinyin": 64,
            "max_candidate_chars": 64,
            "max_candidate_syllables": 16,
            "max_candidates": 64,
            "path_feature_dim": STRUCTURED_PATH_FEATURE_DIM
        });
        let config: StructuredModelConfig =
            serde_json::from_value(value).expect("legacy v2 config");
        assert_eq!(config.selective_gate_threshold, 0.0);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn selective_gate_only_overrides_the_model_when_margin_is_weak() {
        let mut weak = vec![0.0, 0.5];
        apply_selective_gate(&mut weak, 0, 0.75);
        assert!(weak[0] > weak[1]);
        let mut strong = vec![0.0, 1.0];
        apply_selective_gate(&mut strong, 0, 0.75);
        assert!(strong[1] > strong[0]);
    }
}
