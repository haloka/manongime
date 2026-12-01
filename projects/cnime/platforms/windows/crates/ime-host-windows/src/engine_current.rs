use std::collections::BTreeMap;
use std::error::Error;
use std::fs::File;
use std::path::{Component, Path, PathBuf};

use ime_ipc_protocol::PROTOCOL_MINOR;
use ime_model_ort::ModelPackagePaths;
use memmap2::MmapOptions;
use serde::Deserialize;
use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_SHA256_ALGORITHM,
    BCryptCloseAlgorithmProvider, BCryptHash, BCryptOpenAlgorithmProvider,
};

const SCHEMA: &str = "cnime-engine-current-v1";
const PRODUCT_ID: &str = "CNIME-M0.1-ENGINEERING";
const REQUIRED_ENGLISH_TOKENS: &str = "model-runtime/cnime-english-tokens.tsv";
const REQUIRED_ENGLISH_ASSOCIATIONS: &str = "model-runtime/cnime-english-token-associations.tsv";
const REQUIRED_ASCII_ADJACENCY: &str = "model-runtime/cnime-ascii-adjacency.tsv";
const REQUIRED_WORLD_NAMES: &str = "model-runtime/cnime-world-names.bin";
const REQUIRED_HOST_PRIMARY: &str = "model-runtime/MaNongImeHost.exe";
const REQUIRED_HOST_ALIAS: &str = "model-runtime/ime-host-windows.exe";
const REQUIRED_FILES: [&str; 7] = [
    "candidate-skin.json",
    "system.lexicon",
    "model-runtime/onnxruntime.dll",
    REQUIRED_ENGLISH_TOKENS,
    REQUIRED_ENGLISH_ASSOCIATIONS,
    REQUIRED_ASCII_ADJACENCY,
    REQUIRED_WORLD_NAMES,
];
const LEGACY_MODEL_FILES: [&str; 4] = [
    "model-runtime/model/ranker.int8.onnx",
    "model-runtime/model/config.json",
    "model-runtime/model/vocab.json",
    "model-runtime/model-package-manifest.json",
];
const OPTIONAL_CORRECTION_RANKER: &str = "correction-ranker.ftrl";
const OPTIONAL_COMPOSITION_RANKER: &str = "composition-ranker.ftrl";
const OPTIONAL_EXACT_CONTEXT_RANKER: &str = "exact-context-ranker.ftrl";
const OPTIONAL_EXACT_CONTEXT_INDEX: &str = "exact-context-index.bin";
const OPTIONAL_END_BOUNDARY_INDEX: &str = "end-boundary-index.bin";
const OPTIONAL_ABBREVIATION_LEXICON: &str = "abbreviation.lexicon";
const OPTIONAL_QUANTITY_SYNTAX: &str = "model-runtime/quantity-syntax.json";
const OPTIONAL_PRIMARY_LANGUAGE: &str = "model-runtime/primary-language.bin";
const OPTIONAL_LATTICE_LM: &str = "model-runtime/lattice-lm.bin";
/// The neural character model refines the primary-language decision, so it needs that model too.
const PRIMARY_NEURAL_FILES: [&str; 2] = [
    "model-runtime/primary-neural.onnx",
    "model-runtime/primary-neural-vocab.json",
];
/// Distilled multi-word phrase plausibility judge (docs/164); shares `primary-neural-vocab.json`.
const OPTIONAL_PHRASE_PLAUSIBILITY: &str = "model-runtime/phrase-plausibility.onnx";
/// The conditional pinyin-to-character model feeds the primary-language decision ranker (docs/112).
const PRIMARY_P2C_FILES: [&str; 2] = [
    "model-runtime/primary-p2c.onnx",
    "model-runtime/primary-p2c-vocab.json",
];
/// The optional right-to-left pinyin-to-character model (docs/113); only with both files above.
const OPTIONAL_PRIMARY_P2C_REVERSE: &str = "model-runtime/primary-p2c-r2l.onnx";
const NEXTWORD_FILES: [&str; 4] = [
    "nextword/phrase-index.cpi",
    "nextword/shortlist-int8.bin",
    "nextword/fusion-calibration.json",
    "nextword/runtime-manifest.json",
];
const OPTIONAL_NEXTWORD_TOKENIZER: &str = "nextword/tokenizer-vocab.tsv";
const STRUCTURED_SHADOW_FILES: [&str; 3] = [
    "model-runtime/structured/ranker.int8.onnx",
    "model-runtime/structured/config.json",
    "model-runtime/structured/vocab.json",
];
const MODEL_PACKAGE_SCHEMA: &str = "cnime-m0-5-model-payload-v1";
const PRODUCT_RANKER_DISTRIBUTION_STATUS: &str = "product-approved";
const PRODUCT_RANKER_QUALITY_CLAIM: &str = "product-quality-approved";

#[derive(Debug)]
pub(crate) struct ResolvedEngineGeneration {
    pub(crate) generation_id: String,
    pub(crate) generation_id_bytes: [u8; 32],
    pub(crate) lexicon: PathBuf,
    pub(crate) lexicon_sha256: String,
    pub(crate) english_tokens: PathBuf,
    pub(crate) english_associations: PathBuf,
    pub(crate) ascii_adjacency: PathBuf,
    pub(crate) world_names: PathBuf,
    pub(crate) abbreviation_lexicon: Option<PathBuf>,
    pub(crate) quantity_syntax: Option<PathBuf>,
    pub(crate) primary_language: Option<PathBuf>,
    pub(crate) lattice_lm: Option<PathBuf>,
    pub(crate) primary_neural: Option<ResolvedNeuralLanguage>,
    pub(crate) phrase_plausibility: Option<PathBuf>,
    pub(crate) primary_p2c: Option<ResolvedNeuralLanguage>,
    /// The right-to-left pinyin-to-character model next to `primary_p2c`.
    pub(crate) primary_p2c_reverse: Option<PathBuf>,
    pub(crate) onnx_runtime: PathBuf,
    pub(crate) model_paths: Option<ModelPackagePaths>,
    pub(crate) product_ranker_enabled: bool,
    pub(crate) correction_ranker: Option<PathBuf>,
    pub(crate) composition_ranker: Option<PathBuf>,
    pub(crate) exact_context_ranker: Option<PathBuf>,
    pub(crate) exact_context_index: Option<PathBuf>,
    pub(crate) end_boundary_index: Option<PathBuf>,
}

#[derive(Debug)]
pub(crate) struct ResolvedNeuralLanguage {
    pub(crate) model: PathBuf,
    pub(crate) vocabulary: PathBuf,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct EngineCurrentManifest {
    schema: String,
    schema_version: u32,
    product_id: String,
    generation_id: String,
    previous_generation_id: Option<String>,
    activated_utc: String,
    compatibility: Compatibility,
    version_directory: String,
    install_set_manifest: FileIdentity,
    model_payload_id: String,
    files: BTreeMap<String, FileIdentity>,
    signature: String,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Compatibility {
    windows_arch: String,
    bridge_protocol_major: u16,
    bridge_protocol_minor: u16,
    minimum_bridge_protocol_minor: u16,
    lexicon_schema: u32,
    decoder_schema: u32,
    rank_schema: u32,
    skin_schema: u32,
    #[serde(default)]
    nextword_schema: u32,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct FileIdentity {
    path: String,
    bytes: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct ModelPackageManifest {
    schema: String,
    payload_id: String,
    distribution_status: String,
    model: ModelPackageModel,
}

#[derive(Deserialize)]
struct ModelPackageModel {
    quality_claim: String,
    #[serde(default)]
    product_ranking_enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NextwordRuntimeManifest {
    schema: String,
    schema_version: u32,
    status: String,
    retrieval_schema: u32,
    ranker_feature_schema: u32,
    ranker_feature_count: usize,
    maximum_selected_pool: usize,
    #[serde(default)]
    tokenizer_schema: u32,
    assets: NextwordAssets,
    confirmation: NextwordConfirmation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NextwordAssets {
    phrase_index: AssetIdentity,
    ranker: AssetIdentity,
    calibration: AssetIdentity,
    #[serde(default)]
    tokenizer: Option<AssetIdentity>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssetIdentity {
    bytes: u64,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NextwordConfirmation {
    schema: String,
    sha256: String,
    passed: bool,
}

pub(crate) fn load(path: &Path) -> Result<ResolvedEngineGeneration, Box<dyn Error>> {
    let manifest_path = path.canonicalize()?;
    let root = manifest_path
        .parent()
        .ok_or("engine-current manifest has no parent directory")?
        .canonicalize()?;
    let manifest: EngineCurrentManifest = serde_json::from_slice(&std::fs::read(&manifest_path)?)?;
    validate_policy(&manifest)?;

    let version_directory = resolve_below(&root, &manifest.version_directory)?;
    let expected_version = version_directory.canonicalize()?;
    if expected_version.parent().and_then(Path::file_name) != Some("versions".as_ref()) {
        return Err("engine generation is not an immediate child of versions".into());
    }

    validate_file(&root, &manifest.install_set_manifest)?;
    let has_host_primary = manifest.files.contains_key(REQUIRED_HOST_PRIMARY);
    let has_host_alias = manifest.files.contains_key(REQUIRED_HOST_ALIAS);
    if !has_host_primary && !has_host_alias {
        return Err("required host executable is missing".into());
    }
    let legacy_model_count = LEGACY_MODEL_FILES
        .iter()
        .filter(|path| manifest.files.contains_key(**path))
        .count();
    if legacy_model_count != 0 && legacy_model_count != LEGACY_MODEL_FILES.len() {
        return Err("engine-current legacy model package is incomplete".into());
    }
    let has_correction = manifest.files.contains_key(OPTIONAL_CORRECTION_RANKER);
    let has_composition = manifest.files.contains_key(OPTIONAL_COMPOSITION_RANKER);
    let has_exact_context = manifest.files.contains_key(OPTIONAL_EXACT_CONTEXT_RANKER);
    let has_exact_context_index = manifest.files.contains_key(OPTIONAL_EXACT_CONTEXT_INDEX);
    let has_end_boundary_index = manifest.files.contains_key(OPTIONAL_END_BOUNDARY_INDEX);
    let has_abbreviation_lexicon = manifest.files.contains_key(OPTIONAL_ABBREVIATION_LEXICON);
    let has_quantity_syntax = manifest.files.contains_key(OPTIONAL_QUANTITY_SYNTAX);
    let has_primary_language = manifest.files.contains_key(OPTIONAL_PRIMARY_LANGUAGE);
    let has_lattice_lm = manifest.files.contains_key(OPTIONAL_LATTICE_LM);
    if has_exact_context != has_exact_context_index {
        return Err("engine-current exact-context runtime is incomplete".into());
    }
    let nextword_count = NEXTWORD_FILES
        .iter()
        .filter(|path| manifest.files.contains_key(**path))
        .count();
    let has_nextword = nextword_count == NEXTWORD_FILES.len();
    let has_nextword_tokenizer = manifest.files.contains_key(OPTIONAL_NEXTWORD_TOKENIZER);
    if nextword_count != 0 && !has_nextword {
        return Err("engine-current nextword runtime is incomplete".into());
    }
    if has_nextword_tokenizer && !has_nextword {
        return Err("engine-current nextword tokenizer has no runtime".into());
    }
    if has_nextword != (manifest.compatibility.nextword_schema == 1) {
        return Err("engine-current nextword compatibility does not match its files".into());
    }
    let structured_shadow_count = STRUCTURED_SHADOW_FILES
        .iter()
        .filter(|path| manifest.files.contains_key(**path))
        .count();
    if structured_shadow_count != 0 && structured_shadow_count != STRUCTURED_SHADOW_FILES.len() {
        return Err("engine-current structured shadow runtime is incomplete".into());
    }
    let primary_neural_count = PRIMARY_NEURAL_FILES
        .iter()
        .filter(|path| manifest.files.contains_key(**path))
        .count();
    if primary_neural_count != 0
        && (primary_neural_count != PRIMARY_NEURAL_FILES.len()
            || !(has_primary_language || has_lattice_lm))
    {
        return Err("engine-current neural language runtime is incomplete".into());
    }
    let has_phrase_plausibility = manifest.files.contains_key(OPTIONAL_PHRASE_PLAUSIBILITY);
    if has_phrase_plausibility && primary_neural_count != PRIMARY_NEURAL_FILES.len() {
        return Err("engine-current phrase plausibility runtime has no vocabulary".into());
    }
    let primary_p2c_count = PRIMARY_P2C_FILES
        .iter()
        .filter(|path| manifest.files.contains_key(**path))
        .count();
    let has_p2c_reverse = manifest.files.contains_key(OPTIONAL_PRIMARY_P2C_REVERSE);
    if (primary_p2c_count != 0 || has_p2c_reverse)
        && (primary_p2c_count != PRIMARY_P2C_FILES.len()
            || !(has_primary_language || has_lattice_lm))
    {
        return Err("engine-current pinyin-to-character runtime is incomplete".into());
    }
    if manifest.files.len()
        != REQUIRED_FILES.len()
            + usize::from(has_host_primary)
            + usize::from(has_host_alias)
            + legacy_model_count
            + usize::from(has_correction)
            + usize::from(has_composition)
            + usize::from(has_exact_context)
            + usize::from(has_exact_context_index)
            + usize::from(has_end_boundary_index)
            + usize::from(has_abbreviation_lexicon)
            + usize::from(has_quantity_syntax)
            + usize::from(has_primary_language)
            + usize::from(has_lattice_lm)
            + primary_neural_count
            + usize::from(has_phrase_plausibility)
            + primary_p2c_count
            + usize::from(has_p2c_reverse)
            + nextword_count
            + usize::from(has_nextword_tokenizer)
            + structured_shadow_count
        || REQUIRED_FILES
            .iter()
            .any(|required| !manifest.files.contains_key(*required))
        || manifest.files.keys().any(|path| {
            !REQUIRED_FILES.contains(&path.as_str())
                && path != REQUIRED_HOST_PRIMARY
                && path != REQUIRED_HOST_ALIAS
                && !LEGACY_MODEL_FILES.contains(&path.as_str())
                && path != OPTIONAL_CORRECTION_RANKER
                && path != OPTIONAL_COMPOSITION_RANKER
                && path != OPTIONAL_EXACT_CONTEXT_RANKER
                && path != OPTIONAL_EXACT_CONTEXT_INDEX
                && path != OPTIONAL_END_BOUNDARY_INDEX
                && path != OPTIONAL_ABBREVIATION_LEXICON
                && path != OPTIONAL_QUANTITY_SYNTAX
                && path != OPTIONAL_PRIMARY_LANGUAGE
                && path != OPTIONAL_LATTICE_LM
                && !PRIMARY_NEURAL_FILES.contains(&path.as_str())
                && path != OPTIONAL_PHRASE_PLAUSIBILITY
                && !PRIMARY_P2C_FILES.contains(&path.as_str())
                && path != OPTIONAL_PRIMARY_P2C_REVERSE
                && path != OPTIONAL_NEXTWORD_TOKENIZER
                && !NEXTWORD_FILES.contains(&path.as_str())
                && !STRUCTURED_SHADOW_FILES.contains(&path.as_str())
        })
    {
        return Err("engine-current manifest has the wrong file set".into());
    }

    let mut resolved = BTreeMap::new();
    for required in REQUIRED_FILES
        .into_iter()
        .chain([REQUIRED_HOST_PRIMARY, REQUIRED_HOST_ALIAS])
    {
        let Some(identity) = manifest.files.get(required) else {
            if required == REQUIRED_HOST_PRIMARY || required == REQUIRED_HOST_ALIAS {
                continue;
            }
            return Err("required engine file is missing".into());
        };
        let actual = validate_file(&root, identity)?;
        if actual.parent().is_none() || !actual.starts_with(&expected_version) {
            return Err(
                format!("engine file is outside the selected generation: {required}").into(),
            );
        }
        resolved.insert(required, actual);
    }
    for relative in LEGACY_MODEL_FILES {
        if let Some(identity) = manifest.files.get(relative) {
            let actual = validate_file(&root, identity)?;
            if actual.parent().is_none() || !actual.starts_with(&expected_version) {
                return Err(format!(
                    "legacy model file is outside the selected generation: {relative}"
                )
                .into());
            }
            resolved.insert(relative, actual);
        }
    }
    for relative in STRUCTURED_SHADOW_FILES {
        if let Some(identity) = manifest.files.get(relative) {
            let actual = validate_file(&root, identity)?;
            if actual.parent().is_none() || !actual.starts_with(&expected_version) {
                return Err(format!(
                    "structured shadow file is outside the selected generation: {relative}"
                )
                .into());
            }
            resolved.insert(relative, actual);
        }
    }
    if let Some(identity) = manifest.files.get(OPTIONAL_CORRECTION_RANKER) {
        let actual = validate_file(&root, identity)?;
        if actual.parent().is_none() || !actual.starts_with(&expected_version) {
            return Err("correction ranker is outside the selected generation".into());
        }
        resolved.insert(OPTIONAL_CORRECTION_RANKER, actual);
    }
    if let Some(identity) = manifest.files.get(OPTIONAL_COMPOSITION_RANKER) {
        let actual = validate_file(&root, identity)?;
        if actual.parent().is_none() || !actual.starts_with(&expected_version) {
            return Err("composition ranker is outside the selected generation".into());
        }
        resolved.insert(OPTIONAL_COMPOSITION_RANKER, actual);
    }
    if let Some(identity) = manifest.files.get(OPTIONAL_EXACT_CONTEXT_RANKER) {
        let actual = validate_file(&root, identity)?;
        if actual.parent().is_none() || !actual.starts_with(&expected_version) {
            return Err("exact-context ranker is outside the selected generation".into());
        }
        resolved.insert(OPTIONAL_EXACT_CONTEXT_RANKER, actual);
    }
    if let Some(identity) = manifest.files.get(OPTIONAL_EXACT_CONTEXT_INDEX) {
        let actual = validate_file(&root, identity)?;
        if actual.parent().is_none() || !actual.starts_with(&expected_version) {
            return Err("exact-context index is outside the selected generation".into());
        }
        resolved.insert(OPTIONAL_EXACT_CONTEXT_INDEX, actual);
    }
    if let Some(identity) = manifest.files.get(OPTIONAL_END_BOUNDARY_INDEX) {
        let actual = validate_file(&root, identity)?;
        if actual.parent().is_none() || !actual.starts_with(&expected_version) {
            return Err("end-boundary index is outside the selected generation".into());
        }
        resolved.insert(OPTIONAL_END_BOUNDARY_INDEX, actual);
    }
    if let Some(identity) = manifest.files.get(OPTIONAL_ABBREVIATION_LEXICON) {
        let actual = validate_file(&root, identity)?;
        if actual.parent().is_none() || !actual.starts_with(&expected_version) {
            return Err("abbreviation lexicon is outside the selected generation".into());
        }
        resolved.insert(OPTIONAL_ABBREVIATION_LEXICON, actual);
    }
    if let Some(identity) = manifest.files.get(OPTIONAL_QUANTITY_SYNTAX) {
        let actual = validate_file(&root, identity)?;
        if !actual.starts_with(&expected_version) {
            return Err("quantity syntax is outside the selected generation".into());
        }
        resolved.insert(OPTIONAL_QUANTITY_SYNTAX, actual);
    }
    if let Some(identity) = manifest.files.get(OPTIONAL_PRIMARY_LANGUAGE) {
        let actual = validate_file(&root, identity)?;
        if !actual.starts_with(&expected_version) {
            return Err("primary language model is outside the selected generation".into());
        }
        resolved.insert(OPTIONAL_PRIMARY_LANGUAGE, actual);
    }
    if let Some(identity) = manifest.files.get(OPTIONAL_LATTICE_LM) {
        let actual = validate_file(&root, identity)?;
        if !actual.starts_with(&expected_version) {
            return Err("lattice language model is outside the selected generation".into());
        }
        resolved.insert(OPTIONAL_LATTICE_LM, actual);
    }
    for relative in PRIMARY_NEURAL_FILES {
        if let Some(identity) = manifest.files.get(relative) {
            let actual = validate_file(&root, identity)?;
            if !actual.starts_with(&expected_version) {
                return Err(format!(
                    "neural language file is outside the selected generation: {relative}"
                )
                .into());
            }
            resolved.insert(relative, actual);
        }
    }
    if let Some(identity) = manifest.files.get(OPTIONAL_PHRASE_PLAUSIBILITY) {
        let actual = validate_file(&root, identity)?;
        if !actual.starts_with(&expected_version) {
            return Err("phrase plausibility model is outside the selected generation".into());
        }
        resolved.insert(OPTIONAL_PHRASE_PLAUSIBILITY, actual);
    }
    for relative in PRIMARY_P2C_FILES
        .into_iter()
        .chain([OPTIONAL_PRIMARY_P2C_REVERSE])
    {
        if let Some(identity) = manifest.files.get(relative) {
            let actual = validate_file(&root, identity)?;
            if !actual.starts_with(&expected_version) {
                return Err(format!(
                    "pinyin-to-character file is outside the selected generation: {relative}"
                )
                .into());
            }
            resolved.insert(relative, actual);
        }
    }
    let primary_p2c = if primary_p2c_count == PRIMARY_P2C_FILES.len() {
        Some(ResolvedNeuralLanguage {
            model: resolved
                .remove(PRIMARY_P2C_FILES[0])
                .ok_or("validated pinyin-to-character model is missing")?,
            vocabulary: resolved
                .remove(PRIMARY_P2C_FILES[1])
                .ok_or("validated pinyin-to-character vocabulary is missing")?,
        })
    } else {
        None
    };
    let primary_neural = if primary_neural_count == PRIMARY_NEURAL_FILES.len() {
        Some(ResolvedNeuralLanguage {
            model: resolved
                .remove(PRIMARY_NEURAL_FILES[0])
                .ok_or("validated neural language model is missing")?,
            vocabulary: resolved
                .remove(PRIMARY_NEURAL_FILES[1])
                .ok_or("validated neural language vocabulary is missing")?,
        })
    } else {
        None
    };
    if has_nextword {
        for relative in NEXTWORD_FILES {
            let identity = manifest
                .files
                .get(relative)
                .ok_or("nextword runtime file is missing")?;
            let actual = validate_file(&root, identity)?;
            if !actual.starts_with(&expected_version) {
                return Err(format!(
                    "nextword file is outside the selected generation: {relative}"
                )
                .into());
            }
            resolved.insert(relative, actual);
        }
        if let Some(identity) = manifest.files.get(OPTIONAL_NEXTWORD_TOKENIZER) {
            let actual = validate_file(&root, identity)?;
            if !actual.starts_with(&expected_version) {
                return Err("nextword tokenizer is outside the selected generation".into());
            }
            resolved.insert(OPTIONAL_NEXTWORD_TOKENIZER, actual);
        }
    }

    // Legacy nextword and structured-shadow files are validated if listed in older manifests,
    // but are retired and no longer loaded at runtime.
    if has_nextword {
        let runtime_manifest_path = resolved
            .get("nextword/runtime-manifest.json")
            .ok_or("validated nextword manifest is missing")?;
        let runtime_manifest: NextwordRuntimeManifest =
            serde_json::from_slice(&std::fs::read(runtime_manifest_path)?)?;
        validate_nextword_manifest(&manifest, &runtime_manifest)?;
    }

    let generation_id_bytes = decode_generation_id(&manifest.generation_id)?;
    let runtime = resolved
        .remove("model-runtime/onnxruntime.dll")
        .ok_or("validated runtime path is missing")?;
    let (product_ranker_enabled, model_paths) =
        if let Some(model_manifest_path) = resolved.get("model-runtime/model-package-manifest.json") {
            let model_manifest: ModelPackageManifest =
                serde_json::from_slice(&std::fs::read(model_manifest_path)?)?;
            let enabled = validate_model_ranker_policy(&manifest, &model_manifest)?;
            let paths = ModelPackagePaths {
                runtime: runtime.clone(),
                model: resolved
                    .remove("model-runtime/model/ranker.int8.onnx")
                    .ok_or("validated model path is missing")?,
                config: resolved
                    .remove("model-runtime/model/config.json")
                    .ok_or("validated config path is missing")?,
                vocab: resolved
                    .remove("model-runtime/model/vocab.json")
                    .ok_or("validated vocabulary path is missing")?,
            };
            (enabled, Some(paths))
        } else {
            (false, None)
        };
    Ok(ResolvedEngineGeneration {
        generation_id: manifest.generation_id,
        generation_id_bytes,
        lexicon: resolved
            .remove("system.lexicon")
            .ok_or("validated lexicon path is missing")?,
        lexicon_sha256: manifest
            .files
            .get("system.lexicon")
            .ok_or("validated lexicon identity is missing")?
            .sha256
            .clone(),
        english_tokens: resolved
            .remove(REQUIRED_ENGLISH_TOKENS)
            .ok_or("validated English tokens path is missing")?,
        english_associations: resolved
            .remove(REQUIRED_ENGLISH_ASSOCIATIONS)
            .ok_or("validated English associations path is missing")?,
        ascii_adjacency: resolved
            .remove(REQUIRED_ASCII_ADJACENCY)
            .ok_or("validated ASCII adjacency path is missing")?,
        world_names: resolved
            .remove(REQUIRED_WORLD_NAMES)
            .ok_or("validated world names path is missing")?,
        abbreviation_lexicon: resolved.remove(OPTIONAL_ABBREVIATION_LEXICON),
        quantity_syntax: resolved.remove(OPTIONAL_QUANTITY_SYNTAX),
        primary_language: resolved.remove(OPTIONAL_PRIMARY_LANGUAGE),
        lattice_lm: resolved.remove(OPTIONAL_LATTICE_LM),
        primary_neural,
        phrase_plausibility: resolved.remove(OPTIONAL_PHRASE_PLAUSIBILITY),
        primary_p2c,
        primary_p2c_reverse: resolved.remove(OPTIONAL_PRIMARY_P2C_REVERSE),
        onnx_runtime: runtime,
        model_paths,
        product_ranker_enabled,
        correction_ranker: resolved.remove(OPTIONAL_CORRECTION_RANKER),
        composition_ranker: resolved.remove(OPTIONAL_COMPOSITION_RANKER),
        exact_context_ranker: resolved.remove(OPTIONAL_EXACT_CONTEXT_RANKER),
        exact_context_index: resolved.remove(OPTIONAL_EXACT_CONTEXT_INDEX),
        end_boundary_index: resolved.remove(OPTIONAL_END_BOUNDARY_INDEX),
    })
}

fn validate_model_ranker_policy(
    engine: &EngineCurrentManifest,
    model: &ModelPackageManifest,
) -> Result<bool, Box<dyn Error>> {
    if model.schema != MODEL_PACKAGE_SCHEMA || model.payload_id != engine.model_payload_id {
        return Err("engine-current model package identity is incompatible".into());
    }
    if !model.model.product_ranking_enabled {
        return Ok(false);
    }
    if model.distribution_status != PRODUCT_RANKER_DISTRIBUTION_STATUS
        || model.model.quality_claim != PRODUCT_RANKER_QUALITY_CLAIM
    {
        return Err(
            "engine-current model requested product ranking without product approval".into(),
        );
    }
    Ok(true)
}

fn validate_nextword_manifest(
    engine: &EngineCurrentManifest,
    runtime: &NextwordRuntimeManifest,
) -> Result<(), Box<dyn Error>> {
    let mut expected = vec![
        ("nextword/phrase-index.cpi", &runtime.assets.phrase_index),
        ("nextword/shortlist-int8.bin", &runtime.assets.ranker),
        (
            "nextword/fusion-calibration.json",
            &runtime.assets.calibration,
        ),
    ];
    let tokenizer_locked = engine.files.contains_key(OPTIONAL_NEXTWORD_TOKENIZER);
    if tokenizer_locked != runtime.assets.tokenizer.is_some()
        || (tokenizer_locked && runtime.tokenizer_schema != 1)
        || (!tokenizer_locked && runtime.tokenizer_schema != 0)
    {
        return Err("nextword tokenizer manifest policy is incompatible".into());
    }
    if let Some(tokenizer) = runtime.assets.tokenizer.as_ref() {
        expected.push((OPTIONAL_NEXTWORD_TOKENIZER, tokenizer));
    }
    if runtime.schema != "cnime-nextword-product-runtime-v1"
        || runtime.schema_version != 1
        || runtime.status != "promoted-r10-r11-r14-confirmed"
        || runtime.retrieval_schema != 1
        || runtime.ranker_feature_schema != 1
        || runtime.ranker_feature_count != 8192
        || runtime.maximum_selected_pool != 640
        || runtime.confirmation.schema != "cnime-nextword-r14-confirmation-v1"
        || !runtime.confirmation.passed
        || !is_sha256(&runtime.confirmation.sha256)
        || engine.compatibility.nextword_schema != 1
    {
        return Err("nextword runtime manifest policy is incompatible".into());
    }
    for (path, actual) in expected {
        let locked = engine
            .files
            .get(path)
            .ok_or("nextword engine identity is missing")?;
        if actual.bytes != locked.bytes
            || !actual.sha256.eq_ignore_ascii_case(&locked.sha256)
            || !is_sha256(&actual.sha256)
        {
            return Err(format!("nextword runtime identity mismatch: {path}").into());
        }
    }
    Ok(())
}

fn validate_policy(manifest: &EngineCurrentManifest) -> Result<(), Box<dyn Error>> {
    if manifest.schema != SCHEMA
        || manifest.schema_version != 1
        || manifest.product_id != PRODUCT_ID
        || !is_generation_id(&manifest.generation_id)
        || manifest
            .previous_generation_id
            .as_deref()
            .is_some_and(|value| !is_generation_id(value) || value == manifest.generation_id)
        || manifest.activated_utc.is_empty()
        || manifest.compatibility.windows_arch != "x86_64"
        || manifest.compatibility.bridge_protocol_major != 1
        || !(1..=PROTOCOL_MINOR).contains(&manifest.compatibility.bridge_protocol_minor)
        || manifest.compatibility.minimum_bridge_protocol_minor != 0
        || manifest.compatibility.lexicon_schema != 2
        || manifest.compatibility.decoder_schema != 1
        || manifest.compatibility.rank_schema != 1
        || manifest.compatibility.skin_schema != 2
        || manifest.compatibility.nextword_schema > 1
        || !is_generation_id(&manifest.model_payload_id)
        || manifest.signature != "not_verified_engineering"
    {
        return Err("engine-current manifest policy is incompatible".into());
    }
    Ok(())
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_generation_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
}

fn decode_generation_id(value: &str) -> Result<[u8; 32], Box<dyn Error>> {
    if !is_generation_id(value) {
        return Err("invalid engine generation ID".into());
    }
    let mut decoded = [0_u8; 32];
    for (index, output) in decoded.iter_mut().enumerate() {
        let start = index * 2;
        *output = u8::from_str_radix(&value[start..start + 2], 16)?;
    }
    Ok(decoded)
}

fn resolve_below(root: &Path, relative: &str) -> Result<PathBuf, Box<dyn Error>> {
    let relative_path = Path::new(relative);
    if relative.is_empty()
        || relative.contains('\\')
        || relative_path.is_absolute()
        || relative_path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(format!("unsafe engine-current relative path: {relative}").into());
    }
    let resolved = root.join(relative_path).canonicalize()?;
    if !resolved.starts_with(root) {
        return Err(format!("engine-current path escapes its root: {relative}").into());
    }
    Ok(resolved)
}

fn validate_file(root: &Path, identity: &FileIdentity) -> Result<PathBuf, Box<dyn Error>> {
    if identity.sha256.len() != 64
        || !identity
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
    {
        return Err(format!("invalid SHA-256 identity for {}", identity.path).into());
    }
    let path = resolve_below(root, &identity.path)?;
    let metadata = path.metadata()?;
    if !metadata.is_file() || metadata.len() != identity.bytes {
        return Err(format!("engine file length mismatch: {}", identity.path).into());
    }
    let actual = sha256(&path)?;
    if actual != identity.sha256 {
        return Err(format!("engine file hash mismatch: {}", identity.path).into());
    }
    Ok(path)
}

fn sha256(path: &Path) -> Result<String, Box<dyn Error>> {
    let file = File::open(path)?;
    // SAFETY: the file is opened read-only and the mapping does not outlive it in this function.
    let mapped = unsafe { MmapOptions::new().map(&file)? };
    if mapped.len() > u32::MAX as usize {
        return Err("engine file exceeds the BCrypt one-shot input limit".into());
    }

    let mut algorithm = BCRYPT_ALG_HANDLE::default();
    // SAFETY: the output handle is writable and both algorithm identifiers are static.
    let open_status = unsafe {
        BCryptOpenAlgorithmProvider(
            &mut algorithm,
            BCRYPT_SHA256_ALGORITHM,
            None,
            BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
        )
    };
    if open_status.0 < 0 {
        return Err(format!("BCryptOpenAlgorithmProvider failed: {open_status:?}").into());
    }
    let mut digest = [0_u8; 32];
    // SAFETY: algorithm is a live SHA-256 provider and both slices are valid for the call.
    let hash_status = unsafe { BCryptHash(algorithm, None, &mapped, &mut digest) };
    // SAFETY: algorithm was opened successfully above and is closed exactly once.
    let close_status = unsafe { BCryptCloseAlgorithmProvider(algorithm, 0) };
    if hash_status.0 < 0 {
        return Err(format!("BCryptHash failed: {hash_status:?}").into());
    }
    if close_status.0 < 0 {
        return Err(format!("BCryptCloseAlgorithmProvider failed: {close_status:?}").into());
    }
    Ok(digest.iter().map(|byte| format!("{byte:02X}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine_manifest(model_payload_id: &str) -> EngineCurrentManifest {
        EngineCurrentManifest {
            schema: SCHEMA.to_owned(),
            schema_version: 1,
            product_id: PRODUCT_ID.to_owned(),
            generation_id: "A".repeat(64),
            previous_generation_id: None,
            activated_utc: "2026-08-06T00:00:00Z".to_owned(),
            compatibility: Compatibility {
                windows_arch: "x86_64".to_owned(),
                bridge_protocol_major: 1,
                bridge_protocol_minor: PROTOCOL_MINOR,
                minimum_bridge_protocol_minor: 0,
                lexicon_schema: 2,
                decoder_schema: 1,
                rank_schema: 1,
                skin_schema: 2,
                nextword_schema: 0,
            },
            version_directory: "versions/test".to_owned(),
            install_set_manifest: FileIdentity {
                path: "versions/test/install-set-manifest.json".to_owned(),
                bytes: 1,
                sha256: "B".repeat(64),
            },
            model_payload_id: model_payload_id.to_owned(),
            files: BTreeMap::new(),
            signature: "not_verified_engineering".to_owned(),
        }
    }

    fn model_manifest(
        payload_id: &str,
        distribution_status: &str,
        quality_claim: &str,
        product_ranking_enabled: bool,
    ) -> ModelPackageManifest {
        ModelPackageManifest {
            schema: MODEL_PACKAGE_SCHEMA.to_owned(),
            payload_id: payload_id.to_owned(),
            distribution_status: distribution_status.to_owned(),
            model: ModelPackageModel {
                quality_claim: quality_claim.to_owned(),
                product_ranking_enabled,
            },
        }
    }

    #[test]
    fn optional_quantity_asset_is_bound_to_hash_and_selected_generation() {
        let temp = std::env::temp_dir();
        let root = temp.join(format!(
            "cnime-quantity-engine-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let generation = "A".repeat(64);
        let version_relative = format!("versions/{generation}");
        let version = root.join(&version_relative);
        std::fs::create_dir_all(&version).unwrap();
        let mut engine = engine_manifest(&"C".repeat(64));
        engine.version_directory = version_relative.clone();
        let put = |relative: &str, bytes: &[u8]| {
            let path = version.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            FileIdentity {
                path: format!("{version_relative}/{relative}"),
                bytes: bytes.len() as u64,
                sha256: sha256(&path).unwrap(),
            }
        };
        engine.install_set_manifest = put("install-set-manifest.json", b"{}");
        for name in REQUIRED_FILES
            .into_iter()
            .chain([REQUIRED_HOST_PRIMARY])
        {
            engine.files.insert(name.to_owned(), put(name, b"fixture"));
        }
        let manifest_path = root.join("engine-current.json");
        let save = |engine: &EngineCurrentManifest| {
            std::fs::write(&manifest_path, serde_json::to_vec(engine).unwrap()).unwrap()
        };
        save(&engine);
        let initial = load(&manifest_path).unwrap();
        assert!(initial.quantity_syntax.is_none());
        assert_eq!(
            initial.english_tokens,
            version.join(REQUIRED_ENGLISH_TOKENS).canonicalize().unwrap()
        );
        assert_eq!(
            initial.english_associations,
            version
                .join(REQUIRED_ENGLISH_ASSOCIATIONS)
                .canonicalize()
                .unwrap()
        );
        assert_eq!(
            initial.ascii_adjacency,
            version
                .join(REQUIRED_ASCII_ADJACENCY)
                .canonicalize()
                .unwrap()
        );
        assert_eq!(
            initial.world_names,
            version.join(REQUIRED_WORLD_NAMES).canonicalize().unwrap()
        );
        for required_asset in [
            REQUIRED_ENGLISH_TOKENS,
            REQUIRED_ENGLISH_ASSOCIATIONS,
            REQUIRED_ASCII_ADJACENCY,
            REQUIRED_WORLD_NAMES,
        ] {
            let saved = engine.files.remove(required_asset).unwrap();
            save(&engine);
            assert!(
                load(&manifest_path).is_err(),
                "missing required asset {required_asset} must fail"
            );
            engine.files.insert(required_asset.to_owned(), saved);
        }
        save(&engine);
        engine.files.insert(
            OPTIONAL_QUANTITY_SYNTAX.to_owned(),
            put(OPTIONAL_QUANTITY_SYNTAX, b"quantity"),
        );
        save(&engine);
        assert_eq!(
            load(&manifest_path).unwrap().quantity_syntax.unwrap(),
            version
                .join(OPTIONAL_QUANTITY_SYNTAX)
                .canonicalize()
                .unwrap()
        );
        std::fs::write(version.join(OPTIONAL_QUANTITY_SYNTAX), b"tampered").unwrap();
        assert!(
            load(&manifest_path)
                .unwrap_err()
                .to_string()
                .contains("hash mismatch")
        );
        std::fs::write(version.join(OPTIONAL_QUANTITY_SYNTAX), b"quantity").unwrap();
        engine.files.insert(
            OPTIONAL_PRIMARY_LANGUAGE.to_owned(),
            put(OPTIONAL_PRIMARY_LANGUAGE, b"language"),
        );
        save(&engine);
        assert_eq!(
            load(&manifest_path).unwrap().primary_language.unwrap(),
            version
                .join(OPTIONAL_PRIMARY_LANGUAGE)
                .canonicalize()
                .unwrap()
        );
        std::fs::write(version.join(OPTIONAL_PRIMARY_LANGUAGE), b"tampered").unwrap();
        assert!(
            load(&manifest_path)
                .unwrap_err()
                .to_string()
                .contains("hash mismatch")
        );
        std::fs::write(version.join(OPTIONAL_PRIMARY_LANGUAGE), b"language").unwrap();
        // The neural model needs both of its files and the character model it refines.
        engine.files.insert(
            PRIMARY_NEURAL_FILES[0].to_owned(),
            put(PRIMARY_NEURAL_FILES[0], b"neural"),
        );
        save(&engine);
        assert!(
            load(&manifest_path)
                .unwrap_err()
                .to_string()
                .contains("neural language runtime is incomplete")
        );
        engine.files.insert(
            PRIMARY_NEURAL_FILES[1].to_owned(),
            put(PRIMARY_NEURAL_FILES[1], b"vocabulary"),
        );
        save(&engine);
        let neural = load(&manifest_path).unwrap().primary_neural.unwrap();
        assert_eq!(
            neural.model,
            version
                .join(PRIMARY_NEURAL_FILES[0])
                .canonicalize()
                .unwrap()
        );
        assert_eq!(
            neural.vocabulary,
            version
                .join(PRIMARY_NEURAL_FILES[1])
                .canonicalize()
                .unwrap()
        );
        std::fs::write(version.join(PRIMARY_NEURAL_FILES[0]), b"neuron").unwrap();
        assert!(
            load(&manifest_path)
                .unwrap_err()
                .to_string()
                .contains("hash mismatch")
        );
        std::fs::write(version.join(PRIMARY_NEURAL_FILES[0]), b"neural").unwrap();
        let language = engine.files.remove(OPTIONAL_PRIMARY_LANGUAGE).unwrap();
        save(&engine);
        assert!(
            load(&manifest_path)
                .unwrap_err()
                .to_string()
                .contains("neural language runtime is incomplete")
        );
        engine
            .files
            .insert(OPTIONAL_PRIMARY_LANGUAGE.to_owned(), language);
        // The pinyin-to-character model also needs both files.
        engine.files.insert(
            PRIMARY_P2C_FILES[0].to_owned(),
            put(PRIMARY_P2C_FILES[0], b"p2c"),
        );
        save(&engine);
        assert!(
            load(&manifest_path)
                .unwrap_err()
                .to_string()
                .contains("pinyin-to-character runtime is incomplete")
        );
        engine.files.insert(
            PRIMARY_P2C_FILES[1].to_owned(),
            put(PRIMARY_P2C_FILES[1], b"p2c vocabulary"),
        );
        save(&engine);
        let loaded = load(&manifest_path).unwrap();
        let p2c = loaded.primary_p2c.unwrap();
        assert_eq!(
            p2c.model,
            version.join(PRIMARY_P2C_FILES[0]).canonicalize().unwrap()
        );
        assert!(loaded.primary_p2c_reverse.is_none());
        // The right-to-left model is validated like the others and only comes with both files.
        engine.files.insert(
            OPTIONAL_PRIMARY_P2C_REVERSE.to_owned(),
            put(OPTIONAL_PRIMARY_P2C_REVERSE, b"p2c r2l"),
        );
        save(&engine);
        assert_eq!(
            load(&manifest_path).unwrap().primary_p2c_reverse.unwrap(),
            version
                .join(OPTIONAL_PRIMARY_P2C_REVERSE)
                .canonicalize()
                .unwrap()
        );
        let vocabulary = engine.files.remove(PRIMARY_P2C_FILES[1]).unwrap();
        save(&engine);
        assert!(
            load(&manifest_path)
                .unwrap_err()
                .to_string()
                .contains("pinyin-to-character runtime is incomplete")
        );
        engine
            .files
            .insert(PRIMARY_P2C_FILES[1].to_owned(), vocabulary);
        engine.files.remove(OPTIONAL_PRIMARY_P2C_REVERSE);
        engine.files.remove(PRIMARY_P2C_FILES[0]);
        engine.files.remove(PRIMARY_P2C_FILES[1]);
        save(&engine);
        let other = root.join("versions").join("B".repeat(64));
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("quantity.json"), b"quantity").unwrap();
        engine.files.get_mut(OPTIONAL_QUANTITY_SYNTAX).unwrap().path =
            format!("versions/{}/quantity.json", "B".repeat(64));
        save(&engine);
        assert!(
            load(&manifest_path)
                .unwrap_err()
                .to_string()
                .contains("outside the selected generation")
        );
        // This unique fixture directory is the only recursive cleanup target.
        assert_eq!(root.parent(), Some(temp.as_path()));
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("cnime-quantity-engine-test-")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn integration_fixture_stays_shadow_only() {
        let payload_id = "C".repeat(64);
        let engine = engine_manifest(&payload_id);
        let model = model_manifest(
            &payload_id,
            "engineering-only",
            "integration-fixture-only",
            false,
        );

        assert!(!validate_model_ranker_policy(&engine, &model).expect("valid shadow fixture"));
    }

    #[test]
    fn product_ranker_requires_both_explicit_flag_and_approval() {
        let payload_id = "D".repeat(64);
        let engine = engine_manifest(&payload_id);
        let approved = model_manifest(
            &payload_id,
            PRODUCT_RANKER_DISTRIBUTION_STATUS,
            PRODUCT_RANKER_QUALITY_CLAIM,
            true,
        );
        assert!(validate_model_ranker_policy(&engine, &approved).expect("approved product model"));

        let unapproved = model_manifest(
            &payload_id,
            "engineering-only",
            "integration-fixture-only",
            true,
        );
        assert!(validate_model_ranker_policy(&engine, &unapproved).is_err());
    }

    #[test]
    fn model_payload_identity_must_match_engine_current() {
        let engine = engine_manifest(&"E".repeat(64));
        let model = model_manifest(
            &"F".repeat(64),
            "engineering-only",
            "integration-fixture-only",
            false,
        );

        assert!(validate_model_ranker_policy(&engine, &model).is_err());
    }
}
