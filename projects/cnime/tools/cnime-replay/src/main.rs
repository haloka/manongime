use cnime_replay::replay_path;
use std::collections::BTreeMap;
use std::env;
use std::io;
use std::path::PathBuf;

fn usage() -> &'static str {
    "cnime-replay run --scenarios FILE_OR_DIR --lexicon FILE --out DIR [--top-k N]\n"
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
    if command != "run" {
        eprint!("{}", usage());
        return Err(input_error(format!("unknown command: {command}")));
    }
    let flags = flags(&arguments[1..])?;
    let top_k = flags
        .get("top-k")
        .map(|value| value.parse::<usize>())
        .transpose()
        .map_err(|error| input_error(format!("invalid --top-k: {error}")))?
        .unwrap_or(16);
    let report = replay_path(
        &PathBuf::from(required(&flags, "scenarios")?),
        &PathBuf::from(required(&flags, "lexicon")?),
        &PathBuf::from(required(&flags, "out")?),
        top_k,
    )?;
    println!(
        "replayed success={} scenarios={} events={} commits={}/{} stale={} locked={} invalid={} model_p95_ms={}",
        report.is_success(),
        report.scenarios,
        report.events,
        report.matched_commits,
        report.expected_commits,
        report.stale_model_results,
        report.interaction_locked_results,
        report.invalid_model_results,
        report.percentile_ms(0.95)
    );
    if !report.is_success() {
        return Err(input_error("replay acceptance failed"));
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
