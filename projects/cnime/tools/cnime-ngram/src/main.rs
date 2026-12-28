mod encode;
mod hybrid_train;
mod mkn;
mod train;

use cnime_ngram::{binary, evaluate, runtime};
use std::collections::BTreeMap;
use std::env;
use std::io;
use std::path::PathBuf;

fn usage() -> &'static str {
    concat!(
        "cnime-ngram commands:\n",
        "  encode --source DIR --out DIR --min-count N --max-vocab N\n",
        "  train --encoded FILE --vocab FILE --out DIR --order N --thresholds CSV --top-k N\n",
        "  train-mkn --encoded FILE --vocab FILE --out DIR --bigram-threshold N --trigram-threshold N --top-k N\n",
        "  train-hybrid --corpus FILE --vocab FILE --out FILE [--lexicon-prior FILE] [--max-word-vocab N] [--chat-corpus FILE] [--chat-repeat N] [--max-word-bi N] [--max-word-tri N] [--max-char-bi N] [--max-char-tri N]\n",
        "  evaluate-mkn --model DIR --encoded FILE --out FILE\n",
        "  audit-mkn --model DIR --out FILE\n",
        "  evaluate --model DIR --encoded FILE --out FILE [--max-order N] [--strategy highest|backoff-union|interpolated] [--order-weight F] [--candidate-k N]\n",
        "  export-distillation --model DIR --encoded FILE --out FILE --report FILE [--max-order N] [--top-k N] [--order-weight F] [--temperature F]\n",
        "  export-ranking --model DIR --encoded FILE --vocab FILE --out FILE --split NAME --sample-modulus N --max-cases N [--candidate-k N] [--require-target true|false] [--continuation-tokens N] [--beam-width N] [--single-token-slots N] [--diverse-prefixes true|false] [--length-reward F]\n",
        "  benchmark --model DIR --encoded FILE --out FILE --max-cases N [--max-order N]\n",
        "  benchmark-runtime --model DIR --encoded FILE --out FILE --max-cases N [--max-order N] [--candidate-k N] [--batch-size N] [--cache-entries N]\n",
        "  benchmark-int8-shortlist --model-out FILE --out FILE --cases N --candidates N --features N [--rank-limit N]\n"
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

fn number<T>(flags: &BTreeMap<String, String>, name: &str) -> io::Result<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let value = required(flags, name)?;
    value.parse::<T>().map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid --{name} value {value}: {error}"),
        )
    })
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
    if matches!(command.as_str(), "help" | "--help" | "-h") {
        print!("{}", usage());
        return Ok(());
    }
    let flags = parse_flags(&arguments[1..])?;
    match command.as_str() {
        "encode" => encode::run(
            &PathBuf::from(required(&flags, "source")?),
            &PathBuf::from(required(&flags, "out")?),
            number(&flags, "min-count")?,
            number(&flags, "max-vocab")?,
        ),
        "train" => {
            let thresholds = required(&flags, "thresholds")?
                .split(',')
                .map(|value| {
                    value.trim().parse::<u32>().map_err(|error| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("invalid threshold {value}: {error}"),
                        )
                    })
                })
                .collect::<io::Result<Vec<_>>>()?;
            train::run(
                &PathBuf::from(required(&flags, "encoded")?),
                &PathBuf::from(required(&flags, "vocab")?),
                &PathBuf::from(required(&flags, "out")?),
                number(&flags, "order")?,
                &thresholds,
                number(&flags, "top-k")?,
            )
        }
        "train-mkn" => mkn::train(
            &PathBuf::from(required(&flags, "encoded")?),
            &PathBuf::from(required(&flags, "vocab")?),
            &PathBuf::from(required(&flags, "out")?),
            number(&flags, "bigram-threshold")?,
            number(&flags, "trigram-threshold")?,
            number(&flags, "top-k")?,
        ),
        "train-hybrid" => hybrid_train::run_with_lexicon_prior(
            &PathBuf::from(required(&flags, "corpus")?),
            &PathBuf::from(required(&flags, "vocab")?),
            &PathBuf::from(required(&flags, "out")?),
            flags.get("chat-corpus").map(PathBuf::from),
            flags.get("chat-repeat").and_then(|v| v.parse().ok()).unwrap_or(1),
            flags.get("lexicon-prior").map(PathBuf::from),
            flags.get("max-word-vocab").and_then(|v| v.parse().ok()).unwrap_or(500_000),
            flags.get("max-word-bi").and_then(|v| v.parse().ok()).unwrap_or(3_000_000),
            flags.get("max-word-tri").and_then(|v| v.parse().ok()).unwrap_or(4_000_000),
            flags.get("max-char-bi").and_then(|v| v.parse().ok()).unwrap_or(600_000),
            flags.get("max-char-tri").and_then(|v| v.parse().ok()).unwrap_or(2_200_000),
        ),
        "evaluate-mkn" => mkn::evaluate(
            &PathBuf::from(required(&flags, "model")?),
            &PathBuf::from(required(&flags, "encoded")?),
            &PathBuf::from(required(&flags, "out")?),
        ),
        "audit-mkn" => mkn::audit(
            &PathBuf::from(required(&flags, "model")?),
            &PathBuf::from(required(&flags, "out")?),
        ),
        "evaluate" => {
            let maximum_order = flags
                .get("max-order")
                .map(|value| {
                    value.parse::<usize>().map_err(|error| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("invalid --max-order value {value}: {error}"),
                        )
                    })
                })
                .transpose()?
                .unwrap_or(5);
            let strategy = flags
                .get("strategy")
                .map(String::as_str)
                .unwrap_or("highest");
            let order_weight = flags
                .get("order-weight")
                .map(|value| {
                    value.parse::<f64>().map_err(|error| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("invalid --order-weight value {value}: {error}"),
                        )
                    })
                })
                .transpose()?
                .unwrap_or(1.5);
            evaluate::run(
                &PathBuf::from(required(&flags, "model")?),
                &PathBuf::from(required(&flags, "encoded")?),
                &PathBuf::from(required(&flags, "out")?),
                maximum_order,
                strategy,
                order_weight,
                flags
                    .get("candidate-k")
                    .map(|value| value.parse::<usize>())
                    .transpose()
                    .map_err(|error| {
                        io::Error::new(io::ErrorKind::InvalidInput, error.to_string())
                    })?
                    .unwrap_or(3),
            )
        }
        "export-distillation" => evaluate::export_distillation(
            &PathBuf::from(required(&flags, "model")?),
            &PathBuf::from(required(&flags, "encoded")?),
            &PathBuf::from(required(&flags, "out")?),
            &PathBuf::from(required(&flags, "report")?),
            flags
                .get("max-order")
                .map(|value| value.parse::<usize>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(5),
            flags
                .get("top-k")
                .map(|value| value.parse::<usize>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(8),
            flags
                .get("order-weight")
                .map(|value| value.parse::<f64>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(1.5),
            flags
                .get("temperature")
                .map(|value| value.parse::<f64>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(1.0),
        ),
        "export-ranking" => evaluate::export_ranking(
            &PathBuf::from(required(&flags, "model")?),
            &PathBuf::from(required(&flags, "encoded")?),
            &PathBuf::from(required(&flags, "vocab")?),
            &PathBuf::from(required(&flags, "out")?),
            &required(&flags, "split")?,
            number(&flags, "sample-modulus")?,
            number(&flags, "max-cases")?,
            flags
                .get("candidate-k")
                .map(|value| value.parse::<usize>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(16),
            flags
                .get("require-target")
                .map(|value| value.parse::<bool>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(false),
            flags
                .get("continuation-tokens")
                .map(|value| value.parse::<usize>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(1),
            flags
                .get("beam-width")
                .map(|value| value.parse::<usize>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(16),
            flags
                .get("single-token-slots")
                .map(|value| value.parse::<usize>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or_else(|| {
                    let candidate_limit = flags
                        .get("candidate-k")
                        .and_then(|value| value.parse::<usize>().ok())
                        .unwrap_or(32);
                    (candidate_limit * 3 / 4).max(1)
                }),
            flags
                .get("diverse-prefixes")
                .map(|value| value.parse::<bool>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(false),
            flags
                .get("length-reward")
                .map(|value| value.parse::<f32>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(1.05),
        ),
        "benchmark" => evaluate::benchmark(
            &PathBuf::from(required(&flags, "model")?),
            &PathBuf::from(required(&flags, "encoded")?),
            &PathBuf::from(required(&flags, "out")?),
            flags
                .get("max-order")
                .map(|value| value.parse::<usize>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(5),
            number(&flags, "max-cases")?,
        ),
        "benchmark-runtime" => runtime::benchmark(
            &PathBuf::from(required(&flags, "model")?),
            &PathBuf::from(required(&flags, "encoded")?),
            &PathBuf::from(required(&flags, "out")?),
            flags
                .get("max-order")
                .map(|value| value.parse::<usize>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(5),
            number(&flags, "max-cases")?,
            flags
                .get("candidate-k")
                .map(|value| value.parse::<usize>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(64),
            flags
                .get("batch-size")
                .map(|value| value.parse::<usize>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(256),
            flags
                .get("cache-entries")
                .map(|value| value.parse::<usize>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(65_536),
        ),
        "benchmark-int8-shortlist" => runtime::benchmark_int8_shortlist(
            &PathBuf::from(required(&flags, "model-out")?),
            &PathBuf::from(required(&flags, "out")?),
            number(&flags, "cases")?,
            number(&flags, "candidates")?,
            number(&flags, "features")?,
            flags
                .get("rank-limit")
                .map(|value| value.parse::<usize>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(16),
        ),
        _ => {
            eprint!("{}", usage());
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown command: {command}"),
            ))
        }
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(2);
    }
}
