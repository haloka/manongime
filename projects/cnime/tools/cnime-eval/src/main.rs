use cnime_eval::{error_ledger, keystroke, metrics, models, rime};
use std::collections::BTreeMap;
use std::env;
use std::io;
use std::path::PathBuf;

fn usage() -> &'static str {
    concat!(
        "cnime-eval commands:\n",
        "  inspect-rime --source PATH --source-revision REV --out PATH\n",
        "  eval-lexicon --source PATH --cases FILE --out PATH\n",
        "  score-ranking --predictions FILE --out PATH\n",
        "  score-next-word --predictions FILE --out PATH\n",
        "  score-keystrokes --cases FILE --snapshots FILE --out PATH\n",
        "  build-error-ledger --cases FILE --snapshot-rounds FILE1;...;FILE5 --deadline-rounds FILE1;...;FILE5 --diagnostics FILE --out PATH\n",
        "  assess-models --manifest FILE --policy FILE --out PATH\n"
    )
}

fn parse_flags(arguments: &[String]) -> io::Result<BTreeMap<String, String>> {
    let mut flags = BTreeMap::new();
    let mut index = 0;
    while index < arguments.len() {
        let key = &arguments[index];
        if !key.starts_with("--") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unexpected argument: {key}"),
            ));
        }
        let Some(value) = arguments.get(index + 1) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("missing value for {key}"),
            ));
        };
        flags.insert(key.trim_start_matches("--").to_owned(), value.clone());
        index += 2;
    }
    Ok(flags)
}

fn required(flags: &BTreeMap<String, String>, name: &str) -> io::Result<String> {
    flags
        .get(name)
        .cloned()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("missing --{name}")))
}

fn run() -> io::Result<()> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let Some(command) = arguments.first() else {
        eprint!("{}", usage());
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing command",
        ));
    };
    if command == "help" || command == "--help" || command == "-h" {
        print!("{}", usage());
        return Ok(());
    }
    let flags = parse_flags(&arguments[1..])?;

    match command.as_str() {
        "inspect-rime" => {
            let source = PathBuf::from(required(&flags, "source")?);
            let revision = flags
                .get("source-revision")
                .map(String::as_str)
                .unwrap_or("unknown");
            let output = PathBuf::from(required(&flags, "out")?);
            let report = rime::inspect(&source, revision)?;
            rime::write_inspection(&report, &output)?;
            println!(
                "inspected {} entries from {} file(s); {} issue(s)",
                report.entries,
                report.files.len(),
                report.issue_count
            );
        }
        "eval-lexicon" => {
            let source = PathBuf::from(required(&flags, "source")?);
            let cases = PathBuf::from(required(&flags, "cases")?);
            let output = PathBuf::from(required(&flags, "out")?);
            let summary = rime::evaluate_lexicon(&source, &cases, &output)?;
            println!(
                "lexicon cases={} top1={:.2}% recall@10={:.2}% mrr={:.4}",
                summary.cases,
                if summary.cases == 0 {
                    0.0
                } else {
                    summary.top1 as f64 * 100.0 / summary.cases as f64
                },
                if summary.cases == 0 {
                    0.0
                } else {
                    summary.recall10 as f64 * 100.0 / summary.cases as f64
                },
                summary.mrr()
            );
        }
        "score-ranking" | "score-next-word" => {
            let predictions = PathBuf::from(required(&flags, "predictions")?);
            let output = PathBuf::from(required(&flags, "out")?);
            let summary =
                metrics::score_prediction_rows(metrics::read_prediction_rows(&predictions)?);
            let next_word = command == "score-next-word";
            let (stem, title) = if next_word {
                ("next-word-score", "下一词预测评分")
            } else {
                ("ranking-score", "候选重排评分")
            };
            metrics::write_score_outputs(&summary, &output, stem, title, next_word)?;
            println!("scored {} case(s), mrr={:.4}", summary.cases, summary.mrr());
        }
        "score-keystrokes" => {
            let cases = PathBuf::from(required(&flags, "cases")?);
            let snapshots = PathBuf::from(required(&flags, "snapshots")?);
            let output = PathBuf::from(required(&flags, "out")?);
            let summary = keystroke::score(
                keystroke::read_cases(&cases)?,
                keystroke::read_snapshot_rows(&snapshots)?,
            )?;
            keystroke::write_outputs(&summary, &output)?;
            println!(
                "scored {} keystroke case(s), top1={:.2}% ksr={:.2}%",
                summary.overall.cases,
                summary.overall.final_top1_rate() * 100.0,
                summary.overall.keystroke_saving_rate() * 100.0
            );
        }
        "build-error-ledger" => {
            let cases = PathBuf::from(required(&flags, "cases")?);
            let diagnostics = PathBuf::from(required(&flags, "diagnostics")?);
            let output = PathBuf::from(required(&flags, "out")?);
            let round_paths: Vec<PathBuf> = required(&flags, "snapshot-rounds")?
                .split(';')
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .collect();
            let mut rounds = Vec::with_capacity(round_paths.len());
            for path in &round_paths {
                rounds.push(keystroke::read_snapshot_rows(path)?);
            }
            let mut diagnostic_rows = error_ledger::read_diagnostics(&diagnostics)?;
            if let Some(value) = flags.get("deadline-rounds") {
                let deadline_paths = value
                    .split(';')
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
                    .collect::<Vec<_>>();
                error_ledger::apply_deadline_rounds(&mut diagnostic_rows, &deadline_paths)?;
            }
            let ledger =
                error_ledger::build(keystroke::read_cases(&cases)?, rounds, diagnostic_rows)?;
            error_ledger::write_outputs(&ledger, &output)?;
            println!(
                "classified {} case(s) across {} identical round(s)",
                ledger.rows.len(),
                ledger.rounds
            );
        }
        "assess-models" => {
            let manifest = PathBuf::from(required(&flags, "manifest")?);
            let policy = PathBuf::from(required(&flags, "policy")?);
            let output = PathBuf::from(required(&flags, "out")?);
            let assessments = models::assess(
                models::read_manifest(&manifest)?,
                &models::read_policy(&policy)?,
            )?;
            models::write_outputs(&assessments, &output)?;
            println!("assessed {} model candidate(s)", assessments.len());
        }
        _ => {
            eprint!("{}", usage());
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown command: {command}"),
            ));
        }
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(2);
    }
}
