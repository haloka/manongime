use cnime_lexicon::{IncrementalDecoder, Lexicon};
use ime_core::ImeCore;
use ime_lexicon::TolerancePolicy;
use ime_types::{ContextId, Key, KeyEvent, KeyIdentity, Modifiers};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

/// Complete bounded resolution and cached recall, before product filtering.
/// A diagnostic ceiling, never a substitute for actual Host Top-3 acceptance.
#[cfg(feature = "calibration")]
pub fn calibrate_boundaries(
    model: &Path,
    cases_path: &Path,
    output_dir: &Path,
    policy_set: &str,
) -> io::Result<()> {
    use serde_json::json;
    fs::create_dir(output_dir)?;
    let cases = BufReader::new(File::open(cases_path)?)
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(&line?).map_err(io::Error::other))
        .collect::<io::Result<Vec<_>>>()?;
    let mut lexicon = Lexicon::open(model)?;
    let mut reports = Vec::new();
    let policies: &[(f32, f32)] = match policy_set {
        "boundary" => &[(8.0, 0.0), (6.0, 0.0), (4.0, 0.0), (2.0, 0.0)],
        "source" => &[(10.0, 0.0), (12.0, 0.0), (8.0, 1.0), (8.0, 2.0), (8.0, 4.0)],
        _ => return Err(io::Error::other("unknown calibration policy set")),
    };
    for &(reward, source_penalty) in policies {
        lexicon.set_calibration_boundary_reward(reward)?;
        lexicon.set_calibration_recall_only_penalty(source_penalty)?;
        let mut predictions = BufWriter::new(File::create(
            output_dir.join(format!("reward-{reward}-source-{source_penalty}.jsonl")),
        )?);
        let mut top1 = 0;
        let mut top3 = 0;
        let mut recall64 = 0;
        let mut errors = 0;
        let started = Instant::now();
        for case in &cases {
            if case["split"].as_str() != Some("calibration") {
                return Err(io::Error::other(
                    "parameter search accepts calibration split only",
                ));
            }
            let raw = case["raw_pinyin"]
                .as_str()
                .ok_or_else(|| io::Error::other("raw input missing"))?;
            let target = case["target"]
                .as_str()
                .ok_or_else(|| io::Error::other("target missing"))?;
            let mut decoder = IncrementalDecoder::default();
            let decoded =
                decoder.resolve_with_policy(&lexicon, raw, 32, 32, TolerancePolicy::joint_v1());
            let mut candidates = match decoded {
                Ok(Some(result)) => result.candidates,
                _ => {
                    errors += 1;
                    Vec::new()
                }
            };
            let rank = candidates
                .iter()
                .position(|c| c.term == target)
                .map(|i| i + 1);
            top1 += usize::from(rank == Some(1));
            top3 += usize::from(rank.is_some_and(|r| r <= 3));
            for candidate in decoder.cached_recall_candidates(64) {
                if candidates.len() >= 64 {
                    break;
                }
                if !candidates
                    .iter()
                    .any(|c| c.term == candidate.term && c.term_pinyin == candidate.term_pinyin)
                {
                    candidates.push(candidate);
                }
            }
            let recalled = candidates.iter().any(|c| c.term == target);
            recall64 += usize::from(recalled);
            let row = json!({"case_id":case["case_id"], "rank":rank, "recalled":recalled,
                "candidates":candidates.iter().map(|c| json!({"text":c.term,"score":c.weight,"terms":c.terms,"pinyin":c.pinyin})).collect::<Vec<_>>()});
            serde_json::to_writer(&mut predictions, &row).map_err(io::Error::other)?;
            writeln!(predictions)?;
        }
        predictions.flush()?;
        let report = json!({"reward":reward,"source_penalty":source_penalty,"cases":cases.len(),"core_top1":top1,"core_top3":top3,
            "recall64":recall64,"errors":errors,"wall_seconds":started.elapsed().as_secs_f64(),
            "scope":"offline core beam prior only; product filters, direct frequency conversions and special structural-frame scores are unchanged; not product acceptance"});
        println!("{report}");
        reports.push(report);
    }
    serde_json::to_writer_pretty(File::create(output_dir.join("summary.json"))?, &reports)
        .map_err(io::Error::other)
}

#[derive(Debug)]
struct Case {
    id: String,
    domain: String,
    pinyin: String,
    expected: String,
}

fn read_cases(path: &Path) -> io::Result<Vec<Case>> {
    let mut cases = Vec::new();
    for (line_index, line) in BufReader::new(File::open(path)?).lines().enumerate() {
        let line = line?;
        if line_index == 0 && line.starts_with("case_id\t") {
            continue;
        }
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields = line.split('\t').collect::<Vec<_>>();
        if fields.len() != 4 || fields.iter().any(|field| field.trim().is_empty()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid four-column case at line {}", line_index + 1),
            ));
        }
        cases.push(Case {
            id: fields[0].to_owned(),
            domain: fields[1].to_owned(),
            pinyin: fields[2].to_owned(),
            expected: fields[3].to_owned(),
        });
    }
    if cases.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "evaluation case file is empty",
        ));
    }
    Ok(cases)
}

fn percentile(sorted: &[u128], fraction: f64) -> u128 {
    let index = ((sorted.len() - 1) as f64 * fraction).ceil() as usize;
    sorted[index]
}

pub fn evaluate(
    model: &Path,
    cases_path: &Path,
    output_dir: &Path,
    top_k: usize,
    beam_width: usize,
) -> io::Result<()> {
    fs::create_dir_all(output_dir)?;
    let lexicon = Lexicon::open(model)?;
    let cases = read_cases(cases_path)?;
    let mut predictions = BufWriter::new(File::create(output_dir.join("quality-predictions.tsv"))?);
    writeln!(
        predictions,
        "case_id\tdomain\tpinyin\texpected\trank\tcandidate_count\tcandidates"
    )?;

    let mut covered = 0_usize;
    let mut top1 = 0_usize;
    let mut recall3 = 0_usize;
    let mut recall5 = 0_usize;
    let mut recall10 = 0_usize;
    let mut reciprocal_rank = 0.0_f64;
    for case in &cases {
        let candidates = lexicon.suggest(&case.pinyin, top_k, beam_width)?;
        if !candidates.is_empty() {
            covered += 1;
        }
        let rank = candidates
            .iter()
            .position(|candidate| candidate.term == case.expected)
            .map(|index| index + 1);
        if rank == Some(1) {
            top1 += 1;
        }
        if rank.is_some_and(|value| value <= 3) {
            recall3 += 1;
        }
        if rank.is_some_and(|value| value <= 5) {
            recall5 += 1;
        }
        if rank.is_some_and(|value| value <= 10) {
            recall10 += 1;
        }
        if let Some(rank) = rank {
            reciprocal_rank += 1.0 / rank as f64;
        }
        let terms = candidates
            .iter()
            .map(|candidate| candidate.term.as_str())
            .collect::<Vec<_>>()
            .join("|");
        writeln!(
            predictions,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            case.id,
            case.domain,
            case.pinyin,
            case.expected,
            rank.map_or_else(|| "miss".to_owned(), |value| value.to_string()),
            candidates.len(),
            terms
        )?;
    }
    predictions.flush()?;

    let total = cases.len();
    let percentage = |count: usize| count as f64 * 100.0 / total as f64;
    let mut report = BufWriter::new(File::create(output_dir.join("quality.json"))?);
    writeln!(report, "{{")?;
    writeln!(report, "  \"schema\": \"cnime-m0-4-quality-v1\",")?;
    writeln!(report, "  \"cases\": {total},")?;
    writeln!(report, "  \"top_k\": {top_k},")?;
    writeln!(report, "  \"beam_width\": {beam_width},")?;
    writeln!(report, "  \"covered\": {covered},")?;
    writeln!(
        report,
        "  \"coverage_percent\": {:.4},",
        percentage(covered)
    )?;
    writeln!(report, "  \"top1_percent\": {:.4},", percentage(top1))?;
    writeln!(
        report,
        "  \"recall_at_3_percent\": {:.4},",
        percentage(recall3)
    )?;
    writeln!(
        report,
        "  \"recall_at_5_percent\": {:.4},",
        percentage(recall5)
    )?;
    writeln!(
        report,
        "  \"recall_at_10_percent\": {:.4},",
        percentage(recall10)
    )?;
    writeln!(
        report,
        "  \"mean_reciprocal_rank\": {:.6}",
        reciprocal_rank / total as f64
    )?;
    writeln!(report, "}}")?;
    report.flush()?;
    println!(
        "quality cases={total} coverage={:.2}% top1={:.2}% recall@3={:.2}% recall@5={:.2}% recall@10={:.2}% mrr={:.4}",
        percentage(covered),
        percentage(top1),
        percentage(recall3),
        percentage(recall5),
        percentage(recall10),
        reciprocal_rank / total as f64
    );
    Ok(())
}

pub fn benchmark(
    model: &Path,
    cases_path: &Path,
    output_dir: &Path,
    load_iterations: usize,
    iterations: usize,
    top_k: usize,
    beam_width: usize,
) -> io::Result<()> {
    if iterations == 0 || load_iterations == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "iterations and load-iterations must be at least 1",
        ));
    }
    fs::create_dir_all(output_dir)?;
    let mut load_samples = Vec::with_capacity(load_iterations);
    for _ in 0..load_iterations {
        let load_started = Instant::now();
        let lexicon = Lexicon::open(model)?;
        load_samples.push(load_started.elapsed().as_nanos());
        drop(lexicon);
    }
    let lexicon = Lexicon::open(model)?;
    let mut load_samples_file = BufWriter::new(File::create(output_dir.join("load-samples.tsv"))?);
    writeln!(load_samples_file, "iteration\tcache_state\tlatency_ns")?;
    for (index, latency) in load_samples.iter().enumerate() {
        let cache_state = if index == 0 {
            "first_observed_os_cache_uncontrolled"
        } else {
            "process_reopen_os_cache_warm"
        };
        writeln!(load_samples_file, "{}\t{cache_state}\t{latency}", index + 1)?;
    }
    load_samples_file.flush()?;
    let cases = read_cases(cases_path)?;

    for case in &cases {
        let _ = lexicon.suggest(&case.pinyin, top_k, beam_width)?;
    }

    let mut samples = BufWriter::new(File::create(output_dir.join("latency-samples.tsv"))?);
    writeln!(
        samples,
        "iteration\tcase_id\tpinyin\tlatency_ns\tcandidate_count\texpected_rank"
    )?;
    let capacity = iterations
        .checked_mul(cases.len())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "sample count overflow"))?;
    let mut latencies = Vec::with_capacity(capacity);
    for iteration in 0..iterations {
        for case in &cases {
            let started = Instant::now();
            let candidates = lexicon.suggest(&case.pinyin, top_k, beam_width)?;
            let elapsed = started.elapsed().as_nanos();
            let rank = candidates
                .iter()
                .position(|candidate| candidate.term == case.expected)
                .map(|index| index + 1);
            latencies.push(elapsed);
            writeln!(
                samples,
                "{}\t{}\t{}\t{}\t{}\t{}",
                iteration + 1,
                case.id,
                case.pinyin,
                elapsed,
                candidates.len(),
                rank.map_or_else(|| "miss".to_owned(), |value| value.to_string())
            )?;
        }
    }
    samples.flush()?;
    latencies.sort_unstable();
    let first_load_ns = load_samples[0];
    let mut warm_loads = load_samples.iter().skip(1).copied().collect::<Vec<_>>();
    if warm_loads.is_empty() {
        warm_loads.push(first_load_ns);
    }
    warm_loads.sort_unstable();

    let mut report = BufWriter::new(File::create(output_dir.join("benchmark.json"))?);
    writeln!(report, "{{")?;
    writeln!(report, "  \"schema\": \"cnime-m0-4-benchmark-v1\",")?;
    writeln!(
        report,
        "  \"load_cache_note\": \"OS file cache was not flushed; first observed is not a certified cold load\","
    )?;
    writeln!(report, "  \"load_iterations\": {load_iterations},")?;
    writeln!(report, "  \"load_first_observed_ns\": {first_load_ns},")?;
    writeln!(
        report,
        "  \"load_warm_p50_ns\": {},",
        percentile(&warm_loads, 0.50)
    )?;
    writeln!(
        report,
        "  \"load_warm_p95_ns\": {},",
        percentile(&warm_loads, 0.95)
    )?;
    writeln!(report, "  \"cases\": {},", cases.len())?;
    writeln!(report, "  \"iterations\": {iterations},")?;
    writeln!(report, "  \"samples\": {},", latencies.len())?;
    writeln!(report, "  \"top_k\": {top_k},")?;
    writeln!(report, "  \"beam_width\": {beam_width},")?;
    writeln!(
        report,
        "  \"latency_ns_p50\": {},",
        percentile(&latencies, 0.50)
    )?;
    writeln!(
        report,
        "  \"latency_ns_p95\": {},",
        percentile(&latencies, 0.95)
    )?;
    writeln!(
        report,
        "  \"latency_ns_p99\": {},",
        percentile(&latencies, 0.99)
    )?;
    writeln!(
        report,
        "  \"latency_ns_max\": {}",
        latencies.last().copied().unwrap_or_default()
    )?;
    writeln!(report, "}}")?;
    report.flush()?;
    println!(
        "benchmark samples={} load={:.3}ms p50={}ns p95={}ns p99={}ns max={}ns",
        latencies.len(),
        first_load_ns as f64 / 1_000_000.0,
        percentile(&latencies, 0.50),
        percentile(&latencies, 0.95),
        percentile(&latencies, 0.99),
        latencies.last().copied().unwrap_or_default()
    );
    Ok(())
}

pub fn benchmark_keypath(
    model: &Path,
    pinyin: &str,
    output_dir: &Path,
    iterations: usize,
    top_k: usize,
    beam_width: usize,
) -> io::Result<()> {
    if iterations == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "iterations must be at least 1",
        ));
    }
    if pinyin.is_empty() || !pinyin.bytes().all(|value| value.is_ascii_lowercase()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "keypath pinyin must contain lowercase ASCII letters",
        ));
    }

    fs::create_dir_all(output_dir)?;
    let lexicon = Lexicon::open(model)?;
    let mut warmup_decoder = IncrementalDecoder::default();
    for prefix_bytes in 1..=pinyin.len() {
        let prefix = &pinyin[..prefix_bytes];
        let _ = warmup_decoder.resolve(&lexicon, prefix, top_k, beam_width)?;
    }

    let mut samples = BufWriter::new(File::create(output_dir.join("keypath-samples.tsv"))?);
    writeln!(
        samples,
        "iteration\tprefix_bytes\tpinyin\tlatency_ns\tcandidate_count\tconsumed_input_bytes"
    )?;
    let mut by_prefix = vec![Vec::<u128>::with_capacity(iterations); pinyin.len()];
    let mut all = Vec::<u128>::with_capacity(iterations.saturating_mul(pinyin.len()));
    for iteration in 0..iterations {
        let mut decoder = IncrementalDecoder::default();
        for prefix_bytes in 1..=pinyin.len() {
            let prefix = &pinyin[..prefix_bytes];
            let started = Instant::now();
            let resolution = decoder.resolve(&lexicon, prefix, top_k, beam_width)?;
            let latency = started.elapsed().as_nanos();
            let candidate_count = resolution
                .as_ref()
                .map_or(0, |value| value.candidates.len());
            let consumed_input_bytes = resolution
                .as_ref()
                .map_or(0, |value| value.consumed_input_bytes);
            by_prefix[prefix_bytes - 1].push(latency);
            all.push(latency);
            writeln!(
                samples,
                "{}\t{}\t{}\t{}\t{}\t{}",
                iteration + 1,
                prefix_bytes,
                prefix,
                latency,
                candidate_count,
                consumed_input_bytes
            )?;
        }
    }
    samples.flush()?;

    let mut summary = BufWriter::new(File::create(output_dir.join("keypath-prefix-summary.tsv"))?);
    writeln!(
        summary,
        "prefix_bytes\tpinyin\tlatency_ns_p50\tlatency_ns_p95\tlatency_ns_max"
    )?;
    let mut maximum_prefix_p95 = 0_u128;
    for (index, values) in by_prefix.iter_mut().enumerate() {
        values.sort_unstable();
        let p95 = percentile(values, 0.95);
        maximum_prefix_p95 = maximum_prefix_p95.max(p95);
        writeln!(
            summary,
            "{}\t{}\t{}\t{}\t{}",
            index + 1,
            &pinyin[..=index],
            percentile(values, 0.50),
            p95,
            values.last().copied().unwrap_or_default()
        )?;
    }
    summary.flush()?;

    all.sort_unstable();
    let mut report = BufWriter::new(File::create(output_dir.join("keypath-benchmark.json"))?);
    writeln!(report, "{{")?;
    writeln!(report, "  \"schema\": \"cnime-keypath-benchmark-v1\",")?;
    writeln!(report, "  \"pinyin\": \"{pinyin}\",")?;
    writeln!(report, "  \"prefixes\": {},", pinyin.len())?;
    writeln!(report, "  \"iterations\": {iterations},")?;
    writeln!(report, "  \"samples\": {},", all.len())?;
    writeln!(report, "  \"top_k\": {top_k},")?;
    writeln!(report, "  \"beam_width\": {beam_width},")?;
    writeln!(report, "  \"latency_ns_p50\": {},", percentile(&all, 0.50))?;
    writeln!(report, "  \"latency_ns_p95\": {},", percentile(&all, 0.95))?;
    writeln!(report, "  \"latency_ns_p99\": {},", percentile(&all, 0.99))?;
    writeln!(
        report,
        "  \"maximum_prefix_latency_ns_p95\": {maximum_prefix_p95},"
    )?;
    writeln!(
        report,
        "  \"latency_ns_max\": {}",
        all.last().copied().unwrap_or_default()
    )?;
    writeln!(report, "}}")?;
    report.flush()?;
    println!(
        "keypath samples={} p50={}ns p95={}ns p99={}ns max-prefix-p95={}ns max={}ns",
        all.len(),
        percentile(&all, 0.50),
        percentile(&all, 0.95),
        percentile(&all, 0.99),
        maximum_prefix_p95,
        all.last().copied().unwrap_or_default()
    );
    Ok(())
}

pub fn benchmark_core_keypath(
    model: &Path,
    pinyin: &str,
    expected: &str,
    output_dir: &Path,
    iterations: usize,
    tolerance_enabled: bool,
    expected_rank_max: usize,
) -> io::Result<()> {
    if iterations == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "iterations must be at least 1",
        ));
    }
    if pinyin.is_empty() || !pinyin.bytes().all(|value| value.is_ascii_lowercase()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "core keypath pinyin must contain lowercase ASCII letters",
        ));
    }
    if expected.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected candidate must not be empty",
        ));
    }
    if expected_rank_max == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected rank maximum must be at least 1",
        ));
    }

    fs::create_dir_all(output_dir)?;
    let lexicon = Arc::new(Lexicon::open(model)?);
    let mut samples = BufWriter::new(File::create(output_dir.join("core-keypath-samples.tsv"))?);
    writeln!(
        samples,
        "iteration\tprefix_bytes\tpinyin\tlatency_ns\tcandidate_count\tselected_candidate"
    )?;
    let mut by_prefix = vec![Vec::<u128>::with_capacity(iterations); pinyin.len()];
    let mut all = Vec::<u128>::with_capacity(iterations.saturating_mul(pinyin.len()));
    let mut final_candidates = Vec::<(String, String, usize, String)>::new();
    for iteration in 0..iterations {
        let mut core = ImeCore::new();
        if !tolerance_enabled && !core.set_tolerance_policy(TolerancePolicy::disabled()) {
            return Err(io::Error::other(
                "could not disable tolerance for benchmark",
            ));
        }
        if !core.set_system_lexicon(Arc::clone(&lexicon)) {
            return Err(io::Error::other("could not install benchmark lexicon"));
        }
        core.activate(ContextId(u64::try_from(iteration).unwrap_or(u64::MAX) + 1));
        for (index, value) in pinyin.bytes().enumerate() {
            let letter = char::from(value);
            let started = Instant::now();
            let outcome = core.handle_key_down(KeyEvent {
                key: Key::Letter(letter),
                modifiers: Modifiers::default(),
                identity: KeyIdentity {
                    virtual_key: u16::try_from(letter.to_ascii_uppercase() as u32).unwrap_or(0),
                    scan_code: 0,
                },
            });
            let latency = started.elapsed().as_nanos();
            if !outcome.is_consumed() {
                return Err(io::Error::other(format!(
                    "core passed through prefix {}",
                    &pinyin[..=index]
                )));
            }
            let candidate_count = core
                .candidate_snapshot()
                .map_or(0, |snapshot| snapshot.entries().len());
            let selected_candidate = core
                .candidate_snapshot()
                .map_or("", |snapshot| snapshot.selected().text());
            by_prefix[index].push(latency);
            all.push(latency);
            writeln!(
                samples,
                "{}\t{}\t{}\t{}\t{}\t{}",
                iteration + 1,
                index + 1,
                &pinyin[..=index],
                latency,
                candidate_count,
                selected_candidate
            )?;
        }
        let expected_rank = core
            .candidate_snapshot()
            .and_then(|snapshot| {
                snapshot
                    .entries()
                    .iter()
                    .position(|entry| entry.text() == expected)
            })
            .map(|index| index + 1);
        if expected_rank.is_none_or(|rank| rank > expected_rank_max) {
            let actual = core
                .candidate_snapshot()
                .map(|snapshot| snapshot.selected().text())
                .unwrap_or_default();
            return Err(io::Error::other(format!(
                "final candidate mismatch: expected {expected} within rank {expected_rank_max}, got rank {expected_rank:?} and top {actual}"
            )));
        }
        if iteration + 1 == iterations {
            final_candidates = core
                .candidate_snapshot()
                .map(|snapshot| {
                    snapshot
                        .entries()
                        .iter()
                        .map(|entry| {
                            (
                                entry.text().to_owned(),
                                entry.reading().unwrap_or_default().to_owned(),
                                entry.consumed_input_bytes(),
                                entry.annotation().unwrap_or_default().to_owned(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
        }
    }
    samples.flush()?;

    let mut candidates =
        BufWriter::new(File::create(output_dir.join("core-final-candidates.tsv"))?);
    writeln!(
        candidates,
        "rank\ttext\treading\tconsumed_input_bytes\tannotation"
    )?;
    for (index, (text, reading, consumed_input_bytes, annotation)) in
        final_candidates.iter().enumerate()
    {
        writeln!(
            candidates,
            "{}\t{}\t{}\t{}\t{}",
            index + 1,
            text,
            reading,
            consumed_input_bytes,
            annotation
        )?;
    }
    candidates.flush()?;

    let mut summary = BufWriter::new(File::create(
        output_dir.join("core-keypath-prefix-summary.tsv"),
    )?);
    writeln!(
        summary,
        "prefix_bytes\tpinyin\tlatency_ns_p50\tlatency_ns_p95\tlatency_ns_max"
    )?;
    let mut maximum_prefix_p95 = 0_u128;
    for (index, values) in by_prefix.iter_mut().enumerate() {
        values.sort_unstable();
        let p95 = percentile(values, 0.95);
        maximum_prefix_p95 = maximum_prefix_p95.max(p95);
        writeln!(
            summary,
            "{}\t{}\t{}\t{}\t{}",
            index + 1,
            &pinyin[..=index],
            percentile(values, 0.50),
            p95,
            values.last().copied().unwrap_or_default()
        )?;
    }
    summary.flush()?;

    all.sort_unstable();
    let mut report = BufWriter::new(File::create(
        output_dir.join("core-keypath-benchmark.json"),
    )?);
    writeln!(report, "{{")?;
    writeln!(report, "  \"schema\": \"cnime-core-keypath-benchmark-v1\",")?;
    writeln!(report, "  \"pinyin\": \"{pinyin}\",")?;
    writeln!(report, "  \"expected\": \"{expected}\",")?;
    writeln!(report, "  \"expected_rank_max\": {expected_rank_max},")?;
    writeln!(report, "  \"prefixes\": {},", pinyin.len())?;
    writeln!(report, "  \"iterations\": {iterations},")?;
    writeln!(report, "  \"tolerance_enabled\": {tolerance_enabled},")?;
    writeln!(report, "  \"samples\": {},", all.len())?;
    writeln!(
        report,
        "  \"final_candidate_count\": {},",
        final_candidates.len()
    )?;
    writeln!(report, "  \"latency_ns_p50\": {},", percentile(&all, 0.50))?;
    writeln!(report, "  \"latency_ns_p95\": {},", percentile(&all, 0.95))?;
    writeln!(report, "  \"latency_ns_p99\": {},", percentile(&all, 0.99))?;
    writeln!(
        report,
        "  \"maximum_prefix_latency_ns_p95\": {maximum_prefix_p95},"
    )?;
    writeln!(
        report,
        "  \"latency_ns_max\": {}",
        all.last().copied().unwrap_or_default()
    )?;
    writeln!(report, "}}")?;
    report.flush()?;
    println!(
        "core-keypath samples={} p50={}ns p95={}ns p99={}ns max-prefix-p95={}ns max={}ns",
        all.len(),
        percentile(&all, 0.50),
        percentile(&all, 0.95),
        percentile(&all, 0.99),
        maximum_prefix_p95,
        all.last().copied().unwrap_or_default()
    );
    Ok(())
}
