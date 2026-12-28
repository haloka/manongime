#![forbid(unsafe_code)]

mod neural_language;

pub use neural_language::{
    LARGE_NEURAL_MODEL_BYTES, MAX_NEURAL_CANDIDATE_CHARACTERS, MAX_NEURAL_CANDIDATES,
    MAX_NEURAL_CONTEXT_TOKENS, NeuralClosureScore, NeuralLanguageModel,
    recommended_desktop_threads,
};

use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ort::value::{TensorElementType, ValueType};
use serde::Deserialize;

const MODEL_FILE_BYTES_HARD: u64 = 160 * 1024 * 1024;
static RUNTIME_INITIALIZATION: OnceLock<Result<PathBuf, String>> = OnceLock::new();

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

fn validate_regular_file(path: &Path, maximum: Option<u64>) -> Result<u64, OrtModelError> {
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
    Ok(metadata.len())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, OrtModelError> {
    let bytes = fs::read(path).map_err(|error| OrtModelError::Io(error.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|error| OrtModelError::Json(error.to_string()))
}
