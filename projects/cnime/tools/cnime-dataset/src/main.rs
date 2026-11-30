use cnime_dataset::{
    BuildOptions, HardNegativeOptions, RecallOptions, build, diagnose_traces, measure_recall,
    mine_insertion_hard_negatives, recall_report_json, validate_contrast,
};
use std::collections::BTreeMap;
use std::env;
use std::io;
use std::path::PathBuf;

fn usage() -> &'static str {
    concat!(
        "cnime-dataset commands:\n",
        "  build --source FILE_OR_DIR --lexicon FILE --out FILE [--domain NAME] [--source-class synthetic|licensed|consented-deidentified] [--context-chars N] [--top-k N] [--min-candidates N] [--max-cases N] [--sample-modulus N] [--sample-per-target-cap N] [--minimum-context-tokens N] [--final-target-only true|false]\n",
        "  mine-insertion-hard-negatives --ranking FILE --lexicon FILE --out FILE [--split train|validation|test] [--sample-modulus N] [--max-cases N] [--top-k N] [--two-insertions true|false] [--all-corrections true|false]\n",
        "  measure-recall --source FILE_OR_DIR --lexicon FILE --out FILE [--top-k N] [--max-tokens N]\n",
        "  validate-contrast --cases FILE --lexicon FILE\n",
        "  diagnose-traces --cases FILE --audit FILE --lexicon FILE --out FILE\n"
    )
}

fn flags(arguments: &[String]) -> io::Result<BTreeMap<String, String>> {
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

fn number(flags: &BTreeMap<String, String>, name: &str, default: usize) -> io::Result<usize> {
    flags
        .get(name)
        .map(|value| {
            value
                .parse::<usize>()
                .map_err(|error| input_error(format!("invalid --{name}: {error}")))
        })
        .transpose()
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
    let flags = flags(&arguments[1..])?;
    match command.as_str() {
        "build" => {
            let options = BuildOptions {
                domain: flags
                    .get("domain")
                    .cloned()
                    .unwrap_or_else(|| "unknown".to_owned()),
                source_class: flags
                    .get("source-class")
                    .cloned()
                    .unwrap_or_else(|| "synthetic".to_owned()),
                context_chars: number(&flags, "context-chars", 64)?,
                top_k: number(&flags, "top-k", 16)?,
                min_candidates: number(&flags, "min-candidates", 2)?,
                max_cases: number(&flags, "max-cases", 1_000_000)?,
                sample_modulus: number(&flags, "sample-modulus", 1)?,
                sample_per_target_cap: number(&flags, "sample-per-target-cap", 0)?,
                minimum_context_tokens: number(&flags, "minimum-context-tokens", 0)?,
                final_target_only: flags
                    .get("final-target-only")
                    .map(|value| value.parse::<bool>())
                    .transpose()
                    .map_err(|error| input_error(format!("invalid --final-target-only: {error}")))?
                    .unwrap_or(false),
            };
            let report = build(
                &PathBuf::from(required(&flags, "source")?),
                &PathBuf::from(required(&flags, "lexicon")?),
                &PathBuf::from(required(&flags, "out")?),
                &options,
            )?;
            println!(
                "built files={} lines={} tokens={} cases={} sampled_out={} sampled_target_types={} skipped_not_in_lexicon={} skipped_ambiguous={} skipped_few_candidates={}",
                report.files,
                report.lines,
                report.tokens,
                report.cases,
                report.sampled_out,
                report.sampled_target_types,
                report.skipped_not_in_lexicon,
                report.skipped_ambiguous_pronunciation,
                report.skipped_few_candidates
            );
        }
        "measure-recall" => {
            let options = RecallOptions {
                top_k: number(&flags, "top-k", 64)?,
                max_tokens: number(&flags, "max-tokens", 1_000_000)?,
            };
            let report = measure_recall(
                &PathBuf::from(required(&flags, "source")?),
                &PathBuf::from(required(&flags, "lexicon")?),
                &options,
            )?;
            let json = recall_report_json(&report, &options);
            let output = PathBuf::from(required(&flags, "out")?);
            if let Some(parent) = output.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&output, &json)?;
            print!("{json}");
        }
        "mine-insertion-hard-negatives" => {
            let options = HardNegativeOptions {
                source_split: flags
                    .get("split")
                    .cloned()
                    .unwrap_or_else(|| "train".to_owned()),
                sample_modulus: number(&flags, "sample-modulus", 8)?,
                maximum_cases: number(&flags, "max-cases", 50_000)?,
                top_k: number(&flags, "top-k", 16)?,
                include_two_insertions: flags
                    .get("two-insertions")
                    .map(|value| value.parse::<bool>())
                    .transpose()
                    .map_err(|error| input_error(format!("invalid --two-insertions: {error}")))?
                    .unwrap_or(true),
                all_corrections: flags
                    .get("all-corrections")
                    .map(|value| value.parse::<bool>())
                    .transpose()
                    .map_err(|error| input_error(format!("invalid --all-corrections: {error}")))?
                    .unwrap_or(false),
            };
            let report = mine_insertion_hard_negatives(
                &PathBuf::from(required(&flags, "ranking")?),
                &PathBuf::from(required(&flags, "lexicon")?),
                &PathBuf::from(required(&flags, "out")?),
                &options,
            )?;
            println!(
                "mined scanned={} sampled_source={} hard_cases={} one_insert={} two_insert={} not_recalled={} already_top1={}",
                report.scanned_cases,
                report.sampled_source_cases,
                report.generated_cases,
                report.one_insertion_cases,
                report.two_insertion_cases,
                report.skipped_target_not_recalled,
                report.skipped_target_already_top1,
            );
        }
        "validate-contrast" => {
            let report = validate_contrast(
                &PathBuf::from(required(&flags, "cases")?),
                &PathBuf::from(required(&flags, "lexicon")?),
            )?;
            println!(
                "validated cases={} ambiguous={} domains={} pinyin_groups={}",
                report.cases,
                report.ambiguous_cases,
                report.domains.len(),
                report.pinyin_groups.len()
            );
        }
        "diagnose-traces" => {
            let report = diagnose_traces(
                &PathBuf::from(required(&flags, "cases")?),
                &PathBuf::from(required(&flags, "audit")?),
                &PathBuf::from(required(&flags, "lexicon")?),
                &PathBuf::from(required(&flags, "out")?),
            )?;
            println!(
                "diagnosed cases={} lexicon_hits={} correction_paths={} generated={} survived_cost={}",
                report.cases,
                report.lexicon_hits,
                report.correction_paths,
                report.generated,
                report.survived_cost
            );
        }
        _ => {
            eprint!("{}", usage());
            return Err(input_error(format!("unknown command: {command}")));
        }
    }
    Ok(())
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
