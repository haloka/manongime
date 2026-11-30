use cnime_ftrl::{
    CandidateGenerationFeatures, EndBoundaryIndex, ExactContextIndex, FtrlConfig, audit_rows,
    build_end_boundary_index, build_exact_context_index, evaluate_exact_context, read_model,
    read_rows, train, write_compact_model, write_data_audit, write_exact_context_report, write_model,
    write_predictions, write_score_report, write_train_report,
};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;

fn usage() -> &'static str {
    concat!(
        "cnime-ftrl commands:\n",
        "  train --data FILE --out FILE [--auxiliary-data FILE] [--hard-negatives FILE] [--auxiliary-repeat N] [--epochs N] [--dimension N] [--alpha F] [--beta F] [--l1 F] [--l2 F]\n",
        "  predict --model FILE --data FILE --out FILE [--split train|validation|test|all]\n",
        "  evaluate --model FILE --data FILE --out DIR [--split train|validation|test|all]\n",
        "  explain --model FILE --data FILE --case-id ID [--top-features N]\n",
        "  score-generation --model FILE --context TEXT --pinyin TEXT --candidates PIPE_SEPARATED\n",
        "  build-exact-context-index --source FILE --out FILE\n",
        "  inspect-exact-context-index --index FILE --context TEXT --candidates TEXT\n",
        "  build-end-boundary-index --source TOKENIZED_FILE --out FILE\n",
        "  inspect-end-boundary-index --index FILE --characters TEXT\n",
        "  evaluate-exact-context --model FILE [--guard-model FILE] [--context-index FILE] --data FILE --out FILE [--split validation|test|all]\n",
        "  inspect --model FILE\n",
        "  compact --model FILE --out FILE\n"
    )
}

fn parse_flags(arguments: &[String]) -> io::Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    let mut index = 0;
    while index < arguments.len() {
        let key = &arguments[index];
        if !key.starts_with("--") {
            return Err(input_error(format!("unexpected argument: {key}")));
        }
        let value = arguments
            .get(index + 1)
            .ok_or_else(|| input_error(format!("missing value for {key}")))?;
        result.insert(key.trim_start_matches("--").to_owned(), value.clone());
        index += 2;
    }
    Ok(result)
}

fn required(flags: &BTreeMap<String, String>, name: &str) -> io::Result<String> {
    flags
        .get(name)
        .cloned()
        .ok_or_else(|| input_error(format!("missing --{name}")))
}

fn integer(flags: &BTreeMap<String, String>, name: &str, default: usize) -> io::Result<usize> {
    flags
        .get(name)
        .map(|value| value.parse::<usize>())
        .transpose()
        .map_err(|error| input_error(format!("invalid --{name}: {error}")))
        .map(|value| value.unwrap_or(default))
}

fn float(flags: &BTreeMap<String, String>, name: &str, default: f32) -> io::Result<f32> {
    flags
        .get(name)
        .map(|value| value.parse::<f32>())
        .transpose()
        .map_err(|error| input_error(format!("invalid --{name}: {error}")))
        .map(|value| value.unwrap_or(default))
}

fn run() -> io::Result<()> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let Some(command) = arguments.first() else {
        eprint!("{}", usage());
        return Err(input_error("missing command"));
    };
    if matches!(command.as_str(), "help" | "--help" | "-h") {
        print!("{}", usage());
        return Ok(());
    }
    let flags = parse_flags(&arguments[1..])?;
    match command.as_str() {
        "build-end-boundary-index" => {
            let entries = build_end_boundary_index(
                &PathBuf::from(required(&flags, "source")?),
                &PathBuf::from(required(&flags, "out")?),
            )?;
            println!("built end-boundary index entries={entries}");
        }
        "inspect-end-boundary-index" => {
            let index = EndBoundaryIndex::read(&PathBuf::from(required(&flags, "index")?))?;
            for character in required(&flags, "characters")?.chars() {
                if let Some(counts) = index.counts(character) {
                    println!(
                        "character={character} standalone={} continuation_start={} completion_log_odds={:.6}",
                        counts.standalone,
                        counts.continuation_start,
                        index
                            .completion_log_odds(&character.to_string())
                            .unwrap_or_default()
                    );
                }
            }
        }
        "build-exact-context-index" => {
            let entries = build_exact_context_index(
                &PathBuf::from(required(&flags, "source")?),
                &PathBuf::from(required(&flags, "out")?),
            )?;
            println!("built exact-context index entries={entries}");
        }
        "inspect-exact-context-index" => {
            let index = ExactContextIndex::read(&PathBuf::from(required(&flags, "index")?))?;
            let context = required(&flags, "context")?;
            for candidate in required(&flags, "candidates")?.chars() {
                println!(
                    "candidate={candidate}\tsupported={}",
                    index.supports(&context, &candidate.to_string())
                );
            }
        }
        "train" => {
            let defaults = FtrlConfig::default();
            let config = FtrlConfig {
                dimension: integer(&flags, "dimension", defaults.dimension)?,
                epochs: integer(&flags, "epochs", defaults.epochs)?,
                alpha: float(&flags, "alpha", defaults.alpha)?,
                beta: float(&flags, "beta", defaults.beta)?,
                l1: float(&flags, "l1", defaults.l1)?,
                l2: float(&flags, "l2", defaults.l2)?,
            };
            let output = PathBuf::from(required(&flags, "out")?);
            let mut rows = read_rows(&PathBuf::from(required(&flags, "data")?))?;
            if flags.contains_key("auxiliary-data") && flags.contains_key("hard-negatives") {
                return Err(input_error(
                    "use either --auxiliary-data or --hard-negatives, not both",
                ));
            }
            let auxiliary_repeat = integer(&flags, "auxiliary-repeat", 1)?;
            if !(1..=64).contains(&auxiliary_repeat)
                || (auxiliary_repeat != 1
                    && !flags.contains_key("auxiliary-data")
                    && !flags.contains_key("hard-negatives"))
            {
                return Err(input_error(
                    "--auxiliary-repeat must be 1..=64 and requires auxiliary data",
                ));
            }
            if let Some(path) = flags.get("auxiliary-data") {
                let auxiliary = read_rows(&PathBuf::from(path))?;
                for _ in 0..auxiliary_repeat {
                    rows.extend(auxiliary.iter().cloned());
                }
            }
            if let Some(path) = flags.get("hard-negatives") {
                let hard_negatives = read_rows(&PathBuf::from(path))?;
                for _ in 0..auxiliary_repeat {
                    rows.extend(hard_negatives.iter().cloned());
                }
            }
            let audit = audit_rows(&rows);
            let (model, report) = train(&rows, &config)?;
            write_model(&output, &model)?;
            write_train_report(&output.with_extension("train.json"), &report)?;
            write_data_audit(&output.with_extension("data-audit.json"), &audit)?;
            println!(
                "trained cases={} rows={} positives={} epochs={} dimension={} nonzero={} log_loss={:.6}",
                report.train_cases,
                report.train_rows,
                report.positive_rows,
                report.epochs,
                report.dimension,
                report.nonzero_weights,
                report.final_log_loss
            );
        }
        "predict" => {
            let model = read_model(&PathBuf::from(required(&flags, "model")?))?;
            let rows = read_rows(&PathBuf::from(required(&flags, "data")?))?;
            let split = flags.get("split").map(String::as_str).unwrap_or("all");
            if !matches!(split, "train" | "validation" | "test" | "all") {
                return Err(input_error("split must be train, validation, test, or all"));
            }
            let report = write_predictions(
                &PathBuf::from(required(&flags, "out")?),
                &rows,
                &model,
                split,
            )?;
            println!(
                "predicted split={} cases={} top1={:.2}% recall3={:.2}% mrr={:.4}",
                split,
                report.cases,
                ratio(report.top1, report.cases) * 100.0,
                ratio(report.recall3, report.cases) * 100.0,
                report.mrr()
            );
        }
        "evaluate" => {
            let model = read_model(&PathBuf::from(required(&flags, "model")?))?;
            let rows = read_rows(&PathBuf::from(required(&flags, "data")?))?;
            let split = flags.get("split").map(String::as_str).unwrap_or("test");
            if !matches!(split, "train" | "validation" | "test" | "all") {
                return Err(input_error("split must be train, validation, test, or all"));
            }
            let output = PathBuf::from(required(&flags, "out")?);
            fs::create_dir_all(&output)?;
            write_data_audit(&output.join("data-audit.json"), &audit_rows(&rows))?;
            let report = write_predictions(&output.join("predictions.tsv"), &rows, &model, split)?;
            write_score_report(&output.join("evaluation.json"), split, &report)?;
            println!(
                "evaluated split={} cases={} top1={:.2}% base_top1={:.2}% improved={} regressed={} mrr={:.4} base_mrr={:.4} ece={:.4}",
                split,
                report.cases,
                ratio(report.top1, report.cases) * 100.0,
                ratio(report.base_top1, report.cases) * 100.0,
                report.improved_cases,
                report.regressed_cases,
                report.mrr(),
                report.base_mrr(),
                report.expected_calibration_error()
            );
        }
        "evaluate-exact-context" => {
            let model = read_model(&PathBuf::from(required(&flags, "model")?))?;
            let guard_model = flags
                .get("guard-model")
                .map(|path| read_model(&PathBuf::from(path)))
                .transpose()?;
            let context_index = flags
                .get("context-index")
                .map(|path| ExactContextIndex::read(&PathBuf::from(path)))
                .transpose()?;
            let rows = read_rows(&PathBuf::from(required(&flags, "data")?))?;
            let split = flags.get("split").map(String::as_str).unwrap_or("test");
            if !matches!(split, "validation" | "test" | "all") {
                return Err(input_error(
                    "split must be validation, test, or all for exact-context evaluation",
                ));
            }
            let report = evaluate_exact_context(
                &rows,
                &model,
                guard_model.as_ref(),
                context_index.as_ref(),
                split,
            )?;
            write_exact_context_report(&PathBuf::from(required(&flags, "out")?), split, &report)?;
            println!(
                "evaluated exact-context split={} cases={} top1={:.2}% base_top1={:.2}% activated={} improved={} regressed={}",
                split,
                report.cases,
                ratio(report.top1, report.cases) * 100.0,
                ratio(report.base_top1, report.cases) * 100.0,
                report.activated,
                report.improved,
                report.regressed,
            );
        }
        "explain" => {
            let model = read_model(&PathBuf::from(required(&flags, "model")?))?;
            let rows = read_rows(&PathBuf::from(required(&flags, "data")?))?;
            let case_id = required(&flags, "case-id")?;
            let top_features = integer(&flags, "top-features", 12)?;
            let selected: Vec<_> = rows.iter().filter(|row| row.case_id == case_id).collect();
            if selected.is_empty() {
                return Err(input_error(format!("case ID not found: {case_id}")));
            }
            let mut output =
                String::from("candidate\tscore\tfeature\tvalue\tweight\tcontribution\n");
            for row in selected {
                let score = model.score(row);
                for explanation in model.explain(row).into_iter().take(top_features) {
                    output.push_str(&format!(
                        "{}\t{:.9}\t{}\t{:.6}\t{:.6}\t{:.6}\n",
                        clean(&row.candidate),
                        score,
                        clean(&explanation.name),
                        explanation.value,
                        explanation.weight,
                        explanation.contribution
                    ));
                }
            }
            if let Some(path) = flags.get("out") {
                fs::write(path, output)?;
            } else {
                print!("{output}");
            }
        }
        "score-generation" => {
            let model = read_model(&PathBuf::from(required(&flags, "model")?))?;
            let context = required(&flags, "context")?;
            let pinyin = required(&flags, "pinyin")?;
            let candidates = required(&flags, "candidates")?;
            for (base_index, candidate) in candidates.split('|').enumerate() {
                if candidate.is_empty() {
                    return Err(input_error("candidates must not contain empty values"));
                }
                let score = model.score_generation(CandidateGenerationFeatures {
                    context: &context,
                    raw_pinyin: &pinyin,
                    candidate,
                    base_weight: 1.0,
                    base_rank: base_index + 1,
                    input_mode: "exact",
                    correction_kind: "none",
                    correction_cost: 0,
                    correction_count: 0,
                    segment_count: 1,
                });
                println!("{}\t{score:.9}", clean(candidate));
            }
        }
        "inspect" => {
            let model = read_model(&PathBuf::from(required(&flags, "model")?))?;
            println!(
                "{{\"schema\":\"cnime-ftrl-model-inspect-v1\",\"feature_schema\":{},\"dimension\":{},\"nonzero_weights\":{}}}",
                model.feature_schema,
                model.dimension,
                model.weights.len()
            );
        }
        "compact" => {
            let model = read_model(&PathBuf::from(required(&flags, "model")?))?;
            let out = PathBuf::from(required(&flags, "out")?);
            write_compact_model(&out, &model)?;
            if read_model(&out)?.weights != model.weights {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "compact model does not read back the same weights",
                ));
            }
            println!(
                "{{\"schema\":\"cnime-ftrl-compact-v1\",\"weights\":{},\"bytes\":{}}}",
                model.weights.len(),
                fs::metadata(&out)?.len()
            );
        }
        _ => {
            eprint!("{}", usage());
            return Err(input_error(format!("unknown command: {command}")));
        }
    }
    Ok(())
}

fn ratio(value: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        value as f64 / total as f64
    }
}

fn clean(value: &str) -> String {
    value.replace(['\t', '\r', '\n'], " ")
}

fn input_error(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(2);
    }
}
