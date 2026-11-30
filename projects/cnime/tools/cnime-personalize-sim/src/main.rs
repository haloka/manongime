use cnime_personalize_sim::{Config, Personalizer, run_scenario};
use std::collections::BTreeMap;
use std::env;
use std::io;
use std::path::PathBuf;

fn usage() -> &'static str {
    concat!(
        "cnime-personalize-sim commands:\n",
        "  run --scenario FILE --out DIR --snapshot FILE [--learning-rate F] [--half-life N] [--max-weight F] [--max-entries N]\n",
        "  inspect --snapshot FILE [--step N]\n"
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

fn integer(flags: &BTreeMap<String, String>, name: &str, default: usize) -> io::Result<usize> {
    flags
        .get(name)
        .map(|value| value.parse::<usize>())
        .transpose()
        .map_err(|error| input_error(format!("invalid --{name}: {error}")))
        .map(|value| value.unwrap_or(default))
}

fn number(flags: &BTreeMap<String, String>, name: &str, default: f32) -> io::Result<f32> {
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
    let flags = flags(&arguments[1..])?;
    match command.as_str() {
        "run" => {
            let defaults = Config::default();
            let config = Config {
                learning_rate: number(&flags, "learning-rate", defaults.learning_rate)?,
                half_life_steps: number(&flags, "half-life", defaults.half_life_steps)?,
                max_abs_weight: number(&flags, "max-weight", defaults.max_abs_weight)?,
                max_entries: integer(&flags, "max-entries", defaults.max_entries)?,
            };
            let report = run_scenario(
                &PathBuf::from(required(&flags, "scenario")?),
                &PathBuf::from(required(&flags, "out")?),
                &PathBuf::from(required(&flags, "snapshot")?),
                config,
            )?;
            println!(
                "simulated success={} events={} expectations={}/{} corrections={} undos={} clears={} private_suppressed={} no_context_suppressed={} entries={} max_weight={:.6}",
                report.success(),
                report.events,
                report.matched_expectations,
                report.expectations,
                report.corrections,
                report.undos,
                report.clears,
                report.suppressed_private,
                report.suppressed_no_context,
                report.final_entries,
                report.max_abs_effective_weight
            );
            if !report.success() {
                return Err(input_error("personalization scenario acceptance failed"));
            }
        }
        "inspect" => {
            let model = Personalizer::read_snapshot(&PathBuf::from(required(&flags, "snapshot")?))?;
            let step = integer(&flags, "step", 0)? as u64;
            println!(
                "entries={} max_abs_effective_weight={:.8}",
                model.entry_count(),
                model.max_abs_effective_weight(step)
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
