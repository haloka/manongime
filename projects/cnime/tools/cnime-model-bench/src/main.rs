#![forbid(unsafe_code)]

use std::env;
use std::error::Error;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ime_model_api::{
    MAX_RANK_DEADLINE_MS, PoolIdentity, RankCandidate, RankDecision, RankRequest,
    WholeCandidatePool, decide_rank_response,
};
use ime_model_ort::{ModelIdentity, ModelPackagePaths, OrtRanker};
use ime_types::{CandidateId, ContextEpoch, ContextId, Generation};
use serde::Deserialize;
use serde_json::json;

#[derive(Debug)]
struct Arguments {
    runtime: PathBuf,
    model: PathBuf,
    config: PathBuf,
    vocab: PathBuf,
    data: PathBuf,
    output: PathBuf,
    variant: String,
    round: usize,
    warmup: usize,
    iterations: usize,
    seed: u64,
}

#[derive(Clone, Debug, Deserialize)]
struct DatasetCase {
    case_id: String,
    split: String,
    domain: String,
    context: String,
    pinyin: String,
    target: String,
    candidates: Vec<DatasetCandidate>,
}

#[derive(Clone, Debug, Deserialize)]
struct DatasetCandidate {
    term: String,
    stable_id: String,
    base_weight: f32,
}

struct PreparedCase {
    case_id: String,
    domain: String,
    target_id: CandidateId,
    request: RankRequest,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let arguments = parse_arguments()?;
    if arguments.warmup > 100_000
        || arguments.iterations == 0
        || arguments.iterations > 1_000_000
        || arguments.round == 0
    {
        return Err("invalid benchmark count".into());
    }
    fs::create_dir_all(&arguments.output)?;
    let cases = load_cases(&arguments.data)?;
    let load_started = Instant::now();
    let mut ranker = OrtRanker::load(
        &ModelPackagePaths {
            runtime: arguments.runtime.clone(),
            model: arguments.model.clone(),
            config: arguments.config.clone(),
            vocab: arguments.vocab.clone(),
        },
        ModelIdentity {
            model_id: format!("cnime/{}", arguments.variant),
            model_version: "0.1.0".to_owned(),
        },
        2,
    )?;
    let session_load_us = load_started.elapsed().as_micros();
    let first_started = Instant::now();
    let first = ranker.rank(&cases[0].request)?;
    let first_total_us = first_started.elapsed().as_micros();
    validate_response(&cases[0], &first)?;

    for index in 0..arguments.warmup {
        let case = &cases[index % cases.len()];
        validate_response(case, &ranker.rank(&case.request)?)?;
    }

    let raw_path = arguments.output.join("raw.tsv");
    let mut raw = BufWriter::new(File::create(&raw_path)?);
    writeln!(
        raw,
        "round\titeration\tcase_id\tdomain\tlatency_us\tinference_us\tcorrect\treciprocal_rank\ttimed_out"
    )?;
    let mut rng = Lcg::new(arguments.seed ^ arguments.round as u64);
    let mut order = (0..cases.len()).collect::<Vec<_>>();
    shuffle(&mut order, &mut rng);
    let mut latencies = Vec::with_capacity(arguments.iterations);
    let mut correct = 0_usize;
    let mut reciprocal_rank_sum = 0_f64;
    let mut timed_out = 0_usize;
    for iteration in 0..arguments.iterations {
        if iteration.is_multiple_of(cases.len()) {
            shuffle(&mut order, &mut rng);
        }
        let case = &cases[order[iteration % cases.len()]];
        let started = Instant::now();
        let response = ranker.rank(&case.request)?;
        let elapsed = started.elapsed();
        let (selected, reciprocal_rank) = validate_response(case, &response)?;
        let matched = selected == case.target_id;
        let timeout = elapsed > Duration::from_millis(u64::from(MAX_RANK_DEADLINE_MS));
        correct += usize::from(matched);
        reciprocal_rank_sum += reciprocal_rank;
        timed_out += usize::from(timeout);
        let latency_us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        latencies.push(latency_us);
        writeln!(
            raw,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.9}\t{}",
            arguments.round,
            iteration + 1,
            case.case_id,
            case.domain,
            latency_us,
            response.inference_us(),
            matched,
            reciprocal_rank,
            timeout
        )?;
    }
    raw.flush()?;
    latencies.sort_unstable();
    let summary = json!({
        "schema_version": 1,
        "variant": arguments.variant,
        "round": arguments.round,
        "case_count": cases.len(),
        "warmup": arguments.warmup,
        "iterations": arguments.iterations,
        "session_load_us": u64::try_from(session_load_us).unwrap_or(u64::MAX),
        "first_total_us": u64::try_from(first_total_us).unwrap_or(u64::MAX),
        "first_inference_us": first.inference_us(),
        "latency_us": {
            "p50": percentile(&latencies, 50),
            "p95": percentile(&latencies, 95),
            "p99": percentile(&latencies, 99),
            "max": latencies.last().copied().unwrap_or(0),
        },
        "quality": {
            "top1": correct as f64 / arguments.iterations as f64,
            "mrr": reciprocal_rank_sum / arguments.iterations as f64,
            "correct": correct,
        },
        "timed_out": timed_out,
        "timeout_rate": timed_out as f64 / arguments.iterations as f64,
        "raw": raw_path,
    });
    let summary_path = arguments.output.join("summary.json");
    fs::write(&summary_path, serde_json::to_vec_pretty(&summary)?)?;
    println!("{}", serde_json::to_string(&summary)?);
    Ok(())
}

fn parse_arguments() -> Result<Arguments, Box<dyn Error>> {
    let mut values = env::args_os().skip(1);
    let mut take = |name: &str| -> Result<PathBuf, Box<dyn Error>> {
        let flag = values.next().ok_or_else(|| format!("missing {name}"))?;
        if flag != name {
            return Err(format!("expected {name}, got {}", flag.to_string_lossy()).into());
        }
        Ok(PathBuf::from(
            values
                .next()
                .ok_or_else(|| format!("missing value for {name}"))?,
        ))
    };
    let runtime = take("--runtime")?;
    let model = take("--model")?;
    let config = take("--config")?;
    let vocab = take("--vocab")?;
    let data = take("--data")?;
    let output = take("--output")?;
    let variant = take("--variant")?
        .to_str()
        .ok_or("variant must be UTF-8")?
        .to_owned();
    let round = parse_usize(take("--round")?, "round")?;
    let warmup = parse_usize(take("--warmup")?, "warmup")?;
    let iterations = parse_usize(take("--iterations")?, "iterations")?;
    let seed = take("--seed")?
        .to_str()
        .ok_or("seed must be UTF-8")?
        .parse()?;
    if values.next().is_some() {
        return Err("unexpected trailing argument".into());
    }
    Ok(Arguments {
        runtime,
        model,
        config,
        vocab,
        data,
        output,
        variant,
        round,
        warmup,
        iterations,
        seed,
    })
}

fn parse_usize(value: PathBuf, label: &str) -> Result<usize, Box<dyn Error>> {
    Ok(value
        .to_str()
        .ok_or_else(|| format!("{label} must be UTF-8"))?
        .parse()?)
}

fn load_cases(path: &Path) -> Result<Vec<PreparedCase>, Box<dyn Error>> {
    let mut cases = Vec::new();
    for (index, line) in BufReader::new(File::open(path)?).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let value: DatasetCase = serde_json::from_str(&line)?;
        if value.split != "test" {
            continue;
        }
        let mut candidates = Vec::with_capacity(value.candidates.len());
        let mut target_id = None;
        let input_bytes = value.pinyin.bytes().filter(u8::is_ascii_lowercase).count();
        for (base_rank, candidate) in value.candidates.into_iter().enumerate() {
            let stable_id = CandidateId(u64::from_str_radix(&candidate.stable_id, 16)?);
            if candidate.term == value.target {
                target_id = Some(stable_id);
            }
            candidates.push(RankCandidate::new(
                stable_id,
                candidate.term,
                candidate.base_weight,
                u8::try_from(base_rank)?,
                input_bytes,
            )?);
        }
        let pool = WholeCandidatePool::new(
            PoolIdentity {
                context_id: ContextId(u64::try_from(index)?.saturating_add(1)),
                context_epoch: ContextEpoch(1),
                generation: Generation(1),
                pool_revision: 1,
            },
            value.pinyin.clone(),
            input_bytes,
            value.pinyin.split_ascii_whitespace().count(),
            candidates,
        )?;
        cases.push(PreparedCase {
            case_id: value.case_id,
            domain: value.domain,
            target_id: target_id.ok_or("target outside candidate pool")?,
            request: RankRequest::from_pool(
                u64::try_from(index)?.saturating_add(1),
                &pool,
                value.context,
                MAX_RANK_DEADLINE_MS,
            )?,
        });
    }
    if cases.is_empty() {
        return Err("dataset has no test cases".into());
    }
    Ok(cases)
}

fn validate_response(
    case: &PreparedCase,
    response: &ime_model_api::RankResponse,
) -> Result<(CandidateId, f64), Box<dyn Error>> {
    let decision = decide_rank_response(
        &case.request,
        response,
        Duration::from_micros(response.inference_us()),
        false,
    );
    let RankDecision::Apply(selected) = decision else {
        return Err(format!("model response rejected: {decision:?}").into());
    };
    let mut scores = response.scores().to_vec();
    scores.sort_by(|left, right| {
        right.score.total_cmp(&left.score).then_with(|| {
            base_rank(&case.request, left.stable_id).cmp(&base_rank(&case.request, right.stable_id))
        })
    });
    let rank = scores
        .iter()
        .position(|score| score.stable_id == case.target_id)
        .ok_or("target omitted from model output")?
        + 1;
    Ok((selected, 1.0 / rank as f64))
}

fn base_rank(request: &RankRequest, id: CandidateId) -> usize {
    request
        .candidates()
        .iter()
        .position(|candidate| candidate.stable_id() == id)
        .unwrap_or(usize::MAX)
}

fn percentile(values: &[u64], percentile: usize) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let numerator = percentile.saturating_mul(values.len());
    let index = numerator
        .div_ceil(100)
        .saturating_sub(1)
        .min(values.len() - 1);
    values[index]
}

#[derive(Clone, Copy)]
struct Lcg(u64);

impl Lcg {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }
}

fn shuffle(values: &mut [usize], rng: &mut Lcg) {
    for index in (1..values.len()).rev() {
        let upper = u64::try_from(index + 1).unwrap_or(u64::MAX);
        let target = usize::try_from(rng.next() % upper).unwrap_or(0);
        values.swap(index, target);
    }
}
