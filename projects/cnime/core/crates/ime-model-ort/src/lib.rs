#![forbid(unsafe_code)]

mod neural_language;
mod phrase_plausibility;
mod pinyin_to_character;
mod structured;

pub use neural_language::{
    MAX_NEURAL_CANDIDATE_CHARACTERS, MAX_NEURAL_CANDIDATES, MAX_NEURAL_CONTEXT_TOKENS,
    NeuralLanguageModel,
};
pub use phrase_plausibility::{
    MAX_PLAUSIBILITY_CANDIDATE_CHARS, MAX_PLAUSIBILITY_CANDIDATES, MAX_PLAUSIBILITY_CONTEXT_CHARS,
    PLAUSIBILITY_STAT_DIM, PhrasePlausibilityItem, PhrasePlausibilityModel,
};
pub use pinyin_to_character::{
    MAX_P2C_CANDIDATES, MAX_P2C_CONTEXT_TOKENS, MAX_P2C_SYLLABLES, PinyinToCharacterLattice,
    PinyinToCharacterModel, PinyinToCharacterScore,
};
pub use structured::StructuredOrtRanker;

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use ime_model_api::{
    CandidateScore, MAX_RANK_CANDIDATE_CHARS, MAX_RANK_CANDIDATES, MAX_RANK_CONTEXT_CHARS,
    MAX_RANK_SYLLABLES, RankRequest, RankResponse,
};
use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::{Tensor, TensorElementType, ValueType};
use serde::Deserialize;

const MODEL_FILE_BYTES_HARD: u64 = 160 * 1024 * 1024;
const EXPECTED_INPUTS: [&str; 8] = [
    "context_ids",
    "context_lengths",
    "pinyin_ids",
    "pinyin_lengths",
    "candidate_ids",
    "candidate_lengths",
    "base_features",
    "candidate_mask",
];
const EXPECTED_OUTPUT: &str = "scores";
static RUNTIME_INITIALIZATION: OnceLock<Result<PathBuf, String>> = OnceLock::new();

#[derive(Clone, Debug)]
pub struct ModelPackagePaths {
    pub runtime: PathBuf,
    pub model: PathBuf,
    pub config: PathBuf,
    pub vocab: PathBuf,
}

#[derive(Clone, Debug)]
pub struct ModelIdentity {
    pub model_id: String,
    pub model_version: String,
}

pub struct OrtRanker {
    session: Session,
    config: ModelConfig,
    vocab: Vocab,
    identity: ModelIdentity,
}

impl fmt::Debug for OrtRanker {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OrtRanker")
            .field("config", &self.config)
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl OrtRanker {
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

        let config: ModelConfig = read_json(&paths.config)?;
        config.validate()?;
        let vocab: Vocab = read_json(&paths.vocab)?;
        vocab.validate(&config)?;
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
        validate_session_schema(&session)?;
        Ok(Self {
            session,
            config,
            vocab,
            identity,
        })
    }

    pub fn rank(&mut self, request: &RankRequest) -> Result<RankResponse, OrtModelError> {
        if request.candidates().len() > self.config.max_candidates
            || request.left_context().chars().count() > self.config.max_context
            || request.syllable_count() > self.config.max_pinyin
            || request
                .candidates()
                .iter()
                .any(|candidate| candidate.text().chars().count() > self.config.max_candidate_chars)
        {
            return Err(OrtModelError::RequestExceedsModelShape);
        }
        let context_values = self.encode_context(request.left_context());
        let pinyin_values = self.encode_pinyin(request.normalized_pinyin());
        let candidate_count = request.candidates().len();
        let candidate_chars = request
            .candidates()
            .iter()
            .map(|candidate| candidate.text().chars().count())
            .max()
            .unwrap_or(1)
            .max(1);
        let mut candidate_ids = vec![0_i64; candidate_count * candidate_chars];
        let mut candidate_lengths = vec![1_i64; candidate_count];
        let mut base_features = vec![0_f32; candidate_count * 2];
        for (index, candidate) in request.candidates().iter().enumerate() {
            let values = candidate
                .text()
                .chars()
                .map(|character| self.vocab.char_id(character))
                .collect::<Vec<_>>();
            candidate_lengths[index] =
                i64::try_from(values.len()).map_err(|_| OrtModelError::RequestExceedsModelShape)?;
            let start = index * candidate_chars;
            candidate_ids[start..start + values.len()].copy_from_slice(&values);
            base_features[index * 2] = candidate.base_score().max(0.0).ln_1p();
            base_features[index * 2 + 1] = 1.0 / f32::from(candidate.base_rank() + 1);
        }

        let context_len = i64::try_from(context_values.len())
            .map_err(|_| OrtModelError::RequestExceedsModelShape)?;
        let pinyin_len = i64::try_from(pinyin_values.len())
            .map_err(|_| OrtModelError::RequestExceedsModelShape)?;
        let started = Instant::now();
        let outputs = self
            .session
            .run(ort::inputs! {
                "context_ids" => Tensor::from_array(([1, context_values.len()], context_values))
                    .map_err(OrtModelError::runtime)?,
                "context_lengths" => Tensor::from_array(([1], vec![context_len]))
                    .map_err(OrtModelError::runtime)?,
                "pinyin_ids" => Tensor::from_array(([1, pinyin_values.len()], pinyin_values))
                    .map_err(OrtModelError::runtime)?,
                "pinyin_lengths" => Tensor::from_array(([1], vec![pinyin_len]))
                    .map_err(OrtModelError::runtime)?,
                "candidate_ids" => Tensor::from_array(
                    ([1, candidate_count, candidate_chars], candidate_ids)
                ).map_err(OrtModelError::runtime)?,
                "candidate_lengths" => Tensor::from_array(
                    ([1, candidate_count], candidate_lengths)
                ).map_err(OrtModelError::runtime)?,
                "base_features" => Tensor::from_array(
                    ([1, candidate_count, 2], base_features)
                ).map_err(OrtModelError::runtime)?,
                "candidate_mask" => Tensor::from_array(
                    ([1, candidate_count], vec![true; candidate_count])
                ).map_err(OrtModelError::runtime)?,
            })
            .map_err(OrtModelError::runtime)?;
        let elapsed = started.elapsed();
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
        let scores = request
            .candidates()
            .iter()
            .zip(values.iter().copied())
            .map(|(candidate, score)| CandidateScore {
                stable_id: candidate.stable_id(),
                score,
            })
            .collect();
        RankResponse::new(
            request.identity(),
            self.identity.model_id.clone(),
            self.identity.model_version.clone(),
            scores,
            u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX),
        )
        .map_err(|error| OrtModelError::InvalidModelOutput(error.to_string()))
    }

    fn encode_context(&self, context: &str) -> Vec<i64> {
        let values = context
            .chars()
            .rev()
            .take(self.config.max_context)
            .collect::<Vec<_>>();
        if values.is_empty() {
            return vec![self.vocab.bos_char()];
        }
        values
            .into_iter()
            .rev()
            .map(|character| self.vocab.char_id(character))
            .collect()
    }

    fn encode_pinyin(&self, pinyin: &str) -> Vec<i64> {
        pinyin
            .split_ascii_whitespace()
            .take(self.config.max_pinyin)
            .map(|syllable| self.vocab.pinyin_id(syllable))
            .collect()
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelConfig {
    schema_version: u32,
    architecture: String,
    char_vocab_size: usize,
    pinyin_vocab_size: usize,
    embedding_dim: usize,
    hidden_dim: usize,
    layers: usize,
    heads: usize,
    dropout: f32,
    max_context: usize,
    max_pinyin: usize,
    max_candidate_chars: usize,
    max_candidates: usize,
}

impl ModelConfig {
    fn validate(&self) -> Result<(), OrtModelError> {
        if self.schema_version != 1
            || !matches!(self.architecture.as_str(), "gru" | "transformer")
            || self.char_vocab_size < 3
            || self.pinyin_vocab_size < 2
            || self.embedding_dim == 0
            || self.hidden_dim == 0
            || self.layers == 0
            || self.heads == 0
            || !self.dropout.is_finite()
            || !(0.0..1.0).contains(&self.dropout)
            || !(1..=MAX_RANK_CONTEXT_CHARS).contains(&self.max_context)
            || !(1..=MAX_RANK_SYLLABLES).contains(&self.max_pinyin)
            || !(1..=MAX_RANK_CANDIDATE_CHARS).contains(&self.max_candidate_chars)
            || !(1..=MAX_RANK_CANDIDATES).contains(&self.max_candidates)
            || (self.architecture == "transformer" && !self.hidden_dim.is_multiple_of(self.heads))
        {
            return Err(OrtModelError::InvalidConfig);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Vocab {
    schema_version: u32,
    chars: BTreeMap<String, i64>,
    pinyin: BTreeMap<String, i64>,
}

impl Vocab {
    fn validate(&self, config: &ModelConfig) -> Result<(), OrtModelError> {
        self.validate_sizes(config.char_vocab_size, config.pinyin_vocab_size)
    }

    fn validate_sizes(
        &self,
        char_vocab_size: usize,
        pinyin_vocab_size: usize,
    ) -> Result<(), OrtModelError> {
        if self.schema_version != 1
            || self.chars.get("<pad>") != Some(&0)
            || !self.chars.contains_key("<unk>")
            || !self.chars.contains_key("<bos>")
            || self.pinyin.get("<pad>") != Some(&0)
            || !self.pinyin.contains_key("<unk>")
            || !self.pinyin.contains_key("<bos>")
            || !ids_are_dense(&self.chars, char_vocab_size)
            || !ids_are_dense(&self.pinyin, pinyin_vocab_size)
        {
            return Err(OrtModelError::InvalidVocab);
        }
        Ok(())
    }

    fn char_id(&self, character: char) -> i64 {
        self.chars
            .get(&character.to_string())
            .copied()
            .unwrap_or_else(|| self.chars["<unk>"])
    }

    fn pinyin_id(&self, syllable: &str) -> i64 {
        self.pinyin
            .get(syllable)
            .copied()
            .unwrap_or_else(|| self.pinyin["<unk>"])
    }

    fn bos_char(&self) -> i64 {
        self.chars["<bos>"]
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OrtModelError {
    MissingFile(PathBuf),
    NotAFile(PathBuf),
    EmptyFile(PathBuf),
    FileTooLarge {
        path: PathBuf,
        bytes: u64,
    },
    Io(String),
    Json(String),
    Runtime(String),
    RuntimeAlreadyInitialized,
    RuntimePathMismatch {
        configured: PathBuf,
        requested: PathBuf,
    },
    ThreadCount(usize),
    InvalidConfig,
    InvalidVocab,
    InvalidIdentity,
    InvalidSessionSchema,
    RequestExceedsModelShape,
    MissingScoresOutput,
    OutputShape {
        shape: Vec<i64>,
        values: usize,
        expected: usize,
    },
    InvalidModelOutput(String),
}

impl OrtModelError {
    fn runtime(error: impl Display) -> Self {
        Self::Runtime(error.to_string())
    }
}

impl Display for OrtModelError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl Error for OrtModelError {}

fn initialize_runtime(path: &Path) -> Result<(), OrtModelError> {
    let requested = fs::canonicalize(path).map_err(|error| OrtModelError::Io(error.to_string()))?;
    let configured = RUNTIME_INITIALIZATION.get_or_init(|| {
        // Microsoft's Windows builds of ONNX Runtime (the NuGet DLL we ship)
        // carry ETW telemetry, and `ort` turns it on unless told otherwise.
        // The IME is offline by design, so switch it off before any session.
        let builder = ort::init_from(&requested)
            .map_err(|error| error.to_string())?
            .with_telemetry(false);
        if !builder.commit() {
            return Err("ONNX Runtime environment was already initialized".to_owned());
        }
        Ok(requested.clone())
    });
    match configured {
        Ok(configured) if configured == &requested => Ok(()),
        Ok(configured) => Err(OrtModelError::RuntimePathMismatch {
            configured: configured.clone(),
            requested,
        }),
        Err(error) if error.contains("already initialized") => {
            Err(OrtModelError::RuntimeAlreadyInitialized)
        }
        Err(error) => Err(OrtModelError::Runtime(error.clone())),
    }
}

fn validate_session_schema(session: &Session) -> Result<(), OrtModelError> {
    let expected_inputs = [
        ("context_ids", TensorElementType::Int64, 2, &[][..]),
        ("context_lengths", TensorElementType::Int64, 1, &[][..]),
        ("pinyin_ids", TensorElementType::Int64, 2, &[][..]),
        ("pinyin_lengths", TensorElementType::Int64, 1, &[][..]),
        ("candidate_ids", TensorElementType::Int64, 3, &[][..]),
        ("candidate_lengths", TensorElementType::Int64, 2, &[][..]),
        (
            "base_features",
            TensorElementType::Float32,
            3,
            &[(2, 2)][..],
        ),
        ("candidate_mask", TensorElementType::Bool, 2, &[][..]),
    ];
    let input_schema_valid = session.inputs().len() == EXPECTED_INPUTS.len()
        && session.inputs().iter().zip(expected_inputs).all(
            |(input, (name, element_type, rank, fixed_dimensions))| {
                input.name() == name
                    && tensor_schema_matches(input.dtype(), element_type, rank, fixed_dimensions)
            },
        );
    let output_schema_valid = session.outputs().len() == 1
        && session.outputs()[0].name() == EXPECTED_OUTPUT
        && tensor_schema_matches(
            session.outputs()[0].dtype(),
            TensorElementType::Float32,
            2,
            &[],
        );
    if !input_schema_valid || !output_schema_valid {
        return Err(OrtModelError::InvalidSessionSchema);
    }
    Ok(())
}

fn tensor_schema_matches(
    value_type: &ValueType,
    element_type: TensorElementType,
    rank: usize,
    fixed_dimensions: &[(usize, i64)],
) -> bool {
    let Some(shape) = value_type.tensor_shape() else {
        return false;
    };
    value_type.tensor_type() == Some(element_type)
        && shape.len() == rank
        && shape
            .iter()
            .all(|dimension| *dimension == -1 || *dimension > 0)
        && fixed_dimensions
            .iter()
            .all(|(index, expected)| shape.get(*index) == Some(expected))
}

fn validate_regular_file(path: &Path, maximum: Option<u64>) -> Result<(), OrtModelError> {
    let metadata = fs::metadata(path).map_err(|_| OrtModelError::MissingFile(path.to_owned()))?;
    if !metadata.is_file() {
        return Err(OrtModelError::NotAFile(path.to_owned()));
    }
    if metadata.len() == 0 {
        return Err(OrtModelError::EmptyFile(path.to_owned()));
    }
    if maximum.is_some_and(|maximum| metadata.len() > maximum) {
        return Err(OrtModelError::FileTooLarge {
            path: path.to_owned(),
            bytes: metadata.len(),
        });
    }
    Ok(())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, OrtModelError> {
    let bytes = fs::read(path).map_err(|error| OrtModelError::Io(error.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|error| OrtModelError::Json(error.to_string()))
}

fn ids_are_dense(values: &BTreeMap<String, i64>, expected: usize) -> bool {
    if values.len() != expected {
        return false;
    }
    let ids = values.values().copied().collect::<BTreeSet<_>>();
    ids.len() == expected
        && ids.first() == Some(&0)
        && ids.last() == i64::try_from(expected.saturating_sub(1)).ok().as_ref()
}

fn validate_identity(identity: &ModelIdentity) -> Result<(), OrtModelError> {
    let label = |value: &str, maximum: usize, slash: bool| {
        !value.is_empty()
            && value.len() <= maximum
            && value.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'.' | b'_' | b'-')
                    || (slash && byte == b'/')
            })
    };
    if !label(&identity.model_id, 64, true) || !label(&identity.model_version, 32, false) {
        return Err(OrtModelError::InvalidIdentity);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_thread_counts_before_loading_any_asset() {
        let paths = ModelPackagePaths {
            runtime: "missing-runtime".into(),
            model: "missing-model".into(),
            config: "missing-config".into(),
            vocab: "missing-vocab".into(),
        };
        assert_eq!(
            OrtRanker::load(
                &paths,
                ModelIdentity {
                    model_id: "cnime/test".into(),
                    model_version: "0.1.0".into(),
                },
                3
            )
            .expect_err("thread count is bounded"),
            OrtModelError::ThreadCount(3)
        );
    }

    #[test]
    fn dense_vocab_validation_rejects_holes_and_size_mismatch() {
        assert!(ids_are_dense(
            &BTreeMap::from([
                ("<pad>".to_owned(), 0),
                ("<unk>".to_owned(), 1),
                ("<bos>".to_owned(), 2),
            ]),
            3
        ));
        assert!(!ids_are_dense(
            &BTreeMap::from([("<pad>".to_owned(), 0), ("<unk>".to_owned(), 2)]),
            2
        ));
    }
}
