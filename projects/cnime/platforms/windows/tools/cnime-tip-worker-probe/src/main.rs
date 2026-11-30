use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ime_ipc_protocol::DecodeStatus;
use ime_model_api::{
    MAX_RANK_DEADLINE_MS, PoolIdentity, RankCandidate, RankDecision, RankRequest,
    WholeCandidatePool, decide_rank_response,
};
use ime_tip_windows::ipc_worker::{
    EngineDecodeRequest, HEALTH_DEADLINE, NoopNotifier, NoopObserver, StopDisposition,
    TipIpcWorker, WorkerConfig, WorkerFailure, WorkerResult, WorkerResultStatus,
};
use ime_types::{CandidateId, ContextEpoch, ContextId, Generation};

fn main() {
    if let Err(error) = run() {
        eprintln!("cnime-tip-worker-probe error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let options = Options::parse(std::env::args().skip(1))?;
    let worker_config = WorkerConfig {
        endpoint_scope: options.endpoint_scope.clone(),
        ..WorkerConfig::default()
    };
    let mut worker = TipIpcWorker::start_with_config(
        Arc::new(NoopNotifier),
        Arc::new(NoopObserver),
        worker_config,
    )?;
    let mut end_to_end_samples = Vec::with_capacity(options.count as usize);
    let mut wire_samples = Vec::with_capacity(options.count as usize);
    let mut observed_failure = None;
    let mut observed_sequence = Vec::with_capacity(options.count as usize);
    let mut observed_engine_generation: Option<(u64, Option<[u8; 32]>)> = None;
    let mut final_decode_candidate_count = 0_usize;
    let mut final_decode_contains_expected = false;
    let mut context_preview_count = 0;
    let mut late_decode_count = 0;
    let preflight_health = if options.preflight_health {
        let token = u64::MAX;
        let started = Instant::now();
        worker.try_send_health_with_deadline(token, started + HEALTH_DEADLINE)?;
        let result = wait_for_token(&worker, token, options.result_timeout)?;
        let elapsed = started.elapsed();
        match result.status {
            WorkerResultStatus::HealthAck { round_trip }
                if result.is_fresh()
                    && result.connection_epoch != 0
                    && result.session_nonce != 0
                    && result.request_id != 0 =>
            {
                Some(PreflightHealth {
                    end_to_end_us: elapsed.as_micros(),
                    wire_us: round_trip.as_micros(),
                })
            }
            status => {
                return Err(format!(
                    "preflight health returned {status:?} without fresh connection metadata"
                )
                .into());
            }
        }
    } else {
        None
    };

    for token in 1..=u64::from(options.count) {
        if options.gate_before_token == Some(token) {
            wait_for_gate(
                options
                    .gate_file
                    .as_deref()
                    .ok_or("gate token requires a gate file")?,
                options.gate_ready_file.as_deref(),
                options.result_timeout,
            )?;
        }
        thread::sleep(options.expectation.delay_before(token));
        let started = Instant::now();
        let expected_status = options.expectation.expected(token);
        let mut rank_request = None;
        let mut decode_request = None;
        match expected_status {
            ExpectedStatus::Rank => {
                let request = make_rank_request(token)?;
                worker.try_send_rank(token, request.clone())?;
                rank_request = Some(request);
            }
            ExpectedStatus::Decode => {
                let expected_engine_generation_id = observed_engine_generation
                    .and_then(|(_, engine_generation_id)| engine_generation_id);
                let request = make_decode_request(
                    token,
                    expected_engine_generation_id,
                    options.pinyin.as_deref(),
                )?;
                let request = if options.interactive {
                    request.for_interactive_completion()
                } else {
                    request
                };
                worker.try_send_decode(token, request.clone())?;
                decode_request = Some(request);
            }
            _ => {
                worker.try_send_health_with_deadline(token, started + HEALTH_DEADLINE)?;
            }
        }
        let result = wait_for_token(&worker, token, options.result_timeout)?;
        let elapsed = started.elapsed();
        match (expected_status, &result.status) {
            (ExpectedStatus::Health, WorkerResultStatus::HealthAck { round_trip }) => {
                if !result.is_fresh()
                    || result.connection_epoch == 0
                    || result.session_nonce == 0
                    || result.request_id == 0
                {
                    return Err(format!("health result {token} failed freshness metadata").into());
                }
                observed_sequence.push("health");
                end_to_end_samples.push(elapsed.as_micros());
                wire_samples.push(round_trip.as_micros());
            }
            (
                ExpectedStatus::Rank,
                WorkerResultStatus::Ranked {
                    response,
                    engine_generation_id,
                    round_trip,
                },
            ) => {
                if observed_engine_generation.is_some_and(|(epoch, observed)| {
                    epoch == result.connection_epoch && observed != *engine_generation_id
                }) {
                    return Err("engine generation changed inside one IPC session".into());
                }
                observed_engine_generation = Some((result.connection_epoch, *engine_generation_id));
                let request = rank_request
                    .as_ref()
                    .ok_or("rank result has no matching request")?;
                let expected_id = if token.is_multiple_of(2) {
                    CandidateId(1)
                } else {
                    CandidateId(2)
                };
                if !result.is_fresh()
                    || result.connection_epoch == 0
                    || result.session_nonce == 0
                    || result.request_id == 0
                    || decide_rank_response(request, response, *round_trip, false)
                        != RankDecision::Apply(expected_id)
                {
                    return Err(format!("rank result {token} failed validation").into());
                }
                observed_sequence.push("rank");
                end_to_end_samples.push(elapsed.as_micros());
                wire_samples.push(round_trip.as_micros());
            }
            (
                ExpectedStatus::Decode,
                WorkerResultStatus::Decoded {
                    response,
                    round_trip,
                },
            ) => {
                let request = decode_request
                    .as_ref()
                    .ok_or("decode result has no matching request")?;
                if observed_engine_generation.is_some_and(|(epoch, observed)| {
                    epoch == result.connection_epoch
                        && observed != Some(response.engine_generation_id)
                }) {
                    return Err("decode engine generation changed inside one IPC session".into());
                }
                if !result.is_fresh()
                    || result.connection_epoch == 0
                    || result.session_nonce == 0
                    || result.request_id == 0
                    || response.context_epoch != request.context_epoch().0
                    || (!options.interactive
                        && response.elapsed_us > u64::from(request.deadline_ms()) * 1_000)
                    || response.status == DecodeStatus::GenerationUnavailable
                {
                    return Err(format!("decode result {token} failed validation").into());
                }
                if response.elapsed_us > 45_000 || elapsed > Duration::from_millis(45) {
                    late_decode_count += 1;
                }
                if response.status == DecodeStatus::Ready
                    && (response.candidates.is_empty()
                        || response.candidates.iter().any(|candidate| {
                            usize::from(candidate.consumed_input_bytes) > request.raw_pinyin().len()
                        }))
                {
                    return Err(format!("decode result {token} has invalid candidates").into());
                }
                if token == u64::from(options.count) {
                    final_decode_candidate_count = response.candidates.len();
                    final_decode_contains_expected = response
                        .candidates
                        .iter()
                        .any(|candidate| candidate.text == options.expected_candidate);
                    if response.status != DecodeStatus::Ready
                        || request.raw_pinyin() != options.pinyin.as_deref().unwrap_or("nihao")
                        || !final_decode_contains_expected
                    {
                        return Err(format!(
                            "final incremental Decode did not return {}",
                            options.expected_candidate
                        )
                        .into());
                    }
                    if options.context_preview {
                        if response.context_rank_ticket == 0 {
                            return Err("missing preview ticket".into());
                        }
                        worker.try_send_context_preview(
                            u64::MAX - 1,
                            request.clone(),
                            response.context_rank_ticket,
                            response.engine_generation_id,
                        )?;
                        let preview =
                            wait_for_token(&worker, u64::MAX - 1, options.result_timeout)?;
                        if let WorkerResultStatus::ContextPreview { response } = preview.status
                            && response.status == ime_ipc_protocol::ContextRankStatus::Ready
                        {
                            context_preview_count = response.result.candidates.len();
                        } else {
                            return Err("TIP worker did not return the real context preview".into());
                        }
                    }
                }
                observed_engine_generation =
                    Some((result.connection_epoch, Some(response.engine_generation_id)));
                observed_sequence.push(match response.status {
                    DecodeStatus::Ready => "decode",
                    DecodeStatus::NoCandidates => "no_candidates",
                    DecodeStatus::GenerationUnavailable => unreachable!(),
                });
                end_to_end_samples.push(elapsed.as_micros());
                wire_samples.push(round_trip.as_micros());
            }
            (ExpectedStatus::Unavailable, WorkerResultStatus::Failed(failure))
                if is_unavailable(*failure) =>
            {
                observed_failure = Some(*failure);
                observed_sequence.push(failure_name(*failure));
                end_to_end_samples.push(elapsed.as_micros());
            }
            (ExpectedStatus::Protocol, WorkerResultStatus::Failed(WorkerFailure::Protocol)) => {
                observed_failure = Some(WorkerFailure::Protocol);
                observed_sequence.push("protocol");
                end_to_end_samples.push(elapsed.as_micros());
            }
            (
                ExpectedStatus::CircuitOpen,
                WorkerResultStatus::Failed(WorkerFailure::CircuitOpen),
            ) => {
                observed_failure = Some(WorkerFailure::CircuitOpen);
                observed_sequence.push("circuit_open");
                end_to_end_samples.push(elapsed.as_micros());
            }
            (expected, actual) => {
                return Err(
                    format!("token {token} returned {actual:?}, expected {expected:?}").into(),
                );
            }
        }
    }

    if options.context_preview {
        eprintln!("context_preview_candidates={context_preview_count}");
    }
    let stop = worker.stop();
    if stop.disposition != StopDisposition::Joined
        || stop.elapsed > ime_tip_windows::ipc_worker::STOP_BUDGET
        || stop.snapshot.running
        || stop.snapshot.connected
        || stop.snapshot.queue_depth != 0
        || stop.snapshot.result_depth != 0
        || stop.snapshot.active_requests != 0
        || stop.snapshot.panicked
    {
        return Err(format!("worker did not stop cleanly: {stop:?}").into());
    }

    end_to_end_samples.sort_unstable();
    wire_samples.sort_unstable();
    println!(
        "{{\"status\":\"passed\",\"expectation\":\"{}\",\"count\":{},\"preflight_health\":{},\"preflight_health_end_to_end_us\":{},\"preflight_health_wire_us\":{},\"sequence\":\"{}\",\"end_to_end_p50_us\":{},\"end_to_end_p95_us\":{},\"end_to_end_p99_us\":{},\"end_to_end_max_us\":{},\"wire_p95_us\":{},\"wire_max_us\":{},\"stop_us\":{},\"completed_requests\":{},\"failure\":\"{}\",\"protocol_failures\":{},\"negotiated_protocol_minor\":{},\"minor_fallbacks\":{},\"engine_generation\":\"{}\",\"decode_candidate_count\":{},\"decode_contains_expected\":{},\"interactive_completion\":{},\"late_decode_count\":{},\"latency_passed\":{}}}",
        options.expectation.as_str(),
        options.count,
        preflight_health.is_some(),
        preflight_health.map_or(0, |health| health.end_to_end_us),
        preflight_health.map_or(0, |health| health.wire_us),
        observed_sequence.join(","),
        percentile(&end_to_end_samples, 50),
        percentile(&end_to_end_samples, 95),
        percentile(&end_to_end_samples, 99),
        end_to_end_samples.last().copied().unwrap_or_default(),
        percentile(&wire_samples, 95),
        wire_samples.last().copied().unwrap_or_default(),
        stop.elapsed.as_micros(),
        stop.snapshot.completed_requests,
        observed_failure.map_or("none", failure_name),
        stop.snapshot.protocol_failures,
        stop.snapshot
            .last_negotiated_protocol_minor
            .map_or_else(|| "null".to_owned(), |minor| minor.to_string()),
        stop.snapshot.minor_fallbacks,
        observed_engine_generation
            .and_then(|(_, generation)| generation)
            .map_or_else(
                || "none".to_owned(),
                |generation| {
                    generation
                        .iter()
                        .map(|byte| format!("{byte:02X}"))
                        .collect()
                }
            ),
        final_decode_candidate_count,
        final_decode_contains_expected,
        options.interactive,
        late_decode_count,
        late_decode_count == 0,
    );
    for (index, elapsed) in end_to_end_samples.into_iter().enumerate() {
        println!("sample\t{}\t{}", index + 1, elapsed);
    }
    if options.interactive {
        println!(
            "interactive_completion\tlate_decode_count={late_decode_count}\tlatency_passed={}",
            late_decode_count == 0
        );
    }
    Ok(())
}

fn make_rank_request(token: u64) -> Result<RankRequest, Box<dyn Error>> {
    let pool = WholeCandidatePool::new(
        PoolIdentity {
            context_id: ContextId(1),
            context_epoch: ContextEpoch(2),
            generation: Generation(token),
            pool_revision: token,
        },
        "xian jin",
        7,
        2,
        vec![
            RankCandidate::new(CandidateId(1), "现金", 300.0, 0, 7)?,
            RankCandidate::new(CandidateId(2), "先进", 200.0, 1, 7)?,
            RankCandidate::new(CandidateId(3), "现今", 100.0, 2, 7)?,
        ],
    )?;
    RankRequest::from_pool(
        token,
        &pool,
        if token.is_multiple_of(2) {
            "公司账户需要"
        } else {
            "这个系统使用"
        },
        MAX_RANK_DEADLINE_MS,
    )
    .map_err(Into::into)
}

fn make_decode_request(
    token: u64,
    expected_engine_generation_id: Option<[u8; 32]>,
    pinyin: Option<&str>,
) -> Result<EngineDecodeRequest, Box<dyn Error>> {
    let raw_pinyin = if let Some(pinyin) = pinyin {
        &pinyin[..(token as usize).min(pinyin.len())]
    } else {
        match token {
            1 => "n",
            2 => "ni",
            3 => "nih",
            4 => "niha",
            _ => "nihao",
        }
    };
    EngineDecodeRequest::product_default(
        ContextId(1),
        ContextEpoch(2),
        Generation(token),
        raw_pinyin,
        if pinyin.is_some() {
            ""
        } else {
            "这个系统使用"
        },
        "",
        expected_engine_generation_id,
    )
    .map_err(Into::into)
}

fn wait_for_gate(
    path: &Path,
    ready_path: Option<&Path>,
    timeout: Duration,
) -> Result<(), Box<dyn Error>> {
    if let Some(ready_path) = ready_path {
        fs::write(ready_path, [])?;
    }
    let deadline = Instant::now() + timeout;
    while !path.is_file() {
        if Instant::now() >= deadline {
            return Err(format!("gate file did not appear: {}", path.display()).into());
        }
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

fn wait_for_token(
    worker: &TipIpcWorker,
    token: u64,
    timeout: Duration,
) -> Result<WorkerResult, Box<dyn Error>> {
    let deadline = Instant::now() + timeout;
    loop {
        for result in worker.take_results() {
            if result.token == token {
                return Ok(result);
            }
        }
        if Instant::now() >= deadline {
            return Err(format!("worker result {token} timed out").into());
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn percentile(samples: &[u128], percentile: usize) -> u128 {
    if samples.is_empty() {
        return 0;
    }
    let index = (samples.len() - 1)
        .saturating_mul(percentile)
        .div_ceil(100)
        .min(samples.len() - 1);
    samples[index]
}

#[derive(Clone, Copy, Debug)]
enum Expectation {
    Health,
    Rank,
    Decode,
    RankThenUnavailable,
    Unavailable,
    Protocol,
    HealthThenUnavailable,
    HealthThenProtocol,
    UnavailableThenHealth,
    ProtocolFuse,
    ProtocolFuseThenHealth,
}

impl Expectation {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Health => "health",
            Self::Rank => "rank",
            Self::Decode => "decode",
            Self::RankThenUnavailable => "rank-then-unavailable",
            Self::Unavailable => "unavailable",
            Self::Protocol => "protocol",
            Self::HealthThenUnavailable => "health-then-unavailable",
            Self::HealthThenProtocol => "health-then-protocol",
            Self::UnavailableThenHealth => "unavailable-then-health",
            Self::ProtocolFuse => "protocol-fuse",
            Self::ProtocolFuseThenHealth => "protocol-fuse-then-health",
        }
    }

    const fn expected(self, token: u64) -> ExpectedStatus {
        match (self, token) {
            (Self::Health, _) => ExpectedStatus::Health,
            (Self::Rank, _) => ExpectedStatus::Rank,
            (Self::Decode, _) => ExpectedStatus::Decode,
            (Self::RankThenUnavailable, 1) => ExpectedStatus::Rank,
            (Self::RankThenUnavailable, _) => ExpectedStatus::Unavailable,
            (Self::Unavailable, _) => ExpectedStatus::Unavailable,
            (Self::Protocol, _) => ExpectedStatus::Protocol,
            (Self::HealthThenUnavailable, 1) | (Self::HealthThenProtocol, 1) => {
                ExpectedStatus::Health
            }
            (Self::HealthThenUnavailable, _) => ExpectedStatus::Unavailable,
            (Self::HealthThenProtocol, _) => ExpectedStatus::Protocol,
            (Self::UnavailableThenHealth, 1) => ExpectedStatus::Unavailable,
            (Self::UnavailableThenHealth, _) => ExpectedStatus::Health,
            (Self::ProtocolFuse | Self::ProtocolFuseThenHealth, 1..=3) => ExpectedStatus::Protocol,
            (Self::ProtocolFuse | Self::ProtocolFuseThenHealth, 4) => ExpectedStatus::CircuitOpen,
            (Self::ProtocolFuse, _) => ExpectedStatus::CircuitOpen,
            (Self::ProtocolFuseThenHealth, _) => ExpectedStatus::Health,
        }
    }

    const fn delay_before(self, token: u64) -> Duration {
        match (self, token) {
            (Self::UnavailableThenHealth, 2) => Duration::from_millis(500),
            (Self::ProtocolFuse | Self::ProtocolFuseThenHealth, 2) => Duration::from_millis(300),
            (Self::ProtocolFuse | Self::ProtocolFuseThenHealth, 3) => Duration::from_millis(1_100),
            (Self::ProtocolFuseThenHealth, 5) => Duration::from_millis(1_000),
            _ => Duration::ZERO,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum ExpectedStatus {
    Health,
    Rank,
    Decode,
    Unavailable,
    Protocol,
    CircuitOpen,
}

const fn is_unavailable(failure: WorkerFailure) -> bool {
    matches!(
        failure,
        WorkerFailure::ServiceUnavailable | WorkerFailure::DeadlineExpired | WorkerFailure::Backoff
    )
}

const fn failure_name(failure: WorkerFailure) -> &'static str {
    match failure {
        WorkerFailure::DeadlineExpired => "deadline_expired",
        WorkerFailure::ServiceUnavailable => "service_unavailable",
        WorkerFailure::Backoff => "backoff",
        WorkerFailure::Protocol => "protocol",
        WorkerFailure::CircuitOpen => "circuit_open",
    }
}

struct Options {
    interactive: bool,
    pinyin: Option<String>,
    expected_candidate: String,
    context_preview: bool,
    count: u32,
    result_timeout: Duration,
    expectation: Expectation,
    preflight_health: bool,
    gate_before_token: Option<u64>,
    gate_file: Option<PathBuf>,
    gate_ready_file: Option<PathBuf>,
    endpoint_scope: Option<String>,
}

impl Options {
    fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Self, Box<dyn Error>> {
        let mut options = Self {
            interactive: false,
            pinyin: None,
            expected_candidate: "你好".to_owned(),
            context_preview: false,
            count: 100,
            result_timeout: Duration::from_millis(500),
            expectation: Expectation::Health,
            preflight_health: false,
            gate_before_token: None,
            gate_file: None,
            gate_ready_file: None,
            endpoint_scope: None,
        };
        while let Some(argument) = arguments.next() {
            let value = arguments
                .next()
                .ok_or_else(|| format!("missing value for {argument}"))?;
            match argument.as_str() {
                "--interactive" => options.interactive = value.parse()?,
                "--pinyin" => options.pinyin = Some(value),
                "--expected-candidate" => options.expected_candidate = value,
                "--count" => options.count = value.parse()?,
                "--context-preview" => options.context_preview = value.parse()?,
                "--result-timeout-ms" => {
                    options.result_timeout = Duration::from_millis(value.parse()?)
                }
                "--expect" => {
                    options.expectation = match value.as_str() {
                        "health" => Expectation::Health,
                        "rank" => Expectation::Rank,
                        "decode" => Expectation::Decode,
                        "rank-then-unavailable" => Expectation::RankThenUnavailable,
                        "unavailable" => Expectation::Unavailable,
                        "protocol" => Expectation::Protocol,
                        "health-then-unavailable" => Expectation::HealthThenUnavailable,
                        "health-then-protocol" => Expectation::HealthThenProtocol,
                        "unavailable-then-health" => Expectation::UnavailableThenHealth,
                        "protocol-fuse" => Expectation::ProtocolFuse,
                        "protocol-fuse-then-health" => Expectation::ProtocolFuseThenHealth,
                        _ => return Err(format!("unknown expectation: {value}").into()),
                    }
                }
                "--preflight-health" => {
                    options.preflight_health = match value.as_str() {
                        "true" => true,
                        "false" => false,
                        _ => return Err("--preflight-health must be true or false".into()),
                    }
                }
                "--gate-before-token" => options.gate_before_token = Some(value.parse()?),
                "--gate-file" => options.gate_file = Some(PathBuf::from(value)),
                "--gate-ready-file" => options.gate_ready_file = Some(PathBuf::from(value)),
                "--test-endpoint-scope" => options.endpoint_scope = Some(value),
                _ => return Err(format!("unknown argument: {argument}").into()),
            }
        }
        if options.count == 0 {
            return Err("--count must be positive".into());
        }
        if options.pinyin.as_ref().is_some_and(|pinyin| {
            pinyin.is_empty()
                || pinyin.len() > ime_ipc_protocol::MAX_DECODE_PINYIN_BYTES
                || !pinyin.bytes().all(|b| b.is_ascii_lowercase())
        }) {
            return Err("--pinyin must be bounded lowercase ASCII".into());
        }
        if options
            .endpoint_scope
            .as_ref()
            .is_some_and(|scope| scope.is_empty() || scope.len() > 128)
        {
            return Err("--test-endpoint-scope must contain 1..=128 UTF-8 bytes".into());
        }
        let valid_count = match options.expectation {
            Expectation::Health | Expectation::Rank => true,
            Expectation::Decode => {
                options.count as usize == options.pinyin.as_ref().map_or(5, String::len)
            }
            Expectation::RankThenUnavailable => options.count == 2,
            Expectation::Unavailable | Expectation::Protocol => options.count == 1,
            Expectation::HealthThenUnavailable
            | Expectation::HealthThenProtocol
            | Expectation::UnavailableThenHealth => options.count == 2,
            Expectation::ProtocolFuse => options.count == 4,
            Expectation::ProtocolFuseThenHealth => options.count == 5,
        };
        if !valid_count {
            return Err(format!(
                "--expect {} does not accept --count {}",
                options.expectation.as_str(),
                options.count
            )
            .into());
        }
        match (&options.gate_before_token, &options.gate_file) {
            (Some(token), Some(_)) if (1..=u64::from(options.count)).contains(token) => {}
            (None, None) if options.gate_ready_file.is_none() => {}
            (Some(_), Some(_)) => {
                return Err("--gate-before-token must be within --count".into());
            }
            _ => return Err("--gate-before-token and --gate-file must be used together".into()),
        }
        Ok(options)
    }
}

#[derive(Clone, Copy, Debug)]
struct PreflightHealth {
    end_to_end_us: u128,
    wire_us: u128,
}
