use std::collections::BTreeMap;
use std::error::Error;
use std::fs::File;
use std::path::{Component, Path, PathBuf};

use ime_ipc_protocol::PROTOCOL_MINOR;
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
const OPTIONAL_ABBREVIATION_LEXICON: &str = "abbreviation.lexicon";
const OPTIONAL_LATTICE_LM: &str = "model-runtime/lattice-lm.bin";
const OPTIONAL_CLASSICS: &str = "model-runtime/cnime-classics.bin";
const OPTIONAL_SPOKEN_COLLOCATIONS: &str = "model-runtime/cnime-spoken-collocations.bin";
const PRIMARY_NEURAL_FILES: [&str; 2] = [
    "model-runtime/primary-neural.onnx",
    "model-runtime/primary-neural-vocab.json",
];

#[derive(Debug)]
pub(crate) struct ResolvedEngineGeneration {
    pub(crate) generation_id: String,
    pub(crate) generation_id_bytes: [u8; 32],
    pub(crate) lexicon: PathBuf,
    pub(crate) english_tokens: PathBuf,
    pub(crate) english_associations: PathBuf,
    pub(crate) ascii_adjacency: PathBuf,
    pub(crate) world_names: PathBuf,
    pub(crate) abbreviation_lexicon: Option<PathBuf>,
    pub(crate) lattice_lm: Option<PathBuf>,
    pub(crate) classics: Option<PathBuf>,
    pub(crate) spoken_collocations: Option<PathBuf>,
    pub(crate) primary_neural: Option<ResolvedNeuralLanguage>,
    pub(crate) onnx_runtime: PathBuf,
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

fn is_allowed_file_key(key: &str) -> bool {
    REQUIRED_FILES.contains(&key)
        || key == REQUIRED_HOST_PRIMARY
        || key == REQUIRED_HOST_ALIAS
        || key == OPTIONAL_ABBREVIATION_LEXICON
        || key == OPTIONAL_LATTICE_LM
        || key == OPTIONAL_CLASSICS
        || key == OPTIONAL_SPOKEN_COLLOCATIONS
        || PRIMARY_NEURAL_FILES.contains(&key)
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
    for key in manifest.files.keys() {
        if !is_allowed_file_key(key) {
            return Err(format!("unsupported engine-current file key: {key}").into());
        }
    }
    let has_abbreviation_lexicon = manifest.files.contains_key(OPTIONAL_ABBREVIATION_LEXICON);
    let has_lattice_lm = manifest.files.contains_key(OPTIONAL_LATTICE_LM);
    let has_classics = manifest.files.contains_key(OPTIONAL_CLASSICS);
    let has_spoken_collocations = manifest.files.contains_key(OPTIONAL_SPOKEN_COLLOCATIONS);
    let primary_neural_count = PRIMARY_NEURAL_FILES
        .iter()
        .filter(|path| manifest.files.contains_key(**path))
        .count();
    if primary_neural_count != 0 && primary_neural_count != PRIMARY_NEURAL_FILES.len() {
        return Err("engine-current primary-neural language model is incomplete".into());
    }
    if primary_neural_count == PRIMARY_NEURAL_FILES.len() && !has_lattice_lm {
        return Err(
            "engine-current primary-neural language model requires lattice-lm.bin".into(),
        );
    }

    let mut resolved = BTreeMap::new();
    for relative in REQUIRED_FILES
        .into_iter()
        .chain(has_host_primary.then_some(REQUIRED_HOST_PRIMARY))
        .chain(has_host_alias.then_some(REQUIRED_HOST_ALIAS))
        .chain(has_abbreviation_lexicon.then_some(OPTIONAL_ABBREVIATION_LEXICON))
        .chain(has_lattice_lm.then_some(OPTIONAL_LATTICE_LM))
        .chain(has_classics.then_some(OPTIONAL_CLASSICS))
        .chain(has_spoken_collocations.then_some(OPTIONAL_SPOKEN_COLLOCATIONS))
    {
        let identity = manifest
            .files
            .get(relative)
            .ok_or_else(|| format!("engine-current file is missing: {relative}"))?;
        let actual = validate_file(&root, identity)?;
        if !actual.starts_with(&expected_version) {
            return Err(
                format!("engine file is outside the selected generation: {relative}").into(),
            );
        }
        resolved.insert(relative, actual);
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

    let generation_id_bytes = decode_generation_id(&manifest.generation_id)?;
    let onnx_runtime = resolved
        .remove("model-runtime/onnxruntime.dll")
        .ok_or("validated runtime path is missing")?;

    Ok(ResolvedEngineGeneration {
        generation_id: manifest.generation_id,
        generation_id_bytes,
        lexicon: resolved
            .remove("system.lexicon")
            .ok_or("validated lexicon path is missing")?,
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
        lattice_lm: resolved.remove(OPTIONAL_LATTICE_LM),
        classics: resolved.remove(OPTIONAL_CLASSICS),
        spoken_collocations: resolved.remove(OPTIONAL_SPOKEN_COLLOCATIONS),
        primary_neural,
        onnx_runtime,
    })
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
        || manifest.compatibility.nextword_schema != 0
        || !is_generation_id(&manifest.model_payload_id)
        || manifest.signature != "not_verified_engineering"
    {
        return Err("engine-current manifest policy is incompatible".into());
    }
    Ok(())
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

    fn test_temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cnime-engine-current-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_entry(
        root: &Path,
        generation: &str,
        relative: &str,
        bytes: &[u8],
    ) -> FileIdentity {
        let full_rel = format!("versions/{generation}/{relative}");
        let path = root.join(&full_rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        FileIdentity {
            path: full_rel,
            bytes: bytes.len() as u64,
            sha256: sha256(&path).unwrap(),
        }
    }

    fn base_manifest(root: &Path, generation: &str) -> EngineCurrentManifest {
        let mut files = BTreeMap::new();
        for rel in REQUIRED_FILES.into_iter().chain([REQUIRED_HOST_PRIMARY]) {
            files.insert(
                rel.to_owned(),
                write_entry(root, generation, rel, rel.as_bytes()),
            );
        }
        let install_set_manifest =
            write_entry(root, generation, "install-set-manifest.json", b"{}");
        EngineCurrentManifest {
            schema: SCHEMA.to_owned(),
            schema_version: 1,
            product_id: PRODUCT_ID.to_owned(),
            generation_id: generation.to_owned(),
            previous_generation_id: None,
            activated_utc: "2026-12-02T00:00:00Z".to_owned(),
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
            version_directory: format!("versions/{generation}"),
            install_set_manifest,
            model_payload_id: "B".repeat(64),
            files,
            signature: "not_verified_engineering".to_owned(),
        }
    }

    fn write_manifest(root: &Path, manifest: &EngineCurrentManifest) -> PathBuf {
        let path = root.join("engine-current.json");
        std::fs::write(&path, serde_json::to_vec(manifest).unwrap()).unwrap();
        path
    }

    #[test]
    fn loads_phase5_generation_with_lattice_neural_and_abbreviation() {
        let root = test_temp_dir("phase5-valid");
        let generation = "A".repeat(64);
        let mut manifest = base_manifest(&root, &generation);
        for rel in [
            OPTIONAL_ABBREVIATION_LEXICON,
            OPTIONAL_LATTICE_LM,
            PRIMARY_NEURAL_FILES[0],
            PRIMARY_NEURAL_FILES[1],
        ] {
            manifest.files.insert(
                rel.to_owned(),
                write_entry(&root, &generation, rel, rel.as_bytes()),
            );
        }
        let manifest_path = write_manifest(&root, &manifest);
        let resolved = load(&manifest_path).expect("valid Phase 5 manifest should load");
        assert_eq!(resolved.generation_id, generation);
        assert!(resolved.abbreviation_lexicon.is_some());
        assert!(resolved.lattice_lm.is_some());
        assert!(resolved.primary_neural.is_some());
        assert!(resolved.spoken_collocations.is_none());

        manifest.files.insert(
            OPTIONAL_SPOKEN_COLLOCATIONS.to_owned(),
            write_entry(
                &root,
                &generation,
                OPTIONAL_SPOKEN_COLLOCATIONS,
                b"CNIMESC1",
            ),
        );
        let manifest_with_spoken = write_manifest(&root, &manifest);
        let resolved_with_spoken =
            load(&manifest_with_spoken).expect("manifest with optional spoken collocations loads");
        assert!(resolved_with_spoken.spoken_collocations.is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_nonzero_nextword_schema_and_unknown_legacy_files() {
        let root = test_temp_dir("reject-legacy");
        let generation = "C".repeat(64);
        let mut manifest = base_manifest(&root, &generation);
        manifest.compatibility.nextword_schema = 1;
        let path = write_manifest(&root, &manifest);
        assert!(load(&path).is_err());

        manifest.compatibility.nextword_schema = 0;
        manifest.files.insert(
            "model-runtime/primary-language.bin".to_owned(),
            write_entry(&root, &generation, "model-runtime/primary-language.bin", b"legacy"),
        );
        let path = write_manifest(&root, &manifest);
        assert!(load(&path).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_primary_neural_without_lattice_or_vocab() {
        let root = test_temp_dir("reject-incomplete-neural");
        let generation = "D".repeat(64);
        let mut manifest = base_manifest(&root, &generation);
        manifest.files.insert(
            PRIMARY_NEURAL_FILES[0].to_owned(),
            write_entry(&root, &generation, PRIMARY_NEURAL_FILES[0], b"onnx"),
        );
        let path = write_manifest(&root, &manifest);
        assert!(load(&path).is_err());

        manifest.files.insert(
            PRIMARY_NEURAL_FILES[1].to_owned(),
            write_entry(&root, &generation, PRIMARY_NEURAL_FILES[1], b"{}"),
        );
        let path = write_manifest(&root, &manifest);
        assert!(load(&path).is_err(), "primary-neural requires lattice-lm.bin");

        manifest.files.insert(
            OPTIONAL_LATTICE_LM.to_owned(),
            write_entry(&root, &generation, OPTIONAL_LATTICE_LM, b"lm"),
        );
        let path = write_manifest(&root, &manifest);
        assert!(load(&path).is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_tampered_file_hash_and_cross_generation_path() {
        let root = test_temp_dir("reject-tamper");
        let generation = "E".repeat(64);
        let other = "F".repeat(64);
        let mut manifest = base_manifest(&root, &generation);
        manifest.files.insert(
            OPTIONAL_LATTICE_LM.to_owned(),
            write_entry(&root, &other, OPTIONAL_LATTICE_LM, b"lm"),
        );
        let path = write_manifest(&root, &manifest);
        assert!(load(&path).is_err(), "cross-generation asset must fail");

        let manifest2 = base_manifest(&root, &generation);
        std::fs::write(
            root.join(format!("versions/{generation}/system.lexicon")),
            b"corrupted",
        )
        .unwrap();
        let path2 = write_manifest(&root, &manifest2);
        assert!(load(&path2).is_err(), "tampered bytes/hash must fail");
        let _ = std::fs::remove_dir_all(&root);
    }
}
