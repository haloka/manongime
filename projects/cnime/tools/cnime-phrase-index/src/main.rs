use std::collections::BTreeMap;
use std::env;
use std::fs::File;
use std::io;
use std::path::PathBuf;

fn usage() -> &'static str {
    concat!(
        "cnime-phrase-index commands:\n",
        "  inspect --index FILE --out FILE [--audit true|false]\n",
        "  parity --index FILE --fixture FILE --out FILE\n",
        "  benchmark --index FILE --fixture FILE --out FILE [--iterations N]\n",
        "  batch-evaluate --index FILE --input FILE --out FILE [--ranker FILE] [--calibration FILE]\n",
        "  product-predict --index FILE --ranker FILE --calibration FILE --ranker-sha SHA256 [--tokenizer FILE] --domain NAME (--context TOKEN|TOKEN | --context-text TEXT) --span 1|2|3 --limit N --out FILE\n",
        "  continuation-predict --index FILE --ranker FILE --calibration FILE --ranker-sha SHA256 --context TOKEN|TOKEN --out FILE\n"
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
        let value = arguments.get(index + 1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("missing value for {key}"),
            )
        })?;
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
    let arguments = env::args().skip(1).collect::<Vec<_>>();
    let Some(command) = arguments.first() else {
        eprint!("{}", usage());
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing command",
        ));
    };
    if matches!(command.as_str(), "-h" | "--help" | "help") {
        print!("{}", usage());
        return Ok(());
    }
    let flags = parse_flags(&arguments[1..])?;
    let index = PathBuf::from(required(&flags, "index")?);
    let output = PathBuf::from(required(&flags, "out")?);
    match command.as_str() {
        "inspect" => cnime_phrase_index::inspect(
            &index,
            &output,
            flags
                .get("audit")
                .map(|value| value.parse::<bool>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(false),
        ),
        "parity" => cnime_phrase_index::parity(
            &index,
            &PathBuf::from(required(&flags, "fixture")?),
            &output,
        ),
        "benchmark" => cnime_phrase_index::benchmark(
            &index,
            &PathBuf::from(required(&flags, "fixture")?),
            &output,
            flags
                .get("iterations")
                .map(|value| value.parse::<usize>())
                .transpose()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?
                .unwrap_or(10),
        ),
        "batch-evaluate" => cnime_phrase_index::batch::evaluate(
            &index,
            &PathBuf::from(required(&flags, "input")?),
            &output,
            flags.get("ranker").map(PathBuf::from).as_deref(),
            flags.get("calibration").map(PathBuf::from).as_deref(),
        ),
        "product-predict" => {
            let ranker = PathBuf::from(required(&flags, "ranker")?);
            let calibration = PathBuf::from(required(&flags, "calibration")?);
            let ranker_sha = required(&flags, "ranker-sha")?;
            let domain = required(&flags, "domain")?;
            let span = required(&flags, "span")?
                .parse::<u8>()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
            let limit = required(&flags, "limit")?
                .parse::<usize>()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
            let runtime = cnime_phrase_index::batch::ProductNextwordRuntime::open_with_tokenizer(
                &index,
                &ranker,
                &calibration,
                &ranker_sha,
                flags.get("tokenizer").map(PathBuf::from).as_deref(),
            )?;
            let context = match (flags.get("context"), flags.get("context-text")) {
                (Some(context), None) => context.split('|').map(str::to_owned).collect::<Vec<_>>(),
                (None, Some(context)) => runtime.tokenize_context(context),
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "provide exactly one of --context or --context-text",
                    ));
                }
            };
            let predictions = runtime.predict(&domain, &context, span, limit)?;
            serde_json::to_writer_pretty(File::create(output)?, &predictions)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        }
        "continuation-predict" => {
            let runtime = cnime_phrase_index::batch::ProductNextwordRuntime::open(
                &index,
                &PathBuf::from(required(&flags, "ranker")?),
                &PathBuf::from(required(&flags, "calibration")?),
                &required(&flags, "ranker-sha")?,
            )?;
            let context = required(&flags, "context")?
                .split('|')
                .map(str::to_owned)
                .collect::<Vec<_>>();
            let predictions = runtime.continuation_scores(&context)?;
            serde_json::to_writer_pretty(File::create(output)?, &predictions)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        }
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
