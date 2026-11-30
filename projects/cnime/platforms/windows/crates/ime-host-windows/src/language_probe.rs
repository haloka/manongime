#[allow(dead_code)]
mod character_language;
#[allow(dead_code)]
mod decision_ranker;
mod language_model;
#[allow(dead_code)]
mod pronoun_agreement;

use language_model::{LanguageCandidate, LanguageModel};
use std::error::Error;
use std::io::{BufRead, Write};
use std::time::Instant;

/// Score `{"context":..,"texts":[..]}` rows with the primary CNIMECL2 model for parity checks.
fn primary_parity(model_path: &str, cases: &str, out: &str) -> Result<(), Box<dyn Error>> {
    let started = Instant::now();
    let model = character_language::CharacterLanguageModel::load(std::path::Path::new(model_path))?;
    let load_ms = started.elapsed().as_secs_f64() * 1000.0;
    let source = std::io::BufReader::new(std::fs::File::open(cases)?);
    let mut output = std::io::BufWriter::new(std::fs::File::create(out)?);
    let mut timings = Vec::new();
    for line in source.lines() {
        let case: serde_json::Value = serde_json::from_str(&line?)?;
        let context = case["context"].as_str().ok_or("context missing")?;
        let texts = case["texts"].as_array().ok_or("texts missing")?;
        let started = Instant::now();
        let mut cache = std::collections::HashMap::new();
        let clause = character_language::association_clause(context);
        let scores = texts
            .iter()
            .map(|text| {
                let text = text.as_str().ok_or("text missing")?;
                let score = model.score_after(context, text, &mut cache);
                Ok(serde_json::json!({"log_probability": score.log_probability,
                    "unknown": score.unknown_characters,
                    "association": model.association(text, &clause),
                    "observed_runs": model.observed_runs(text),
                    "end": model.end_log_probability(context, text)}))
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        // Optional pronoun agreement rows: {"left": .., "right": ..} -> features and evidence.
        let scorer = character_language::RequestContinuationScorer::new(&model);
        let pronouns = case["pronoun"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .map(|row| {
                        let left = row["left"].as_str().ok_or("pronoun left missing")?;
                        let right = row["right"].as_str().ok_or("pronoun right missing")?;
                        let (left, right) = (
                            left.chars().collect::<Vec<_>>(),
                            right.chars().collect::<Vec<_>>(),
                        );
                        Ok(serde_json::json!({
                            "features": pronoun_agreement::features(&left, &right),
                            "evidence": pronoun_agreement::evidence(&scorer, &left, &right),
                        }))
                    })
                    .collect::<Result<Vec<_>, Box<dyn Error>>>()
            })
            .transpose()?;
        timings.push(started.elapsed().as_micros() as u64);
        writeln!(
            output,
            "{}",
            serde_json::json!({"case_id": case["case_id"], "scores": scores, "pronoun": pronouns})
        )?;
    }
    output.flush()?;
    timings.sort_unstable();
    let percentile = |value: f64| {
        timings
            .get(((timings.len().saturating_sub(1)) as f64 * value).ceil() as usize)
            .copied()
            .unwrap_or(0)
    };
    println!(
        "{}",
        serde_json::json!({"cases": timings.len(), "load_ms": load_ms, "p50_us": percentile(0.5),
            "p95_us": percentile(0.95), "maximum_us": timings.last()})
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let mut flags = std::collections::BTreeMap::new();
    while let Some(key) = arguments.next() {
        flags.insert(
            key,
            arguments.next().ok_or("missing language probe argument")?,
        );
    }
    let required = |key: &str| flags.get(key).ok_or_else(|| format!("missing {key}"));
    if let Some(model) = flags.get("--primary-model") {
        return primary_parity(model, required("--cases")?, required("--out")?);
    }
    let started = Instant::now();
    let model = LanguageModel::load(std::path::Path::new(required("--model")?))?;
    let load_ms = started.elapsed().as_secs_f64() * 1000.0;
    let source = std::io::BufReader::new(std::fs::File::open(required("--cases")?)?);
    let mut output = std::io::BufWriter::new(std::fs::File::create(required("--out")?)?);
    let mut timings = Vec::new();
    for line in source.lines() {
        let case: serde_json::Value = serde_json::from_str(&line?)?;
        let rows = case["candidates"]
            .as_array()
            .ok_or("language candidates missing")?;
        if rows.len() > 64 {
            return Err("language candidate limit exceeded".into());
        }
        let candidates = rows
            .iter()
            .map(|row| {
                Ok(LanguageCandidate {
                    text: row["text"]
                        .as_str()
                        .ok_or("language candidate text missing")?,
                    base_log_score: row["base_log_score"]
                        .as_f64()
                        .ok_or("observed log score missing")?,
                    correction_cost: u16::try_from(
                        row["correction_cost"].as_u64().ok_or("edit cost missing")?,
                    )?,
                })
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        let context = case["context"].as_str().ok_or("context missing")?;
        let baseline = case["baseline_index"]
            .as_i64()
            .ok_or("actual baseline missing")?;
        let started = Instant::now();
        let scores = model.score(context, &candidates);
        let selected = usize::try_from(baseline)
            .ok()
            .and_then(|index| model.select(&scores, index));
        let elapsed_us = started.elapsed().as_micros() as u64;
        timings.push(elapsed_us);
        let selected_index = selected.map(|value| value as i64).unwrap_or(baseline);
        let score_rows = scores.iter().enumerate().map(|(index, value)| serde_json::json!({
            "text": candidates[index].text, "character":value.character, "class":value.class,
            "combined":value.combined, "eligible":value.eligible,
        })).collect::<Vec<_>>();
        writeln!(
            output,
            "{}",
            serde_json::json!({"case_id":case["case_id"], "selected_index":selected_index,
            "selected":usize::try_from(selected_index).ok().map(|index|candidates[index].text),
            "changed":selected.is_some(), "elapsed_us":elapsed_us, "scores":score_rows})
        )?;
    }
    output.flush()?;
    timings.sort_unstable();
    let percentile = |value: f64| {
        timings
            .get(((timings.len().saturating_sub(1)) as f64 * value).ceil() as usize)
            .copied()
            .unwrap_or(0)
    };
    println!(
        "{}",
        serde_json::json!({"cases":timings.len(), "load_ms":load_ms,
        "p50_us":percentile(0.5), "p95_us":percentile(0.95), "p99_us":percentile(0.99), "maximum_us":timings.last()})
    );
    Ok(())
}
