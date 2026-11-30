#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(not(windows))]
compile_error!("cnime-ort-capi-probe is a Windows x64 M0.5 evaluation tool");

use std::collections::BTreeMap;
use std::env;
use std::error::Error;
use std::ffi::{CStr, c_void};
use std::fmt::{self, Display, Formatter};
use std::fs;
use std::io::{self, Write};
use std::marker::PhantomData;
use std::mem::size_of_val;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::slice;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use ime_model_api::{
    MAX_RANK_DEADLINE_MS, PoolIdentity, RankCandidate, RankRequest, WholeCandidatePool,
};
use ime_model_ort::{ModelIdentity, ModelPackagePaths, OrtRanker};
use ime_types::{CandidateId, ContextEpoch, ContextId, Generation};
use libloading::Library;
use ort_sys::{
    ExecutionMode, GraphOptimizationLevel, ONNXTensorElementDataType, ORT_API_VERSION,
    OrtAllocatorType, OrtApi, OrtApiBase, OrtEnv, OrtLoggingLevel, OrtMemType, OrtMemoryInfo,
    OrtSession, OrtStatusPtr, OrtTensorTypeAndShapeInfo, OrtValue,
};
use serde_json::{Value, json};

const INPUT_NAMES: [&CStr; 8] = [
    c"context_ids",
    c"context_lengths",
    c"pinyin_ids",
    c"pinyin_lengths",
    c"candidate_ids",
    c"candidate_lengths",
    c"base_features",
    c"candidate_mask",
];
const OUTPUT_NAME: &CStr = c"scores";
const WARMUP_REQUESTS: usize = 100;
const REQUIRED_C_API_FUNCTIONS: [&str; 28] = [
    "OrtGetApiBase",
    "GetApi",
    "GetVersionString",
    "CreateEnv",
    "ReleaseEnv",
    "CreateSessionOptions",
    "SetIntraOpNumThreads",
    "SetInterOpNumThreads",
    "SetSessionExecutionMode",
    "AddSessionConfigEntry",
    "SetSessionGraphOptimizationLevel",
    "ReleaseSessionOptions",
    "CreateSession",
    "ReleaseSession",
    "CreateCpuMemoryInfo",
    "ReleaseMemoryInfo",
    "CreateTensorWithDataAsOrtValue",
    "ReleaseValue",
    "Run",
    "GetTensorTypeAndShape",
    "GetTensorElementType",
    "GetDimensionsCount",
    "GetDimensions",
    "GetTensorShapeElementCount",
    "ReleaseTensorTypeAndShapeInfo",
    "GetTensorMutableData",
    "GetErrorMessage",
    "ReleaseStatus",
];

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let arguments = env::args_os().skip(1).collect::<Vec<_>>();
    if !(5..=6).contains(&arguments.len()) {
        return Err(ProbeError::new(
            "usage: cnime-ort-capi-probe <runtime> <model> <config> <vocab> <iterations> [compare|ort-cold|direct-cold|ort-idle]",
        )
        .into());
    }
    let paths = ModelPackagePaths {
        runtime: PathBuf::from(&arguments[0]),
        model: PathBuf::from(&arguments[1]),
        config: PathBuf::from(&arguments[2]),
        vocab: PathBuf::from(&arguments[3]),
    };
    let iterations = arguments[4]
        .to_str()
        .ok_or_else(|| ProbeError::new("iterations must be valid UTF-8"))?
        .parse::<usize>()
        .map_err(|error| ProbeError::new(format!("invalid iterations: {error}")))?;
    if !(1..=10_000).contains(&iterations) {
        return Err(ProbeError::new("iterations must be in 1..=10000").into());
    }
    let mode = arguments
        .get(5)
        .and_then(|value| value.to_str())
        .unwrap_or("compare");
    if !matches!(mode, "compare" | "ort-cold" | "direct-cold" | "ort-idle") {
        return Err(ProbeError::new(format!("unknown probe mode: {mode}")).into());
    }
    let vocab = DirectVocab::load(&paths.vocab)?;
    if mode == "ort-idle" {
        run_idle_probe(&paths, iterations)?;
        return Ok(());
    }
    if mode != "compare" {
        println!(
            "{}",
            serde_json::to_string_pretty(&run_cold_probe(mode, &paths, &vocab)?)?
        );
        return Ok(());
    }

    let capi_load_started = Instant::now();
    let mut capi = CapiRanker::load(&paths.runtime, &paths.model)?;
    let capi_session_load_us =
        u64::try_from(capi_load_started.elapsed().as_micros()).unwrap_or(u64::MAX);
    let runtime_version = capi.runtime_version().to_owned();

    let ort_load_started = Instant::now();
    let mut ort = OrtRanker::load(
        &paths,
        ModelIdentity {
            model_id: "cnime/transformer-fixture".to_owned(),
            model_version: "0.1.0".to_owned(),
        },
        2,
    )?;
    let ort_session_load_us =
        u64::try_from(ort_load_started.elapsed().as_micros()).unwrap_or(u64::MAX);

    let cases = [
        ("technology", "这个系统使用", "先进"),
        ("finance", "公司账户需要", "现金"),
    ];
    let mut case_results = Vec::with_capacity(cases.len());
    for (case_index, (case_id, context, expected)) in cases.into_iter().enumerate() {
        let request = rank_request(case_index as u64 + 1, context)?;
        for warmup in 0..WARMUP_REQUESTS {
            if warmup.is_multiple_of(2) {
                let _ = ort.rank(&request)?;
                let _ = capi.rank(&request, &vocab)?;
            } else {
                let _ = capi.rank(&request, &vocab)?;
                let _ = ort.rank(&request)?;
            }
        }

        let mut ort_latencies = Vec::with_capacity(iterations);
        let mut capi_latencies = Vec::with_capacity(iterations);
        let mut maximum_score_error = 0.0_f64;
        let mut selected = String::new();
        for iteration in 0..iterations {
            let (ort_scores, ort_us, capi_scores, capi_us) = if iteration.is_multiple_of(2) {
                let ort_response = ort.rank(&request)?;
                let capi_result = capi.rank(&request, &vocab)?;
                (
                    scores_in_request_order(&request, &ort_response)?,
                    ort_response.inference_us(),
                    capi_result.scores,
                    capi_result.inference_us,
                )
            } else {
                let capi_result = capi.rank(&request, &vocab)?;
                let ort_response = ort.rank(&request)?;
                (
                    scores_in_request_order(&request, &ort_response)?,
                    ort_response.inference_us(),
                    capi_result.scores,
                    capi_result.inference_us,
                )
            };
            if ort_scores.len() != capi_scores.len() {
                return Err(ProbeError::new("binding score count mismatch").into());
            }
            for (ort_score, capi_score) in ort_scores.iter().zip(&capi_scores) {
                maximum_score_error =
                    maximum_score_error.max(f64::from((ort_score - capi_score).abs()));
            }
            let best = capi_scores
                .iter()
                .enumerate()
                .max_by(|left, right| left.1.total_cmp(right.1))
                .map(|(index, _)| request.candidates()[index].text())
                .ok_or_else(|| ProbeError::new("empty score vector"))?;
            if best != expected {
                return Err(ProbeError::new(format!(
                    "{case_id} selected {best}, expected {expected}"
                ))
                .into());
            }
            selected = best.to_owned();
            ort_latencies.push(ort_us);
            capi_latencies.push(capi_us);
        }
        if maximum_score_error > 0.000_01 {
            return Err(ProbeError::new(format!(
                "{case_id} maximum score error {maximum_score_error} exceeds 0.00001"
            ))
            .into());
        }
        case_results.push(json!({
            "case_id": case_id,
            "expected": expected,
            "selected": selected,
            "maximum_score_error": maximum_score_error,
            "ort": latency_summary(&mut ort_latencies),
            "direct_c_api": latency_summary(&mut capi_latencies),
        }));
    }

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "runtime_version": runtime_version,
            "runtime_api_version": ORT_API_VERSION,
            "iterations_per_case": iterations,
            "warmup_requests_per_case": WARMUP_REQUESTS,
            "interleaved": true,
            "ort_session_load_us": ort_session_load_us,
            "direct_c_api_session_load_us": capi_session_load_us,
            "required_c_api_function_count": REQUIRED_C_API_FUNCTIONS.len(),
            "required_c_api_functions": REQUIRED_C_API_FUNCTIONS,
            "cases": case_results,
        }))?
    );
    Ok(())
}

fn run_idle_probe(paths: &ModelPackagePaths, measurement_seconds: usize) -> Result<(), ProbeError> {
    let request = rank_request(1, "这个系统使用")?;
    let load_started = Instant::now();
    let mut ranker = OrtRanker::load(
        paths,
        ModelIdentity {
            model_id: "cnime/transformer-fixture".to_owned(),
            model_version: "0.1.0".to_owned(),
        },
        2,
    )
    .map_err(ProbeError::display)?;
    let session_load_us = u64::try_from(load_started.elapsed().as_micros()).unwrap_or(u64::MAX);
    let response = ranker.rank(&request).map_err(ProbeError::display)?;
    let scores = scores_in_request_order(&request, &response)?;
    let selected = selected_text(&request, &scores)?;
    if selected != "先进" {
        return Err(ProbeError::new(format!(
            "ort-idle selected {selected}, expected 先进"
        )));
    }
    println!(
        "{}",
        serde_json::to_string(&json!({
            "schema_version": 1,
            "event": "ready",
            "session_load_us": session_load_us,
            "first_inference_us": response.inference_us(),
            "measurement_seconds": measurement_seconds,
            "selected": selected,
        }))
        .map_err(ProbeError::display)?
    );
    io::stdout().flush().map_err(ProbeError::display)?;
    let hold_seconds = u64::try_from(measurement_seconds)
        .unwrap_or(u64::MAX)
        .saturating_add(10);
    thread::sleep(Duration::from_secs(hold_seconds));
    println!(
        "{}",
        serde_json::to_string(&json!({
            "schema_version": 1,
            "event": "finished",
        }))
        .map_err(ProbeError::display)?
    );
    io::stdout().flush().map_err(ProbeError::display)
}

fn run_cold_probe(
    mode: &str,
    paths: &ModelPackagePaths,
    vocab: &DirectVocab,
) -> Result<Value, ProbeError> {
    let request = rank_request(1, "这个系统使用")?;
    let service_started = Instant::now();
    let (session_load_us, first_inference_us, selected, runtime_version) = match mode {
        "direct-cold" => {
            let load_started = Instant::now();
            let mut ranker = CapiRanker::load(&paths.runtime, &paths.model)?;
            let session_load_us =
                u64::try_from(load_started.elapsed().as_micros()).unwrap_or(u64::MAX);
            let runtime_version = ranker.runtime_version().to_owned();
            let result = ranker.rank(&request, vocab)?;
            let selected = selected_text(&request, &result.scores)?;
            (
                session_load_us,
                result.inference_us,
                selected,
                runtime_version,
            )
        }
        "ort-cold" => {
            let load_started = Instant::now();
            let mut ranker = OrtRanker::load(
                paths,
                ModelIdentity {
                    model_id: "cnime/transformer-fixture".to_owned(),
                    model_version: "0.1.0".to_owned(),
                },
                2,
            )
            .map_err(ProbeError::display)?;
            let session_load_us =
                u64::try_from(load_started.elapsed().as_micros()).unwrap_or(u64::MAX);
            let response = ranker.rank(&request).map_err(ProbeError::display)?;
            let scores = scores_in_request_order(&request, &response)?;
            let selected = selected_text(&request, &scores)?;
            (
                session_load_us,
                response.inference_us(),
                selected,
                "1.24.4".to_owned(),
            )
        }
        _ => return Err(ProbeError::new("cold probe requires a cold backend mode")),
    };
    if selected != "先进" {
        return Err(ProbeError::new(format!(
            "{mode} selected {selected}, expected 先进"
        )));
    }
    Ok(json!({
        "schema_version": 1,
        "backend": mode,
        "runtime_version": runtime_version,
        "session_load_us": session_load_us,
        "first_inference_us": first_inference_us,
        "service_ready_us": u64::try_from(service_started.elapsed().as_micros()).unwrap_or(u64::MAX),
        "selected": selected,
    }))
}

fn selected_text(request: &RankRequest, scores: &[f32]) -> Result<String, ProbeError> {
    let index = scores
        .iter()
        .enumerate()
        .max_by(|left, right| left.1.total_cmp(right.1))
        .map(|(index, _)| index)
        .ok_or_else(|| ProbeError::new("empty score vector"))?;
    request
        .candidates()
        .get(index)
        .map(|candidate| candidate.text().to_owned())
        .ok_or_else(|| ProbeError::new("score index is outside the candidate list"))
}

fn rank_request(request_id: u64, left_context: &str) -> Result<RankRequest, ProbeError> {
    let pool = WholeCandidatePool::new(
        PoolIdentity {
            context_id: ContextId(1),
            context_epoch: ContextEpoch(2),
            generation: Generation(request_id),
            pool_revision: 4,
        },
        "xian jin",
        7,
        2,
        vec![
            RankCandidate::new(CandidateId(1), "现金", 300.0, 0, 7).map_err(ProbeError::display)?,
            RankCandidate::new(CandidateId(2), "先进", 200.0, 1, 7).map_err(ProbeError::display)?,
            RankCandidate::new(CandidateId(3), "现今", 100.0, 2, 7).map_err(ProbeError::display)?,
        ],
    )
    .map_err(ProbeError::display)?;
    RankRequest::from_pool(request_id + 10, &pool, left_context, MAX_RANK_DEADLINE_MS)
        .map_err(ProbeError::display)
}

fn scores_in_request_order(
    request: &RankRequest,
    response: &ime_model_api::RankResponse,
) -> Result<Vec<f32>, ProbeError> {
    request
        .candidates()
        .iter()
        .map(|candidate| {
            response
                .scores()
                .iter()
                .find(|score| score.stable_id == candidate.stable_id())
                .map(|score| score.score)
                .ok_or_else(|| ProbeError::new("ort response omitted a candidate"))
        })
        .collect()
}

fn latency_summary(values: &mut [u64]) -> Value {
    values.sort_unstable();
    json!({
        "p50_us": percentile(values, 50),
        "p95_us": percentile(values, 95),
        "p99_us": percentile(values, 99),
        "max_us": values.last().copied().unwrap_or(0),
    })
}

fn percentile(values: &[u64], percentile: usize) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let index = (values.len() * percentile).div_ceil(100).saturating_sub(1);
    values[index.min(values.len() - 1)]
}

#[derive(Debug)]
struct ProbeError(String);

impl ProbeError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    fn display(error: impl Display) -> Self {
        Self(error.to_string())
    }
}

impl Display for ProbeError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for ProbeError {}

struct DirectVocab {
    chars: BTreeMap<String, i64>,
    pinyin: BTreeMap<String, i64>,
}

impl DirectVocab {
    fn load(path: &Path) -> Result<Self, ProbeError> {
        let value: Value = serde_json::from_slice(&fs::read(path).map_err(ProbeError::display)?)
            .map_err(ProbeError::display)?;
        let chars = parse_id_map(&value, "chars")?;
        let pinyin = parse_id_map(&value, "pinyin")?;
        for required in ["<pad>", "<unk>", "<bos>"] {
            if !chars.contains_key(required) || !pinyin.contains_key(required) {
                return Err(ProbeError::new(format!(
                    "vocabulary is missing required token {required}"
                )));
            }
        }
        Ok(Self { chars, pinyin })
    }

    fn char_id(&self, character: char) -> i64 {
        self.chars
            .get(&character.to_string())
            .copied()
            .unwrap_or(self.chars["<unk>"])
    }

    fn pinyin_id(&self, syllable: &str) -> i64 {
        self.pinyin
            .get(syllable)
            .copied()
            .unwrap_or(self.pinyin["<unk>"])
    }
}

fn parse_id_map(value: &Value, name: &str) -> Result<BTreeMap<String, i64>, ProbeError> {
    value
        .get(name)
        .and_then(Value::as_object)
        .ok_or_else(|| ProbeError::new(format!("vocabulary field {name} is missing")))?
        .iter()
        .map(|(token, id)| {
            id.as_i64()
                .map(|id| (token.clone(), id))
                .ok_or_else(|| ProbeError::new(format!("vocabulary ID for {token} is invalid")))
        })
        .collect()
}

struct CapiRun {
    scores: Vec<f32>,
    inference_us: u64,
}

struct CapiRanker {
    library: Library,
    api: NonNull<OrtApi>,
    env: NonNull<OrtEnv>,
    session: NonNull<OrtSession>,
    memory_info: NonNull<OrtMemoryInfo>,
    runtime_version: String,
}

impl CapiRanker {
    fn load(runtime_path: &Path, model_path: &Path) -> Result<Self, ProbeError> {
        // SAFETY: the library path is explicit and the returned handle is retained until every
        // ONNX Runtime object has been released in Drop.
        let library = unsafe { Library::new(runtime_path) }.map_err(ProbeError::display)?;
        let (api, runtime_version) = {
            type GetApiBase = unsafe extern "system" fn() -> *const OrtApiBase;
            // SAFETY: the official ONNX Runtime DLL exports OrtGetApiBase with this C signature.
            let getter = unsafe { library.get::<GetApiBase>(b"OrtGetApiBase\0") }
                .map_err(ProbeError::display)?;
            // SAFETY: the symbol came from the retained official runtime library.
            let base = unsafe { getter() };
            let base = NonNull::new(base.cast_mut())
                .ok_or_else(|| ProbeError::new("OrtGetApiBase returned null"))?;
            // SAFETY: base is a live OrtApiBase table for the retained library.
            let version_pointer = unsafe { (base.as_ref().GetVersionString)() };
            if version_pointer.is_null() {
                return Err(ProbeError::new("GetVersionString returned null"));
            }
            // SAFETY: ONNX Runtime owns a NUL-terminated version string for the library lifetime.
            let runtime_version = unsafe { CStr::from_ptr(version_pointer) }
                .to_string_lossy()
                .into_owned();
            // SAFETY: requesting the compile-time API version is the documented initialization.
            let api = unsafe { (base.as_ref().GetApi)(ORT_API_VERSION) };
            let api = NonNull::new(api.cast_mut())
                .ok_or_else(|| ProbeError::new("GetApi returned null"))?;
            (api, runtime_version)
        };
        // SAFETY: api points into the retained library and remains valid for this constructor.
        let api_ref = unsafe { api.as_ref() };
        let mut env = ptr::null_mut();
        // SAFETY: all input and output pointers satisfy CreateEnv's C contract.
        check_status(api_ref, unsafe {
            (api_ref.CreateEnv)(
                OrtLoggingLevel::ORT_LOGGING_LEVEL_WARNING,
                c"cnime-capi-probe".as_ptr(),
                &mut env,
            )
        })?;
        let env = NonNull::new(env).ok_or_else(|| ProbeError::new("CreateEnv returned null"))?;

        let mut options = ptr::null_mut();
        let mut session = ptr::null_mut();
        let session_result = (|| -> Result<(), ProbeError> {
            // SAFETY: output storage is writable.
            check_status(api_ref, unsafe {
                (api_ref.CreateSessionOptions)(&mut options)
            })?;
            let options_non_null = NonNull::new(options)
                .ok_or_else(|| ProbeError::new("CreateSessionOptions returned null"))?;
            // SAFETY: options is live and the configured values match the frozen M0.5 policy.
            check_status(api_ref, unsafe {
                (api_ref.SetIntraOpNumThreads)(options_non_null.as_ptr(), 2)
            })?;
            // SAFETY: options is live and the configured values match the frozen M0.5 policy.
            check_status(api_ref, unsafe {
                (api_ref.SetInterOpNumThreads)(options_non_null.as_ptr(), 1)
            })?;
            // SAFETY: options is live and accepts the documented enum.
            check_status(api_ref, unsafe {
                (api_ref.SetSessionExecutionMode)(
                    options_non_null.as_ptr(),
                    ExecutionMode::ORT_SEQUENTIAL,
                )
            })?;
            // SAFETY: options is live and both key/value pairs are static NUL-terminated strings.
            check_status(api_ref, unsafe {
                (api_ref.AddSessionConfigEntry)(
                    options_non_null.as_ptr(),
                    c"session.intra_op.allow_spinning".as_ptr(),
                    c"0".as_ptr(),
                )
            })?;
            // SAFETY: options is live and both key/value pairs are static NUL-terminated strings.
            check_status(api_ref, unsafe {
                (api_ref.AddSessionConfigEntry)(
                    options_non_null.as_ptr(),
                    c"session.inter_op.allow_spinning".as_ptr(),
                    c"0".as_ptr(),
                )
            })?;
            // SAFETY: options is live and accepts the documented enum.
            check_status(api_ref, unsafe {
                (api_ref.SetSessionGraphOptimizationLevel)(
                    options_non_null.as_ptr(),
                    GraphOptimizationLevel::ORT_ENABLE_ALL,
                )
            })?;
            let mut wide_model = model_path
                .as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>();
            // SAFETY: env/options are live; the UTF-16 model path is NUL-terminated and remains
            // valid until CreateSession returns; output storage is writable.
            check_status(api_ref, unsafe {
                (api_ref.CreateSession)(
                    env.as_ptr(),
                    wide_model.as_mut_ptr(),
                    options_non_null.as_ptr(),
                    &mut session,
                )
            })
        })();
        if let Some(options) = NonNull::new(options) {
            // SAFETY: options was created by this API and is released exactly once.
            unsafe { (api_ref.ReleaseSessionOptions)(options.as_ptr()) };
        }
        if let Err(error) = session_result {
            if let Some(session) = NonNull::new(session) {
                // SAFETY: a partially returned session, if any, belongs to this API.
                unsafe { (api_ref.ReleaseSession)(session.as_ptr()) };
            }
            // SAFETY: env was created by this API and is released exactly once on failure.
            unsafe { (api_ref.ReleaseEnv)(env.as_ptr()) };
            return Err(error);
        }
        let session =
            NonNull::new(session).ok_or_else(|| ProbeError::new("CreateSession returned null"))?;

        let mut memory_info = ptr::null_mut();
        // SAFETY: output storage is writable and the allocator/memory enums are documented.
        if let Err(error) = check_status(api_ref, unsafe {
            (api_ref.CreateCpuMemoryInfo)(
                OrtAllocatorType::OrtArenaAllocator,
                OrtMemType::OrtMemTypeDefault,
                &mut memory_info,
            )
        }) {
            // SAFETY: session/env are live and owned by this constructor.
            unsafe {
                (api_ref.ReleaseSession)(session.as_ptr());
                (api_ref.ReleaseEnv)(env.as_ptr());
            }
            return Err(error);
        }
        let memory_info = match NonNull::new(memory_info) {
            Some(memory_info) => memory_info,
            None => {
                // SAFETY: session/env are live and owned by this constructor.
                unsafe {
                    (api_ref.ReleaseSession)(session.as_ptr());
                    (api_ref.ReleaseEnv)(env.as_ptr());
                }
                return Err(ProbeError::new("CreateCpuMemoryInfo returned null"));
            }
        };
        Ok(Self {
            library,
            api,
            env,
            session,
            memory_info,
            runtime_version,
        })
    }

    fn runtime_version(&self) -> &str {
        &self.runtime_version
    }

    fn rank(&mut self, request: &RankRequest, vocab: &DirectVocab) -> Result<CapiRun, ProbeError> {
        let api = self.api();
        let mut context_ids = request
            .left_context()
            .chars()
            .rev()
            .take(64)
            .collect::<Vec<_>>();
        context_ids.reverse();
        let mut context_ids = if context_ids.is_empty() {
            vec![vocab.chars["<bos>"]]
        } else {
            context_ids
                .into_iter()
                .map(|character| vocab.char_id(character))
                .collect()
        };
        let mut context_lengths = vec![
            i64::try_from(context_ids.len())
                .map_err(|_| ProbeError::new("context length overflow"))?,
        ];
        let mut pinyin_ids = request
            .normalized_pinyin()
            .split_ascii_whitespace()
            .map(|syllable| vocab.pinyin_id(syllable))
            .collect::<Vec<_>>();
        let mut pinyin_lengths = vec![
            i64::try_from(pinyin_ids.len())
                .map_err(|_| ProbeError::new("pinyin length overflow"))?,
        ];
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
                .map(|character| vocab.char_id(character))
                .collect::<Vec<_>>();
            candidate_lengths[index] = i64::try_from(values.len())
                .map_err(|_| ProbeError::new("candidate length overflow"))?;
            let start = index * candidate_chars;
            candidate_ids[start..start + values.len()].copy_from_slice(&values);
            base_features[index * 2] = candidate.base_score().max(0.0).ln_1p();
            base_features[index * 2 + 1] = 1.0 / f32::from(candidate.base_rank() + 1);
        }
        let mut candidate_mask = vec![1_u8; candidate_count];
        let context_shape = [
            1,
            i64::try_from(context_ids.len())
                .map_err(|_| ProbeError::new("context shape overflow"))?,
        ];
        let pinyin_shape = [
            1,
            i64::try_from(pinyin_ids.len())
                .map_err(|_| ProbeError::new("pinyin shape overflow"))?,
        ];
        let candidate_shape = [
            1,
            i64::try_from(candidate_count)
                .map_err(|_| ProbeError::new("candidate shape overflow"))?,
            i64::try_from(candidate_chars)
                .map_err(|_| ProbeError::new("candidate char shape overflow"))?,
        ];
        let candidate_length_shape = [1, candidate_shape[1]];
        let base_shape = [1, candidate_shape[1], 2];

        let tensors = [
            TensorGuard::create(
                api,
                self.memory_info,
                &mut context_ids,
                &context_shape,
                ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
            )?,
            TensorGuard::create(
                api,
                self.memory_info,
                &mut context_lengths,
                &[1],
                ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
            )?,
            TensorGuard::create(
                api,
                self.memory_info,
                &mut pinyin_ids,
                &pinyin_shape,
                ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
            )?,
            TensorGuard::create(
                api,
                self.memory_info,
                &mut pinyin_lengths,
                &[1],
                ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
            )?,
            TensorGuard::create(
                api,
                self.memory_info,
                &mut candidate_ids,
                &candidate_shape,
                ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
            )?,
            TensorGuard::create(
                api,
                self.memory_info,
                &mut candidate_lengths,
                &candidate_length_shape,
                ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
            )?,
            TensorGuard::create(
                api,
                self.memory_info,
                &mut base_features,
                &base_shape,
                ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
            )?,
            TensorGuard::create(
                api,
                self.memory_info,
                &mut candidate_mask,
                &candidate_length_shape,
                ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_BOOL,
            )?,
        ];
        let input_names = INPUT_NAMES.map(CStr::as_ptr);
        let input_values = tensors.each_ref().map(|tensor| tensor.as_const_ptr());
        let output_names = [OUTPUT_NAME.as_ptr()];
        let mut output = ptr::null_mut();
        let started = Instant::now();
        // SAFETY: session and all tensors are live; names and pointer arrays remain valid for
        // the synchronous call; output storage is writable.
        let run_status = unsafe {
            (api.Run)(
                self.session.as_ptr(),
                ptr::null(),
                input_names.as_ptr(),
                input_values.as_ptr(),
                input_values.len(),
                output_names.as_ptr(),
                output_names.len(),
                &mut output,
            )
        };
        let inference_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        check_status(api, run_status)?;
        let output = TensorGuard::from_owned(api, output)?;
        let scores = output.read_f32(&[1, candidate_shape[1]])?;
        Ok(CapiRun {
            scores,
            inference_us,
        })
    }

    fn api(&self) -> &OrtApi {
        // SAFETY: api points into self.library, which outlives the returned borrow.
        unsafe { self.api.as_ref() }
    }
}

impl Drop for CapiRanker {
    fn drop(&mut self) {
        // SAFETY: every pointer was created by this API and is released exactly once, in
        // dependency order, before the retained dynamic library field is dropped.
        unsafe {
            let api = self.api.as_ref();
            (api.ReleaseMemoryInfo)(self.memory_info.as_ptr());
            (api.ReleaseSession)(self.session.as_ptr());
            (api.ReleaseEnv)(self.env.as_ptr());
        }
        let _ = &self.library;
    }
}

struct TensorGuard<'a> {
    api: &'a OrtApi,
    value: NonNull<OrtValue>,
    _borrowed_data: PhantomData<&'a mut [u8]>,
}

impl<'a> TensorGuard<'a> {
    fn create<T>(
        api: &'a OrtApi,
        memory_info: NonNull<OrtMemoryInfo>,
        values: &'a mut [T],
        shape: &[i64],
        element_type: ONNXTensorElementDataType,
    ) -> Result<Self, ProbeError> {
        let mut value = ptr::null_mut();
        // SAFETY: values is a contiguous mutable slice retained for the guard lifetime; shape
        // storage remains valid during creation; output storage is writable.
        check_status(api, unsafe {
            (api.CreateTensorWithDataAsOrtValue)(
                memory_info.as_ptr(),
                values.as_mut_ptr().cast::<c_void>(),
                size_of_val(values),
                shape.as_ptr(),
                shape.len(),
                element_type,
                &mut value,
            )
        })?;
        Self::from_owned(api, value)
    }

    fn from_owned(api: &'a OrtApi, value: *mut OrtValue) -> Result<Self, ProbeError> {
        Ok(Self {
            api,
            value: NonNull::new(value)
                .ok_or_else(|| ProbeError::new("ONNX Runtime returned a null value"))?,
            _borrowed_data: PhantomData,
        })
    }

    fn as_const_ptr(&self) -> *const OrtValue {
        self.value.as_ptr()
    }

    fn read_f32(&self, expected_shape: &[i64]) -> Result<Vec<f32>, ProbeError> {
        let mut info = ptr::null_mut();
        // SAFETY: value is a live tensor and output storage is writable.
        check_status(self.api, unsafe {
            (self.api.GetTensorTypeAndShape)(self.value.as_ptr(), &mut info)
        })?;
        let info = ShapeGuard::new(self.api, info)?;
        let mut element_type = ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_UNDEFINED;
        // SAFETY: info is live and output storage is writable.
        check_status(self.api, unsafe {
            (self.api.GetTensorElementType)(info.as_ptr(), &mut element_type)
        })?;
        if element_type != ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT {
            return Err(ProbeError::new(format!(
                "score tensor element type is {element_type:?}, expected float"
            )));
        }
        let mut dimension_count = 0;
        // SAFETY: info is live and output storage is writable.
        check_status(self.api, unsafe {
            (self.api.GetDimensionsCount)(info.as_ptr(), &mut dimension_count)
        })?;
        let mut dimensions = vec![0_i64; dimension_count];
        // SAFETY: dimensions has the exact writable length reported by the runtime.
        check_status(self.api, unsafe {
            (self.api.GetDimensions)(info.as_ptr(), dimensions.as_mut_ptr(), dimensions.len())
        })?;
        if dimensions != expected_shape {
            return Err(ProbeError::new(format!(
                "score tensor shape {dimensions:?}, expected {expected_shape:?}"
            )));
        }
        let mut element_count = 0;
        // SAFETY: info is live and output storage is writable.
        check_status(self.api, unsafe {
            (self.api.GetTensorShapeElementCount)(info.as_ptr(), &mut element_count)
        })?;
        let mut data = ptr::null_mut();
        // SAFETY: value is a live CPU tensor and output storage is writable.
        check_status(self.api, unsafe {
            (self.api.GetTensorMutableData)(self.value.as_ptr(), &mut data)
        })?;
        if data.is_null() && element_count != 0 {
            return Err(ProbeError::new("score tensor data is null"));
        }
        // SAFETY: the runtime reported element_count float elements in the live output tensor;
        // the slice is copied before either the tensor or session can be released.
        Ok(unsafe { slice::from_raw_parts(data.cast::<f32>(), element_count) }.to_vec())
    }
}

impl Drop for TensorGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: value was created/returned by this API and is released exactly once.
        unsafe { (self.api.ReleaseValue)(self.value.as_ptr()) };
    }
}

struct ShapeGuard<'a> {
    api: &'a OrtApi,
    info: NonNull<OrtTensorTypeAndShapeInfo>,
}

impl<'a> ShapeGuard<'a> {
    fn new(api: &'a OrtApi, info: *mut OrtTensorTypeAndShapeInfo) -> Result<Self, ProbeError> {
        Ok(Self {
            api,
            info: NonNull::new(info)
                .ok_or_else(|| ProbeError::new("GetTensorTypeAndShape returned null"))?,
        })
    }

    fn as_ptr(&self) -> *mut OrtTensorTypeAndShapeInfo {
        self.info.as_ptr()
    }
}

impl Drop for ShapeGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: info was created by this API and is released exactly once.
        unsafe { (self.api.ReleaseTensorTypeAndShapeInfo)(self.info.as_ptr()) };
    }
}

fn check_status(api: &OrtApi, status: OrtStatusPtr) -> Result<(), ProbeError> {
    let Some(status) = NonNull::new(status.0) else {
        return Ok(());
    };
    // SAFETY: status is a live error object returned by this API.
    let message_pointer = unsafe { (api.GetErrorMessage)(status.as_ptr()) };
    let message = if message_pointer.is_null() {
        "ONNX Runtime returned an error without a message".to_owned()
    } else {
        // SAFETY: the status owns a NUL-terminated message until ReleaseStatus.
        unsafe { CStr::from_ptr(message_pointer) }
            .to_string_lossy()
            .into_owned()
    };
    // SAFETY: status belongs to this API and is released exactly once.
    unsafe { (api.ReleaseStatus)(status.as_ptr()) };
    Err(ProbeError::new(message))
}
