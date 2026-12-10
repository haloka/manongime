use crate::binary::{
    ORDER_MAGIC, SentenceReader, VERSION, read_u32, read_u64, write_u32, write_u64,
};
use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::time::Instant;

const DISTILLATION_MAGIC: &[u8; 8] = b"CNIMEDS1";

#[derive(Debug)]
pub(crate) struct Record {
    pub(crate) context: [u32; 4],
    pub(crate) successors: Vec<(u32, u32)>,
}

#[derive(Debug)]
pub(crate) struct Section {
    pub(crate) order: usize,
    pub(crate) records: Vec<Record>,
}

#[derive(Clone, Copy, Debug)]
enum Strategy {
    Highest,
    BackoffUnion,
    Interpolated,
}

impl Strategy {
    fn parse(value: &str) -> io::Result<Self> {
        match value {
            "highest" => Ok(Self::Highest),
            "backoff-union" => Ok(Self::BackoffUnion),
            "interpolated" => Ok(Self::Interpolated),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown evaluation strategy: {value}"),
            )),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Highest => "highest",
            Self::BackoffUnion => "backoff-union",
            Self::Interpolated => "interpolated",
        }
    }
}

pub fn run(
    model: &Path,
    encoded: &Path,
    output: &Path,
    maximum_order: usize,
    strategy: &str,
    order_weight: f64,
    candidate_limit: usize,
) -> io::Result<()> {
    if !(1..=5).contains(&maximum_order) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "maximum order must be 1..=5",
        ));
    }
    let strategy = Strategy::parse(strategy)?;
    if !order_weight.is_finite() || order_weight <= 0.0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "order weight must be finite and positive",
        ));
    }
    if !(3..=64).contains(&candidate_limit) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "candidate-k must be between 3 and 64",
        ));
    }
    let mut sections = Vec::new();
    for order in 1..=maximum_order {
        let path = model.join(format!("order-{order}.bin"));
        if !path.is_file() {
            break;
        }
        sections.push(read_section(&path)?);
    }
    if sections.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "model has no order sections",
        ));
    }

    let mut reader = SentenceReader::open(encoded)?;
    let mut cases = 0_u64;
    let mut covered = 0_u64;
    let mut top1 = 0_u64;
    let mut top3 = 0_u64;
    let mut top_candidate_limit = 0_u64;
    let mut reciprocal_rank = 0.0_f64;
    let mut backoff_counts = vec![0_u64; sections.len() + 1];

    while let Some(sentence) = reader.next_sentence()? {
        for position in 1..sentence.len() {
            let expected = sentence[position];
            if expected <= 2 {
                continue;
            }
            cases += 1;
            let (predictions, used_order) = predict(
                &sections,
                &sentence,
                position,
                strategy,
                order_weight,
                candidate_limit,
            );
            backoff_counts[used_order] += 1;
            if predictions.is_empty() {
                continue;
            }
            covered += 1;
            if let Some(rank) = predictions.iter().position(|token| *token == expected) {
                if rank == 0 {
                    top1 += 1;
                }
                if rank < 3 {
                    top3 += 1;
                    reciprocal_rank += 1.0 / (rank + 1) as f64;
                }
                top_candidate_limit += 1;
            }
        }
    }

    let denominator = cases.max(1) as f64;
    let mut writer = BufWriter::new(File::create(output)?);
    writeln!(writer, "{{")?;
    writeln!(writer, "  \"schema_version\": 1,")?;
    writeln!(writer, "  \"maximum_order\": {maximum_order},")?;
    writeln!(writer, "  \"strategy\": \"{}\",", strategy.label())?;
    writeln!(writer, "  \"order_weight\": {order_weight:.6},")?;
    writeln!(writer, "  \"cases\": {cases},")?;
    writeln!(
        writer,
        "  \"coverage\": {:.8},",
        covered as f64 / denominator
    )?;
    writeln!(
        writer,
        "  \"recall_at_1\": {:.8},",
        top1 as f64 / denominator
    )?;
    writeln!(
        writer,
        "  \"recall_at_3\": {:.8},",
        top3 as f64 / denominator
    )?;
    writeln!(writer, "  \"candidate_limit\": {candidate_limit},")?;
    writeln!(
        writer,
        "  \"recall_at_candidate_limit\": {:.8},",
        top_candidate_limit as f64 / denominator
    )?;
    writeln!(
        writer,
        "  \"mrr_at_3\": {:.8},",
        reciprocal_rank / denominator
    )?;
    writeln!(
        writer,
        "  \"prediction_order_counts\": [{}]",
        backoff_counts
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    )?;
    writeln!(writer, "}}")?;
    writer.flush()?;
    println!(
        "cases={cases} coverage={:.2}% recall@3={:.2}% recall@{candidate_limit}={:.2}% mrr@3={:.4}",
        covered as f64 * 100.0 / denominator,
        top3 as f64 * 100.0 / denominator,
        top_candidate_limit as f64 * 100.0 / denominator,
        reciprocal_rank / denominator
    );
    Ok(())
}

pub fn export_distillation(
    model: &Path,
    encoded: &Path,
    output: &Path,
    report: &Path,
    maximum_order: usize,
    top_k: usize,
    order_weight: f64,
    temperature: f64,
) -> io::Result<()> {
    if !(1..=5).contains(&maximum_order) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "maximum order must be 1..=5",
        ));
    }
    if !(1..=32).contains(&top_k) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "top-k must be between 1 and 32",
        ));
    }
    if !order_weight.is_finite() || order_weight <= 0.0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "order weight must be finite and positive",
        ));
    }
    if !temperature.is_finite() || temperature <= 0.0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "temperature must be finite and positive",
        ));
    }
    let mut sections = Vec::new();
    for order in 1..=maximum_order {
        let path = model.join(format!("order-{order}.bin"));
        if !path.is_file() {
            break;
        }
        sections.push(read_section(&path)?);
    }
    if sections.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "model has no order sections",
        ));
    }

    let mut count_reader = SentenceReader::open(encoded)?;
    let mut sentences = 0_u64;
    let mut positions = 0_u64;
    while let Some(sentence) = count_reader.next_sentence()? {
        if sentence.len() < 2 || sentence[0] != 1 || sentence.last() != Some(&2) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "encoded corpus contains invalid sentence boundaries",
            ));
        }
        sentences += 1;
        positions += sentence.len().saturating_sub(2) as u64;
    }

    let record_bytes = 4_u32 + top_k as u32 * 6;
    let mut writer = BufWriter::new(File::create(output)?);
    writer.write_all(DISTILLATION_MAGIC)?;
    write_u32(&mut writer, VERSION)?;
    write_u32(&mut writer, top_k as u32)?;
    write_u32(&mut writer, maximum_order as u32)?;
    write_u32(&mut writer, record_bytes)?;
    write_u64(&mut writer, sentences)?;
    write_u64(&mut writer, positions)?;

    let started = Instant::now();
    let mut reader = SentenceReader::open(encoded)?;
    let mut emitted_sentences = 0_u64;
    let mut emitted_positions = 0_u64;
    let mut teacher_contains_gold = 0_u64;
    let mut teacher_top1_gold = 0_u64;
    let mut teacher_mass_sum = 0.0_f64;
    while let Some(sentence) = reader.next_sentence()? {
        let content_length = sentence.len().saturating_sub(2);
        write_u32(&mut writer, content_length as u32)?;
        for position in 1..sentence.len() - 1 {
            let distribution = distillation_distribution(
                &sections,
                &sentence,
                position,
                top_k,
                order_weight,
                temperature,
            );
            let quantized = quantize_distribution(&distribution);
            let expected = sentence[position];
            teacher_contains_gold +=
                u64::from(quantized.iter().any(|(token, _)| *token == expected));
            teacher_top1_gold += u64::from(
                quantized
                    .first()
                    .is_some_and(|(token, _)| *token == expected),
            );
            teacher_mass_sum += distribution.iter().map(|(_, value)| value).sum::<f64>();
            writer.write_all(&(quantized.len() as u16).to_le_bytes())?;
            writer.write_all(&0_u16.to_le_bytes())?;
            for index in 0..top_k {
                let (token, probability) = quantized.get(index).copied().unwrap_or((0, 0));
                write_u32(&mut writer, token)?;
                writer.write_all(&probability.to_le_bytes())?;
            }
            emitted_positions += 1;
        }
        emitted_sentences += 1;
        if emitted_sentences.is_multiple_of(100_000) {
            eprintln!(
                "distillation export: sentences={emitted_sentences} positions={emitted_positions}"
            );
        }
    }
    writer.flush()?;
    if emitted_sentences != sentences || emitted_positions != positions {
        return Err(io::Error::other("distillation export accounting mismatch"));
    }
    let bytes = fs::metadata(output)?.len();
    let expected_bytes = 40_u64 + sentences * 4 + positions * u64::from(record_bytes);
    if bytes != expected_bytes {
        return Err(io::Error::other(format!(
            "distillation size mismatch: actual={bytes} expected={expected_bytes}"
        )));
    }
    let denominator = positions.max(1) as f64;
    let seconds = started.elapsed().as_secs_f64();
    let mut report_writer = BufWriter::new(File::create(report)?);
    writeln!(report_writer, "{{")?;
    writeln!(
        report_writer,
        "  \"schema\": \"cnime-nextword-fivegram-distillation-v1\","
    )?;
    writeln!(report_writer, "  \"heldout_used_for_training\": false,")?;
    writeln!(report_writer, "  \"maximum_order\": {maximum_order},")?;
    writeln!(report_writer, "  \"top_k\": {top_k},")?;
    writeln!(report_writer, "  \"order_weight\": {order_weight:.6},")?;
    writeln!(report_writer, "  \"temperature\": {temperature:.6},")?;
    writeln!(report_writer, "  \"sentences\": {sentences},")?;
    writeln!(report_writer, "  \"positions\": {positions},")?;
    writeln!(report_writer, "  \"record_bytes\": {record_bytes},")?;
    writeln!(report_writer, "  \"bytes\": {bytes},")?;
    writeln!(
        report_writer,
        "  \"teacher_recall_at_k\": {:.8},",
        teacher_contains_gold as f64 / denominator
    )?;
    writeln!(
        report_writer,
        "  \"teacher_top1\": {:.8},",
        teacher_top1_gold as f64 / denominator
    )?;
    writeln!(
        report_writer,
        "  \"mean_serialized_mass\": {:.8},",
        teacher_mass_sum / denominator
    )?;
    writeln!(report_writer, "  \"seconds\": {seconds:.3},")?;
    writeln!(
        report_writer,
        "  \"model\": \"{}\",",
        clean_json_path(model)
    )?;
    writeln!(
        report_writer,
        "  \"encoded\": \"{}\",",
        clean_json_path(encoded)
    )?;
    writeln!(
        report_writer,
        "  \"output\": \"{}\"",
        clean_json_path(output)
    )?;
    writeln!(report_writer, "}}")?;
    report_writer.flush()?;
    println!(
        "distillation sentences={sentences} positions={positions} bytes={bytes} recall@{top_k}={:.2}% top1={:.2}% seconds={seconds:.1}",
        100.0 * teacher_contains_gold as f64 / denominator,
        100.0 * teacher_top1_gold as f64 / denominator,
    );
    Ok(())
}

fn clean_json_path(path: &Path) -> String {
    path.display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

fn distillation_distribution(
    sections: &[Section],
    sentence: &[u32],
    position: usize,
    top_k: usize,
    order_weight: f64,
    temperature: f64,
) -> Vec<(u32, f64)> {
    let mut scores: Vec<(u32, f64)> = Vec::with_capacity(sections.len() * 64);
    for section in sections.iter().rev() {
        let context_len = section.order - 1;
        if context_len > position {
            continue;
        }
        let context = &sentence[position - context_len..position];
        let Some(record) = find_record(section, context) else {
            continue;
        };
        let maximum = record
            .successors
            .first()
            .map(|(_, count)| *count)
            .unwrap_or(1)
            .max(1) as f64;
        let weight = order_weight.powi((section.order - 1) as i32);
        for (token, count) in &record.successors {
            if *token <= 2 {
                continue;
            }
            let contribution = weight * (*count as f64 / maximum);
            if let Some((_, score)) = scores.iter_mut().find(|(stored, _)| stored == token) {
                *score += contribution;
            } else {
                scores.push((*token, contribution));
            }
        }
    }
    let exponent = 1.0 / temperature;
    for (_, score) in &mut scores {
        *score = score.max(1e-12).powf(exponent);
    }
    scores.sort_unstable_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| left.0.cmp(&right.0))
    });
    scores.truncate(top_k);
    let total = scores
        .iter()
        .map(|(_, score)| *score)
        .sum::<f64>()
        .max(1e-12);
    for (_, score) in &mut scores {
        *score /= total;
    }
    scores
}

fn quantize_distribution(distribution: &[(u32, f64)]) -> Vec<(u32, u16)> {
    if distribution.is_empty() {
        return Vec::new();
    }
    let mut result = distribution
        .iter()
        .map(|(token, probability)| {
            (
                *token,
                (probability * f64::from(u16::MAX))
                    .round()
                    .clamp(0.0, f64::from(u16::MAX)) as u16,
            )
        })
        .collect::<Vec<_>>();
    let sum = result
        .iter()
        .map(|(_, probability)| i64::from(*probability))
        .sum::<i64>();
    let correction = i64::from(u16::MAX) - sum;
    let corrected = (i64::from(result[0].1) + correction).clamp(0, i64::from(u16::MAX)) as u16;
    result[0].1 = corrected;
    result
}

pub fn benchmark(
    model: &Path,
    encoded: &Path,
    output: &Path,
    maximum_order: usize,
    maximum_cases: usize,
) -> io::Result<()> {
    if !(1..=5).contains(&maximum_order) || maximum_cases == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "maximum order must be 1..=5 and maximum cases must be positive",
        ));
    }
    let load_started = Instant::now();
    let mut sections = Vec::new();
    for order in 1..=maximum_order {
        sections.push(read_section(&model.join(format!("order-{order}.bin")))?);
    }
    let load_seconds = load_started.elapsed().as_secs_f64();

    let mut reader = SentenceReader::open(encoded)?;
    let mut latencies = Vec::with_capacity(maximum_cases);
    let mut checksum = 0_u64;
    let run_started = Instant::now();
    'sentences: while let Some(sentence) = reader.next_sentence()? {
        for position in 1..sentence.len() {
            if sentence[position] <= 2 {
                continue;
            }
            let started = Instant::now();
            let (predictions, used_order) = predict(
                &sections,
                &sentence,
                position,
                Strategy::BackoffUnion,
                1.0,
                3,
            );
            let elapsed = started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            checksum = checksum
                .wrapping_add(used_order as u64)
                .wrapping_add(predictions.first().copied().unwrap_or(0) as u64);
            latencies.push(elapsed);
            if latencies.len() == maximum_cases {
                break 'sentences;
            }
        }
    }
    let run_seconds = run_started.elapsed().as_secs_f64();
    if latencies.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "encoded benchmark set contains no evaluable tokens",
        ));
    }
    latencies.sort_unstable();
    let percentile = |fraction: f64| -> u64 {
        let index = ((latencies.len().saturating_sub(1)) as f64 * fraction) as usize;
        latencies[index]
    };
    let mut writer = BufWriter::new(File::create(output)?);
    writeln!(writer, "{{")?;
    writeln!(writer, "  \"schema_version\": 1,")?;
    writeln!(writer, "  \"strategy\": \"backoff-union\",")?;
    writeln!(writer, "  \"maximum_order\": {maximum_order},")?;
    writeln!(writer, "  \"cases\": {},", latencies.len())?;
    writeln!(writer, "  \"model_load_ms\": {:.6},", load_seconds * 1000.0)?;
    writeln!(writer, "  \"run_seconds\": {run_seconds:.6},")?;
    writeln!(
        writer,
        "  \"throughput_per_second\": {:.3},",
        latencies.len() as f64 / run_seconds.max(f64::EPSILON)
    )?;
    writeln!(writer, "  \"latency_ns_p50\": {},", percentile(0.50))?;
    writeln!(writer, "  \"latency_ns_p95\": {},", percentile(0.95))?;
    writeln!(writer, "  \"latency_ns_p99\": {},", percentile(0.99))?;
    writeln!(
        writer,
        "  \"latency_ns_max\": {},",
        latencies.last().copied().unwrap_or(0)
    )?;
    writeln!(writer, "  \"checksum\": {checksum}")?;
    writeln!(writer, "}}")?;
    writer.flush()?;
    println!(
        "benchmark cases={} load={:.2}ms p50={}ns p95={}ns p99={}ns",
        latencies.len(),
        load_seconds * 1000.0,
        percentile(0.50),
        percentile(0.95),
        percentile(0.99)
    );
    Ok(())
}

fn predict(
    sections: &[Section],
    sentence: &[u32],
    position: usize,
    strategy: Strategy,
    order_weight: f64,
    candidate_limit: usize,
) -> (Vec<u32>, usize) {
    let mut records = Vec::with_capacity(sections.len());
    for section in sections.iter().rev() {
        let context_len = section.order - 1;
        if context_len > position {
            continue;
        }
        let context = &sentence[position - context_len..position];
        if let Some(record) = find_record(section, context) {
            records.push((section.order, record));
        }
    }
    let used_order = records.first().map(|(order, _)| *order).unwrap_or(0);
    let predictions = match strategy {
        Strategy::Highest => records
            .first()
            .map(|(_, record)| {
                record
                    .successors
                    .iter()
                    .take(candidate_limit)
                    .map(|(token, _)| *token)
                    .collect()
            })
            .unwrap_or_default(),
        Strategy::BackoffUnion => {
            let mut predictions = Vec::with_capacity(candidate_limit);
            for (_, record) in records {
                for (token, _) in &record.successors {
                    if *token > 2 && !predictions.contains(token) {
                        predictions.push(*token);
                        if predictions.len() == candidate_limit {
                            return (predictions, used_order);
                        }
                    }
                }
            }
            predictions
        }
        Strategy::Interpolated => {
            let mut scores: Vec<(u32, f64)> = Vec::with_capacity(records.len() * 8);
            for (order, record) in records {
                let maximum_count = record
                    .successors
                    .first()
                    .map(|(_, count)| *count)
                    .unwrap_or(1) as f64;
                let weight = order_weight.powi((order - 1) as i32);
                for (token, count) in &record.successors {
                    if *token <= 2 {
                        continue;
                    }
                    let contribution = weight * (*count as f64 / maximum_count);
                    if let Some((_, score)) = scores.iter_mut().find(|(id, _)| id == token) {
                        *score += contribution;
                    } else {
                        scores.push((*token, contribution));
                    }
                }
            }
            scores.sort_unstable_by(|left, right| {
                right
                    .1
                    .partial_cmp(&left.1)
                    .unwrap_or(Ordering::Equal)
                    .then_with(|| left.0.cmp(&right.0))
            });
            scores
                .into_iter()
                .take(candidate_limit)
                .map(|(token, _)| token)
                .collect()
        }
    };
    (predictions, used_order)
}

#[derive(Clone, Debug)]
struct ContinuationPrediction {
    tokens: Vec<u32>,
    score: f32,
    order_scores: [f32; 5],
}

#[derive(Clone, Debug)]
struct ContinuationBeam {
    tokens: Vec<u32>,
    log_probability: f32,
    order_score_sums: [f32; 5],
}

fn continuation_candidates(
    sections: &[Section],
    sentence: &[u32],
    position: usize,
    maximum_tokens: usize,
    candidate_limit: usize,
    beam_width: usize,
    single_token_slots: usize,
    diverse_prefixes: bool,
    length_reward: f32,
) -> Vec<ContinuationPrediction> {
    let mut beam = vec![ContinuationBeam {
        tokens: Vec::new(),
        log_probability: 0.0,
        order_score_sums: [0.0; 5],
    }];
    let mut candidates = Vec::with_capacity(candidate_limit * maximum_tokens);
    for depth in 1..=maximum_tokens {
        let mut expanded = Vec::with_capacity(beam.len() * beam_width);
        for current in &beam {
            let mut history = sentence[..position].to_vec();
            history.extend_from_slice(&current.tokens);
            let successor_limit = if current.tokens.is_empty() {
                candidate_limit
            } else {
                beam_width
            };
            for (token, order_scores) in
                candidate_order_scores(sections, &history, history.len(), successor_limit)
            {
                if token <= 2 {
                    continue;
                }
                let mut weight_sum = 0.0_f32;
                let mut probability_sum = 0.0_f32;
                for (index, score) in order_scores.iter().enumerate() {
                    if *score > 0.0 {
                        let weight = (index + 1) as f32;
                        weight_sum += weight;
                        probability_sum += weight * score;
                    }
                }
                let probability = (probability_sum / weight_sum.max(1.0)).clamp(1e-6, 1.0);
                let mut tokens = current.tokens.clone();
                tokens.push(token);
                let mut sums = current.order_score_sums;
                for (sum, score) in sums.iter_mut().zip(order_scores) {
                    *sum += score;
                }
                expanded.push(ContinuationBeam {
                    tokens,
                    log_probability: current.log_probability + probability.ln(),
                    order_score_sums: sums,
                });
            }
        }
        expanded.sort_unstable_by(|left, right| {
            let left_score = left.log_probability / depth as f32
                + (depth.saturating_sub(1)) as f32 * length_reward.ln();
            let right_score = right.log_probability / depth as f32
                + (depth.saturating_sub(1)) as f32 * length_reward.ln();
            right_score
                .total_cmp(&left_score)
                .then_with(|| left.tokens.cmp(&right.tokens))
        });
        expanded.dedup_by(|left, right| left.tokens == right.tokens);
        let candidate_depth_limit = if depth == 1 {
            candidate_limit
        } else {
            beam_width
        };
        for value in expanded.iter().take(candidate_depth_limit) {
            let normalized_log_probability = value.log_probability / depth as f32
                + (depth.saturating_sub(1)) as f32 * length_reward.ln();
            let mut order_scores = value.order_score_sums;
            for score in &mut order_scores {
                *score /= depth as f32;
            }
            candidates.push(ContinuationPrediction {
                tokens: value.tokens.clone(),
                score: normalized_log_probability.exp(),
                order_scores,
            });
        }
        expanded.truncate(beam_width);
        beam = expanded;
        if beam.is_empty() {
            break;
        }
    }
    candidates.sort_unstable_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| right.tokens.len().cmp(&left.tokens.len()))
            .then_with(|| left.tokens.cmp(&right.tokens))
    });
    let mut quotas = vec![0_usize; maximum_tokens];
    if maximum_tokens == 1 {
        quotas[0] = candidate_limit;
    } else {
        quotas[0] = single_token_slots;
        let remaining = candidate_limit.saturating_sub(quotas[0]);
        for index in 1..maximum_tokens {
            let slots = maximum_tokens - index;
            quotas[index] =
                remaining.saturating_sub(quotas[1..index].iter().sum::<usize>()) / slots;
        }
    }
    let mut selected = Vec::with_capacity(candidate_limit);
    for depth in 1..=maximum_tokens {
        let depth_candidates = candidates
            .iter()
            .filter(|candidate| candidate.tokens.len() == depth)
            .collect::<Vec<_>>();
        let mut depth_selected = Vec::<ContinuationPrediction>::new();
        if diverse_prefixes && depth > 1 {
            let mut first_tokens = Vec::<u32>::new();
            for candidate in &depth_candidates {
                let first = candidate.tokens[0];
                if first_tokens.contains(&first) {
                    continue;
                }
                first_tokens.push(first);
                depth_selected.push((*candidate).clone());
                if depth_selected.len() == quotas[depth - 1] {
                    break;
                }
            }
        }
        for candidate in depth_candidates {
            if depth_selected.len() == quotas[depth - 1] {
                break;
            }
            if !depth_selected
                .iter()
                .any(|stored| stored.tokens == candidate.tokens)
            {
                depth_selected.push(candidate.clone());
            }
        }
        selected.extend(depth_selected);
    }
    selected.sort_unstable_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| right.tokens.len().cmp(&left.tokens.len()))
            .then_with(|| left.tokens.cmp(&right.tokens))
    });
    selected
}

#[allow(clippy::too_many_arguments)]
pub fn export_ranking(
    model: &Path,
    encoded: &Path,
    vocab: &Path,
    output: &Path,
    split: &str,
    sample_modulus: usize,
    maximum_cases: usize,
    candidate_limit: usize,
    require_target: bool,
    continuation_tokens: usize,
    beam_width: usize,
    single_token_slots: usize,
    diverse_prefixes: bool,
    length_reward: f32,
) -> io::Result<()> {
    if !matches!(split, "train" | "validation" | "test")
        || sample_modulus == 0
        || sample_modulus > 1_000_000
        || maximum_cases == 0
        || !(3..=64).contains(&candidate_limit)
        || !(1..=3).contains(&continuation_tokens)
        || !(3..=64).contains(&beam_width)
        || single_token_slots == 0
        || single_token_slots > candidate_limit
        || (continuation_tokens > 1 && single_token_slots == candidate_limit)
        || !length_reward.is_finite()
        || !(0.5..=2.0).contains(&length_reward)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid export-ranking bounds or split",
        ));
    }
    let mut sections = Vec::new();
    for order in 1..=5 {
        let path = model.join(format!("order-{order}.bin"));
        if path.is_file() {
            sections.push(read_section(&path)?);
        }
    }
    if sections.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "model has no order sections",
        ));
    }
    let vocabulary = read_vocabulary(vocab)?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut sink = BufWriter::new(File::create(output)?);
    writeln!(
        sink,
        "case_id\tsplit\tdomain\tsource_group\tcontext\tpinyin\ttarget\tcandidate\tstable_id\tbase_weight\tbase_rank\tsource_class\tinput_mode\tcorrection_kind\tcorrection_cost\tcorrection_count\tsegment_count\tngram_order_1\tngram_order_2\tngram_order_3\tngram_order_4\tngram_order_5"
    )?;
    let mut reader = SentenceReader::open(encoded)?;
    let mut sentence_index = 0_u64;
    let mut sampled_cases = 0_u64;
    let mut emitted_cases = 0_u64;
    let mut target_recalled = 0_u64;
    let mut gold_span_eligible = [0_u64; 3];
    let mut gold_span_recalled = [0_u64; 3];
    let mut selected_target_tokens = [0_u64; 3];
    let mut rows = 0_u64;
    while let Some(sentence) = reader.next_sentence()? {
        for position in 1..sentence.len() {
            let expected = sentence[position];
            if expected <= 2 {
                continue;
            }
            let identity = format!("{split}\0{sentence_index}\0{position}");
            if stable_hash(identity.as_bytes()) as usize % sample_modulus != 0 {
                continue;
            }
            sampled_cases += 1;
            let raw_predictions = if continuation_tokens == 1 {
                candidate_order_scores(&sections, &sentence, position, candidate_limit)
                    .into_iter()
                    .map(|(token, order_scores)| ContinuationPrediction {
                        tokens: vec![token],
                        score: order_scores
                            .iter()
                            .enumerate()
                            .map(|(index, score)| *score * (index + 1) as f32)
                            .sum(),
                        order_scores,
                    })
                    .collect()
            } else {
                continuation_candidates(
                    &sections,
                    &sentence,
                    position,
                    continuation_tokens,
                    candidate_limit,
                    beam_width,
                    single_token_slots,
                    diverse_prefixes,
                    length_reward,
                )
            };
            let mut predictions = Vec::<(String, ContinuationPrediction)>::new();
            for prediction in raw_predictions {
                let term = prediction
                    .tokens
                    .iter()
                    .filter_map(|id| vocabulary.get(*id as usize))
                    .map(String::as_str)
                    .collect::<String>();
                if term.is_empty() || predictions.iter().any(|(existing, _)| existing == &term) {
                    continue;
                }
                predictions.push((term, prediction));
                if predictions.len() == candidate_limit {
                    break;
                }
            }
            if predictions.is_empty() {
                continue;
            }
            let mut gold_spans = Vec::<(String, usize)>::new();
            let mut gold_term = String::new();
            for offset in 0..continuation_tokens {
                let Some(token) = sentence.get(position + offset).copied() else {
                    break;
                };
                if token <= 2 {
                    break;
                }
                let Some(value) = vocabulary.get(token as usize) else {
                    break;
                };
                gold_term.push_str(value);
                gold_spans.push((gold_term.clone(), offset + 1));
                gold_span_eligible[offset] += 1;
            }
            for (gold, span) in &gold_spans {
                if predictions.iter().any(|(term, _)| term == gold) {
                    gold_span_recalled[*span - 1] += 1;
                }
            }
            let selected_target = gold_spans
                .iter()
                .rev()
                .find(|(gold, _)| predictions.iter().any(|(term, _)| term == gold))
                .cloned();
            let recalled = selected_target.is_some();
            target_recalled += u64::from(recalled);
            if require_target && !recalled {
                continue;
            }
            if emitted_cases as usize >= maximum_cases {
                continue;
            }
            let context_ids = &sentence[position.saturating_sub(4)..position];
            let context = context_ids
                .iter()
                .filter_map(|id| vocabulary.get(*id as usize))
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(" ");
            let (target, target_tokens) =
                selected_target.unwrap_or_else(|| (gold_spans[0].0.clone(), gold_spans[0].1));
            if recalled {
                selected_target_tokens[target_tokens - 1] += 1;
            }
            let case_id = format!("NW-{split}-{sentence_index:08x}-{position:04x}");
            for (rank, (candidate, prediction)) in predictions.iter().enumerate() {
                let stable_id = if continuation_tokens == 1 {
                    u64::from(prediction.tokens[0])
                } else {
                    stable_hash(candidate.as_bytes())
                };
                writeln!(
                    sink,
                    "{}\t{}\tnext-word\tnext-word-{}\t{}\t{}\t{}\t{}\t{:016x}\t{}\t{}\tlicensed\texact\tnone\t0\t0\t{}\t{:.8}\t{:.8}\t{:.8}\t{:.8}\t{:.8}",
                    case_id,
                    split,
                    split,
                    clean_tsv(&context),
                    clean_tsv(&context),
                    clean_tsv(&target),
                    clean_tsv(candidate),
                    stable_id,
                    prediction.score,
                    rank + 1,
                    prediction.tokens.len(),
                    prediction.order_scores[0],
                    prediction.order_scores[1],
                    prediction.order_scores[2],
                    prediction.order_scores[3],
                    prediction.order_scores[4],
                )?;
                rows += 1;
            }
            emitted_cases += 1;
        }
        sentence_index += 1;
    }
    sink.flush()?;
    let manifest = output.with_extension("manifest.json");
    fs::write(
        manifest,
        format!(
            concat!(
                "{{\n  \"schema\":\"cnime-next-word-ranking-v1\",\n",
                "  \"split\":\"{}\",\n  \"sample_modulus\":{},\n",
                "  \"candidate_limit\":{},\n  \"require_target\":{},\n",
                "  \"continuation_tokens\":{},\n  \"beam_width\":{},\n",
                "  \"single_token_slots\":{},\n",
                "  \"diverse_prefixes\":{},\n",
                "  \"length_reward\":{:.6},\n",
                "  \"sampled_cases\":{},\n  \"emitted_cases\":{},\n",
                "  \"target_recalled\":{},\n",
                "  \"gold_span_eligible\":[{},{},{}],\n",
                "  \"gold_span_recalled\":[{},{},{}],\n",
                "  \"selected_target_tokens\":[{},{},{}],\n",
                "  \"rows\":{}\n}}\n"
            ),
            split,
            sample_modulus,
            candidate_limit,
            require_target,
            continuation_tokens,
            beam_width,
            single_token_slots,
            diverse_prefixes,
            length_reward,
            sampled_cases,
            emitted_cases,
            target_recalled,
            gold_span_eligible[0],
            gold_span_eligible[1],
            gold_span_eligible[2],
            gold_span_recalled[0],
            gold_span_recalled[1],
            gold_span_recalled[2],
            selected_target_tokens[0],
            selected_target_tokens[1],
            selected_target_tokens[2],
            rows,
        ),
    )?;
    println!(
        "exported split={split} sampled={sampled_cases} emitted={emitted_cases} recalled={target_recalled} rows={rows}"
    );
    Ok(())
}

pub(crate) fn candidate_order_scores(
    sections: &[Section],
    sentence: &[u32],
    position: usize,
    candidate_limit: usize,
) -> Vec<(u32, [f32; 5])> {
    let mut result = Vec::<(u32, [f32; 5])>::with_capacity(candidate_limit);
    for section in sections.iter().rev() {
        let context_len = section.order - 1;
        if context_len > position {
            continue;
        }
        let context = &sentence[position - context_len..position];
        let Some(record) = find_record(section, context) else {
            continue;
        };
        let maximum = record
            .successors
            .first()
            .map(|(_, count)| *count)
            .unwrap_or(1)
            .max(1) as f32;
        for (token, count) in &record.successors {
            if *token <= 2 {
                continue;
            }
            if let Some((_, scores)) = result.iter_mut().find(|(stored, _)| stored == token) {
                scores[section.order - 1] = *count as f32 / maximum;
            } else if result.len() < candidate_limit {
                let mut scores = [0.0_f32; 5];
                scores[section.order - 1] = *count as f32 / maximum;
                result.push((*token, scores));
            }
        }
    }
    result
}

fn read_vocabulary(path: &Path) -> io::Result<Vec<String>> {
    let reader = BufReader::new(File::open(path)?);
    let mut result = Vec::new();
    for (line_index, raw) in reader.lines().enumerate() {
        let line = raw?;
        if line_index == 0 && line.starts_with("id\ttoken\t") {
            continue;
        }
        let mut fields = line.split('\t');
        let id = fields
            .next()
            .and_then(|value| value.parse::<usize>().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid vocab id"))?;
        let token = fields
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing vocab token"))?;
        if id != result.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "vocabulary ids are not contiguous",
            ));
        }
        result.push(token.to_owned());
    }
    Ok(result)
}

fn clean_tsv(value: &str) -> String {
    value.replace(['\t', '\r', '\n'], " ")
}

fn stable_hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub(crate) fn read_section(path: &Path) -> io::Result<Section> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut magic = [0_u8; 8];
    reader.read_exact(&mut magic)?;
    if &magic != ORDER_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid order section magic",
        ));
    }
    if read_u32(&mut reader)? != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported order version",
        ));
    }
    let order = read_u32(&mut reader)? as usize;
    let _top_k = read_u32(&mut reader)?;
    let _reserved = read_u32(&mut reader)?;
    let contexts = read_u64(&mut reader)? as usize;
    let _successors = read_u64(&mut reader)?;
    if !(1..=5).contains(&order) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid order"));
    }
    let mut records = Vec::with_capacity(contexts);
    for _ in 0..contexts {
        let mut context = [0_u32; 4];
        for value in &mut context[..order - 1] {
            *value = read_u32(&mut reader)?;
        }
        let successor_count = read_u32(&mut reader)? as usize;
        if successor_count > 64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "too many successors",
            ));
        }
        let mut successors = Vec::with_capacity(successor_count);
        for _ in 0..successor_count {
            successors.push((read_u32(&mut reader)?, read_u32(&mut reader)?));
        }
        records.push(Record {
            context,
            successors,
        });
    }
    Ok(Section { order, records })
}

fn compare_context(record: &Record, context: &[u32]) -> Ordering {
    record.context[..context.len()].cmp(context)
}

fn find_record<'a>(section: &'a Section, context: &[u32]) -> Option<&'a Record> {
    section
        .records
        .binary_search_by(|record| compare_context(record, context))
        .ok()
        .map(|index| &section.records[index])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuation_beam_emits_bounded_one_to_three_token_prefixes() {
        let sections = vec![
            Section {
                order: 1,
                records: vec![Record {
                    context: [0; 4],
                    successors: vec![(3, 100), (4, 50)],
                }],
            },
            Section {
                order: 2,
                records: vec![
                    Record {
                        context: [3, 0, 0, 0],
                        successors: vec![(5, 100)],
                    },
                    Record {
                        context: [4, 0, 0, 0],
                        successors: vec![(6, 100)],
                    },
                    Record {
                        context: [5, 0, 0, 0],
                        successors: vec![(7, 100)],
                    },
                    Record {
                        context: [6, 0, 0, 0],
                        successors: vec![(8, 100)],
                    },
                ],
            },
        ];

        let candidates = continuation_candidates(&sections, &[2], 1, 3, 12, 4, 8, true, 1.05);

        assert!(candidates.len() <= 12);
        assert!(candidates.iter().any(|value| value.tokens == [3]));
        assert!(candidates.iter().any(|value| value.tokens.len() == 2));
        assert!(candidates.iter().any(|value| value.tokens.len() == 3));
        assert!(
            candidates
                .iter()
                .all(|value| (1..=3).contains(&value.tokens.len())
                    && value.score.is_finite()
                    && value.score > 0.0)
        );
        let first_tokens = candidates
            .iter()
            .filter(|candidate| candidate.tokens.len() == 2)
            .map(|candidate| candidate.tokens[0])
            .collect::<Vec<_>>();
        let mut unique = first_tokens.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(first_tokens.len(), unique.len());
    }

    #[test]
    fn distillation_combines_orders_and_quantizes_exact_mass() {
        let sections = vec![
            Section {
                order: 1,
                records: vec![Record {
                    context: [0; 4],
                    successors: vec![(3, 100), (4, 80), (5, 20)],
                }],
            },
            Section {
                order: 2,
                records: vec![Record {
                    context: [9, 0, 0, 0],
                    successors: vec![(4, 100), (3, 25)],
                }],
            },
        ];

        let distribution = distillation_distribution(&sections, &[1, 9, 3], 2, 2, 2.0, 1.0);
        let quantized = quantize_distribution(&distribution);

        assert_eq!(distribution.len(), 2);
        assert_eq!(distribution[0].0, 4);
        assert_eq!(
            quantized
                .iter()
                .map(|(_, value)| u32::from(*value))
                .sum::<u32>(),
            65535
        );
        assert_eq!(quantized[0].0, 4);
        assert!(quantized[0].1 > quantized[1].1);
    }
}
