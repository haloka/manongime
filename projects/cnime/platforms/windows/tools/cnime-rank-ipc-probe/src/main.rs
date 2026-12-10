#![forbid(unsafe_code)]

use std::error::Error;
use std::time::{Duration, Instant};

use ime_ipc_protocol::{
    CAPABILITY_HEALTH, CAPABILITY_RANK, Frame, Hello, HelloAck, MAX_FRAME_BYTES, MessageKind,
    PROTOCOL_MINOR, RankCandidatePayload, RankRequestPayload, RankResponsePayload,
};
use ime_ipc_windows::PipeClient;
use serde_json::json;

const PROBE_BUILD_ID: [u8; 16] = *b"CNIME-M05-RANK01";

fn main() {
    if let Err(error) = run() {
        eprintln!("cnime-rank-ipc-probe error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let options = Options::parse(std::env::args().skip(1))?;
    let client = PipeClient::connect_current_user(options.connect_timeout)?;
    let endpoint = client.endpoint().clone();
    let hello = Hello {
        max_frame_bytes: MAX_FRAME_BYTES as u32,
        capabilities: CAPABILITY_HEALTH | CAPABILITY_RANK,
        process_id: std::process::id(),
        session_id: endpoint.session_id,
        build_id: PROBE_BUILD_ID,
    };
    let hello_frame = Frame::new(MessageKind::Hello, hello.encode()?.to_vec(), 0, 0, 0, 0)?;
    client.write_frame(&hello_frame, options.io_timeout)?;
    let ack_frame = client.read_frame(options.io_timeout)?;
    if ack_frame.header.kind != MessageKind::HelloAck || ack_frame.header.request_id != 0 {
        return Err("invalid HelloAck frame header".into());
    }
    let ack = HelloAck::decode(&ack_frame.payload)?;
    if ack.status != 0
        || ack.selected_minor > PROTOCOL_MINOR
        || ack.session_nonce == 0
        || ack.session_nonce != ack_frame.header.session_nonce
        || ack.process_id != client.server().process_id
        || ack.session_id != endpoint.session_id
        || ack.capabilities & CAPABILITY_RANK == 0
    {
        return Err("rank capability negotiation failed".into());
    }

    let mut samples = Vec::with_capacity(usize::try_from(options.count)?);
    let mut technology = 0_u32;
    let mut finance = 0_u32;
    for request_id in 1..=u64::from(options.count) {
        let (context, expected) = if request_id.is_multiple_of(2) {
            finance = finance.saturating_add(1);
            ("公司账户需要", "现金")
        } else {
            technology = technology.saturating_add(1);
            ("这个系统使用", "先进")
        };
        let payload = RankRequestPayload {
            context_epoch: 2,
            pool_revision: 3,
            deadline_ms: 45,
            syllable_count: 2,
            normalized_pinyin: "xian jin".to_owned(),
            left_context: context.to_owned(),
            candidates: vec![
                RankCandidatePayload {
                    stable_id: 1,
                    text: "现金".to_owned(),
                    base_score: 300.0,
                    base_rank: 0,
                    consumed_input_bytes: 7,
                },
                RankCandidatePayload {
                    stable_id: 2,
                    text: "先进".to_owned(),
                    base_score: 200.0,
                    base_rank: 1,
                    consumed_input_bytes: 7,
                },
                RankCandidatePayload {
                    stable_id: 3,
                    text: "现今".to_owned(),
                    base_score: 100.0,
                    base_rank: 2,
                    consumed_input_bytes: 7,
                },
                RankCandidatePayload {
                    stable_id: 4,
                    text: "陷进".to_owned(),
                    base_score: 50.0,
                    base_rank: 3,
                    consumed_input_bytes: 7,
                },
                RankCandidatePayload {
                    stable_id: 5,
                    text: "献金".to_owned(),
                    base_score: 25.0,
                    base_rank: 4,
                    consumed_input_bytes: 7,
                },
            ],
        };
        let request = Frame::new(
            MessageKind::RankRequest,
            payload.encode()?,
            ack.session_nonce,
            request_id,
            1,
            request_id,
        )?;
        let started = Instant::now();
        client.write_frame(&request, options.io_timeout)?;
        let response = client.read_frame(options.io_timeout)?;
        let elapsed = started.elapsed();
        if response.header.kind != MessageKind::RankResponse
            || response.header.session_nonce != ack.session_nonce
            || response.header.request_id != request_id
            || response.header.context_id != 1
            || response.header.generation != request_id
        {
            return Err(format!("invalid RankResponse header for request {request_id}").into());
        }
        let response = RankResponsePayload::decode(&response.payload)?;
        if response.context_epoch != 2
            || response.pool_revision != 3
            || response.model_id != "cnime/transformer-int8"
            || response.model_version != "0.1.1"
            || response.scores.len() != 5
        {
            return Err(format!("invalid RankResponse payload for request {request_id}").into());
        }
        let selected_id = response
            .scores
            .iter()
            .max_by(|left, right| left.score.total_cmp(&right.score))
            .map(|score| score.stable_id)
            .ok_or("empty RankResponse")?;
        let selected = match selected_id {
            1 => "现金",
            2 => "先进",
            3 => "现今",
            4 => "陷进",
            5 => "献金",
            _ => return Err(format!("unknown candidate ID {selected_id}").into()),
        };
        if selected != expected || elapsed > Duration::from_millis(45) {
            return Err(format!(
                "rank request {request_id} selected {selected} instead of {expected} or exceeded 45 ms"
            )
            .into());
        }
        samples.push(u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX));
    }

    let cancel = Frame::new(
        MessageKind::Cancel,
        Vec::new(),
        ack.session_nonce,
        u64::from(options.count).saturating_add(1),
        0,
        0,
    )?;
    client.write_frame(&cancel, options.io_timeout)?;

    samples.sort_unstable();
    println!(
        "{}",
        serde_json::to_string(&json!({
            "schema_version": 1,
            "status": "passed",
            "count": options.count,
            "technology": technology,
            "finance": finance,
            "latency_us": {
                "p50": percentile(&samples, 50),
                "p95": percentile(&samples, 95),
                "p99": percentile(&samples, 99),
                "max": samples.last().copied().unwrap_or(0),
            },
            "session_id": endpoint.session_id,
            "pipe": endpoint.pipe_name,
        }))?
    );
    Ok(())
}

fn percentile(samples: &[u64], percentile: usize) -> u64 {
    if samples.is_empty() {
        return 0;
    }
    let index = (samples.len() * percentile)
        .div_ceil(100)
        .saturating_sub(1)
        .min(samples.len() - 1);
    samples[index]
}

struct Options {
    count: u32,
    connect_timeout: Duration,
    io_timeout: Duration,
}

impl Options {
    fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Self, Box<dyn Error>> {
        let mut options = Self {
            count: 100,
            connect_timeout: Duration::from_millis(500),
            io_timeout: Duration::from_millis(100),
        };
        while let Some(argument) = arguments.next() {
            let value = arguments
                .next()
                .ok_or_else(|| format!("missing value for {argument}"))?;
            match argument.as_str() {
                "--count" => options.count = value.parse()?,
                "--connect-timeout-ms" => {
                    options.connect_timeout = Duration::from_millis(value.parse()?)
                }
                "--io-timeout-ms" => options.io_timeout = Duration::from_millis(value.parse()?),
                _ => return Err(format!("unknown argument: {argument}").into()),
            }
        }
        if options.count == 0 || options.count > 10_000 {
            return Err("--count must be in 1..=10000".into());
        }
        Ok(options)
    }
}
