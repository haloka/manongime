use cnime_lexicon::{
    DEFAULT_BEAM_WIDTH, IncrementalDecoder, TolerancePolicy, compile_source,
    compile_source_with_overlays, load,
};
use ime_lexicon::{
    LayeredSourceEntry, LexiconLayerRole, SourceEntry, compact, compact_v5, encode,
    encode_layered_v5, encode_v5,
};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

mod measure;

fn usage() -> &'static str {
    concat!(
        "cnime-lexicon commands:\n",
        "  compile --source FILE_OR_DIR [--overlay FILE_OR_DIR] [--processed-overlay FILE_OR_DIR] --out FILE\n",
        "  compile-abbreviations --model FILE --out FILE [--max-word-syllables N] [--top-per-key N] [--minimum-weight N]\n",
        "  compact --model FILE --out FILE\n",
        "  compact-v5 --model FILE --out FILE\n",
        "  inspect --model FILE\n",
        "  stats --model FILE\n",
        "  audit-terms --model FILE --terms FILE --out DIR\n",
        "  segment --model FILE --pinyin TEXT [--max-paths N]\n",
        "  query --model FILE --pinyin TEXT [--top-k N]\n",
        "  query-key --model FILE --pinyin TEXT [--top-k N]\n",
        "  decode --model FILE --pinyin TEXT [--top-k N] [--beam-width N]\n",
        "  decode-abbreviation --model FILE --pinyin TEXT [--top-k N] [--beam-width N]\n",
        "  resolve --model FILE --pinyin TEXT [--top-k N] [--beam-width N] [--tolerance enabled|disabled]\n",
        "  evaluate --model FILE --cases FILE --out DIR [--top-k N] [--beam-width N]\n",
        "  calibrate-boundaries --model FILE --cases JSONL --out DIR (requires calibration feature)\n",
        "  benchmark --model FILE --cases FILE --out DIR [--load-iterations N] [--iterations N] [--top-k N] [--beam-width N]\n",
        "  benchmark-keypath --model FILE --pinyin TEXT --out DIR [--iterations N] [--top-k N] [--beam-width N]\n",
        "  benchmark-core-keypath --model FILE --pinyin TEXT --expected TEXT --out DIR [--iterations N] [--expected-rank-max N] [--tolerance enabled|disabled]\n"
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

fn number(flags: &BTreeMap<String, String>, name: &str, default: usize) -> io::Result<usize> {
    flags
        .get(name)
        .map(|value| {
            value.parse::<usize>().map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid --{name} value {value}: {error}"),
                )
            })
        })
        .transpose()
        .map(|value| value.unwrap_or(default))
}

fn decimal(flags: &BTreeMap<String, String>, name: &str, default: f32) -> io::Result<f32> {
    flags
        .get(name)
        .map(|value| {
            value.parse::<f32>().map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid --{name} value {value}: {error}"),
                )
            })
        })
        .transpose()
        .map(|value| value.unwrap_or(default))
}

fn enabled(flags: &BTreeMap<String, String>, name: &str, default: bool) -> io::Result<bool> {
    flags
        .get(name)
        .map(|value| match value.as_str() {
            "enabled" => Ok(true),
            "disabled" => Ok(false),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid --{name} value {value}; expected enabled or disabled"),
            )),
        })
        .transpose()
        .map(|value| value.unwrap_or(default))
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
        #[cfg(feature = "calibration")]
        "calibrate-boundaries" => measure::calibrate_boundaries(
            &PathBuf::from(required(&flags, "model")?),
            &PathBuf::from(required(&flags, "cases")?),
            &PathBuf::from(required(&flags, "out")?),
            flags
                .get("policy-set")
                .map(String::as_str)
                .unwrap_or("boundary"),
        )?,
        "compile" => {
            let source = PathBuf::from(required(&flags, "source")?);
            let output = PathBuf::from(required(&flags, "out")?);
            let overlays = ["overlay", "processed-overlay"]
                .into_iter()
                .filter_map(|name| flags.get(name).map(PathBuf::from))
                .collect::<Vec<_>>();
            let report = if overlays.is_empty() {
                compile_source(&source, &output)
            } else {
                compile_source_with_overlays(&source, &overlays, &output)
            }?;
            println!(
                "compiled files={} rows={} accepted={} skipped_missing_pinyin={} duplicates={} entries={} bytes={} recall_only_rows={} recall_only_entries={}",
                report.source_files,
                report.source_rows,
                report.accepted_rows,
                report.skipped_missing_pinyin,
                report.duplicate_rows,
                report.output_entries,
                report.output_bytes,
                report.recall_only_rows,
                report.recall_only_entries
            );
        }
        "compile-abbreviations" => {
            let model = PathBuf::from(required(&flags, "model")?);
            let output = PathBuf::from(required(&flags, "out")?);
            let format = flags.get("format").map(String::as_str).unwrap_or("v4");
            let lexicon = load(&model)?;
            let entries = lexicon.abbreviation_entries(
                number(&flags, "max-word-syllables", 8)?,
                number(&flags, "top-per-key", 512)?,
                decimal(&flags, "minimum-weight", 2_000.0)?,
            )?;
            let bytes = if format == "v5" {
                encode_v5(&entries)?
            } else {
                encode(&entries)?
            };
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&output, &bytes)?;
            println!(
                "compiled abbreviation_entries={} bytes={}",
                entries.len(),
                bytes.len()
            );
        }
        "compact" => {
            let model = PathBuf::from(required(&flags, "model")?);
            let output = PathBuf::from(required(&flags, "out")?);
            let source = fs::read(&model)?;
            // compact() accepts its output only after every key and entry read back unchanged.
            let bytes = compact(&source)?;
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&output, &bytes)?;
            println!(
                "compacted bytes_before={} bytes_after={}",
                source.len(),
                bytes.len()
            );
        }
        "compact-v5" => {
            let model = PathBuf::from(required(&flags, "model")?);
            let output = PathBuf::from(required(&flags, "out")?);
            let source = fs::read(&model)?;
            let bytes = compact_v5(&source)?;
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&output, &bytes)?;
            println!(
                "compacted_v5 bytes_before={} bytes_after={}",
                source.len(),
                bytes.len()
            );
        }
        "export-tsv" => {
            let model = PathBuf::from(required(&flags, "model")?);
            let output = PathBuf::from(required(&flags, "out")?);
            let lexicon = load(&model)?;
            let entries = lexicon.export_tsv(&output)?;
            println!("exported entries={entries} out={}", output.display());
        }
        "compile-v5" => {
            use std::io::BufRead;
            let source = PathBuf::from(required(&flags, "source")?);
            let output = PathBuf::from(required(&flags, "out")?);
            let file = fs::File::open(&source)?;
            let mut entries = Vec::new();
            for line in std::io::BufReader::new(file).lines() {
                let line = line?;
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let mut cols = line.split('\t');
                let pinyin = cols.next().unwrap_or("");
                let term = cols.next().unwrap_or("");
                let weight: f32 = cols
                    .next()
                    .and_then(|w| w.parse().ok())
                    .unwrap_or(100.0);
                let role = match cols.next().unwrap_or("trusted") {
                    "recall_only" | "recall-only" => LexiconLayerRole::RecallOnly,
                    _ => LexiconLayerRole::Trusted,
                };
                if !pinyin.is_empty() && !term.is_empty() && weight.is_finite() && weight >= 0.0 {
                    entries.push(LayeredSourceEntry {
                        entry: SourceEntry {
                            term: term.to_owned(),
                            pinyin: pinyin.to_owned(),
                            weight,
                        },
                        role,
                    });
                }
            }
            let bytes = encode_layered_v5(&entries)?;
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&output, &bytes)?;
            println!("compiled_v5 entries={} bytes={}", entries.len(), bytes.len());
        }
        "inspect" => {
            let lexicon = load(&PathBuf::from(required(&flags, "model")?))?;
            println!(
                "format={} entries={} keys={} syllables={} key_lookup_bytes={}",
                lexicon.format_version(),
                lexicon.entry_count(),
                lexicon.key_count(),
                lexicon.syllable_count(),
                lexicon.key_lookup_bytes()
            );
        }
        "stats" => {
            let lexicon = load(&PathBuf::from(required(&flags, "model")?))?;
            let statistics = lexicon.statistics()?;
            println!(
                "entries={} keys={} syllables={}",
                statistics.entries, statistics.keys, statistics.syllables
            );
            println!("term_characters\tentries");
            for (length, entries) in statistics.term_character_counts {
                println!("{length}\t{entries}");
            }
            println!("pinyin_syllables\tentries");
            for (length, entries) in statistics.pinyin_syllable_counts {
                println!("{length}\t{entries}");
            }
        }
        "audit-terms" => {
            audit_terms(
                &PathBuf::from(required(&flags, "model")?),
                &PathBuf::from(required(&flags, "terms")?),
                &PathBuf::from(required(&flags, "out")?),
            )?;
        }
        "segment" => {
            let lexicon = load(&PathBuf::from(required(&flags, "model")?))?;
            for path in lexicon.segment(
                &required(&flags, "pinyin")?,
                number(&flags, "max-paths", 16)?,
            )? {
                println!("{}", path.join(" "));
            }
        }
        "query" => {
            let lexicon = load(&PathBuf::from(required(&flags, "model")?))?;
            for (rank, candidate) in lexicon
                .query(&required(&flags, "pinyin")?, number(&flags, "top-k", 10)?)?
                .iter()
                .enumerate()
            {
                println!(
                    "{}\t{}\t{}\t{:.6}\t{:016x}\tcoverage={}/{}\tterms={}\tterm_pinyin={}",
                    rank + 1,
                    candidate.term,
                    candidate.pinyin,
                    candidate.weight,
                    candidate.stable_id,
                    candidate.lexical_coverage.covered_syllables,
                    candidate.lexical_coverage.total_syllables,
                    candidate.terms.join("|"),
                    candidate.term_pinyin.join("|")
                );
            }
        }
        "query-key" => {
            let lexicon = load(&PathBuf::from(required(&flags, "model")?))?;
            for (rank, candidate) in lexicon
                .query_dictionary_key(&required(&flags, "pinyin")?, number(&flags, "top-k", 10)?)?
                .iter()
                .enumerate()
            {
                println!(
                    "{}\t{}\t{}\t{:.6}\t{:016x}",
                    rank + 1,
                    candidate.term,
                    candidate.pinyin,
                    candidate.weight,
                    candidate.stable_id
                );
            }
        }
        "decode" => {
            let lexicon = load(&PathBuf::from(required(&flags, "model")?))?;
            for (rank, result) in lexicon
                .decode(
                    &required(&flags, "pinyin")?,
                    number(&flags, "top-k", 10)?,
                    number(&flags, "beam-width", DEFAULT_BEAM_WIDTH)?,
                )?
                .iter()
                .enumerate()
            {
                println!(
                    "{}\t{}\t{:.6}\t{}\t{}",
                    rank + 1,
                    result.text,
                    result.score,
                    result.pinyin,
                    result.terms.join("|")
                );
            }
        }
        "decode-abbreviation" => {
            let lexicon = load(&PathBuf::from(required(&flags, "model")?))?;
            for (rank, result) in lexicon
                .decode_abbreviation(
                    &required(&flags, "pinyin")?,
                    number(&flags, "top-k", 10)?,
                    number(&flags, "beam-width", DEFAULT_BEAM_WIDTH)?,
                )?
                .iter()
                .enumerate()
            {
                println!(
                    "{}\t{}\t{:.6}\t{}\t{}",
                    rank + 1,
                    result.text,
                    result.score,
                    result.pinyin,
                    result.terms.join("|")
                );
            }
        }
        "resolve" => {
            let lexicon = load(&PathBuf::from(required(&flags, "model")?))?;
            let input = required(&flags, "pinyin")?;
            let policy = if enabled(&flags, "tolerance", true)? {
                TolerancePolicy::joint_v1()
            } else {
                TolerancePolicy::disabled()
            };
            let mut decoder = IncrementalDecoder::default();
            let Some(resolution) = decoder.resolve_with_policy(
                &lexicon,
                &input,
                number(&flags, "top-k", 10)?,
                number(&flags, "beam-width", DEFAULT_BEAM_WIDTH)?,
                policy,
            )?
            else {
                println!("resolution=none");
                return Ok(());
            };
            println!(
                "kind={:?}\tconsumed={}\tcorrections={}\tcost={}",
                resolution.kind,
                resolution.consumed_input_bytes,
                resolution.correction_count,
                resolution.correction_cost
            );
            if let Some(correction) = resolution.correction.as_ref() {
                println!(
                    "correction={:?}\ttyped={}\tcorrected={}",
                    correction.kind, correction.typed, correction.corrected_syllable
                );
            }
            for (rank, candidate) in resolution.candidates.iter().enumerate() {
                println!(
                    "{}\t{}\t{}\t{:.6}\t{:016x}\tcoverage={}/{}\tterms={}\tterm_pinyin={}",
                    rank + 1,
                    candidate.term,
                    candidate.pinyin,
                    candidate.weight,
                    candidate.stable_id,
                    candidate.lexical_coverage.covered_syllables,
                    candidate.lexical_coverage.total_syllables,
                    candidate.terms.join("|"),
                    candidate.term_pinyin.join("|")
                );
            }
        }
        "evaluate" => {
            measure::evaluate(
                &PathBuf::from(required(&flags, "model")?),
                &PathBuf::from(required(&flags, "cases")?),
                &PathBuf::from(required(&flags, "out")?),
                number(&flags, "top-k", 10)?,
                number(&flags, "beam-width", DEFAULT_BEAM_WIDTH)?,
            )?;
        }
        "benchmark" => {
            measure::benchmark(
                &PathBuf::from(required(&flags, "model")?),
                &PathBuf::from(required(&flags, "cases")?),
                &PathBuf::from(required(&flags, "out")?),
                number(&flags, "load-iterations", 5)?,
                number(&flags, "iterations", 200)?,
                number(&flags, "top-k", 10)?,
                number(&flags, "beam-width", DEFAULT_BEAM_WIDTH)?,
            )?;
        }
        "benchmark-keypath" => {
            measure::benchmark_keypath(
                &PathBuf::from(required(&flags, "model")?),
                &required(&flags, "pinyin")?,
                &PathBuf::from(required(&flags, "out")?),
                number(&flags, "iterations", 200)?,
                number(&flags, "top-k", 16)?,
                number(&flags, "beam-width", DEFAULT_BEAM_WIDTH)?,
            )?;
        }
        "benchmark-core-keypath" => {
            measure::benchmark_core_keypath(
                &PathBuf::from(required(&flags, "model")?),
                &required(&flags, "pinyin")?,
                &required(&flags, "expected")?,
                &PathBuf::from(required(&flags, "out")?),
                number(&flags, "iterations", 200)?,
                enabled(&flags, "tolerance", true)?,
                number(&flags, "expected-rank-max", 1)?,
            )?;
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

fn audit_terms(model: &Path, terms_path: &Path, output_dir: &Path) -> io::Result<()> {
    let input = fs::read_to_string(terms_path)?;
    let mut rows = Vec::<(String, String)>::new();
    for (line_index, line) in input.lines().enumerate() {
        if line_index == 0 {
            if line != "case_id\tterm" {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "term audit input must start with case_id<TAB>term",
                ));
            }
            continue;
        }
        if line.is_empty() {
            continue;
        }
        let fields = line.split('\t').collect::<Vec<_>>();
        if fields.len() != 2
            || fields.iter().any(|field| field.is_empty())
            || fields.iter().any(|field| field.contains(['\r', '\n']))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid term audit row at line {}", line_index + 1),
            ));
        }
        rows.push((fields[0].to_owned(), fields[1].to_owned()));
    }
    if rows.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "term audit input is empty",
        ));
    }

    let wanted = rows
        .iter()
        .map(|(_, term)| term.clone())
        .collect::<BTreeSet<_>>();
    let lexicon = load(model)?;
    let found = lexicon.existing_terms(&wanted)?;
    fs::create_dir_all(output_dir)?;
    let mut membership = String::from("case_id\tterm\tpresent\n");
    let mut oov_case_ids = Vec::<String>::new();
    for (case_id, term) in &rows {
        let present = found.contains(term);
        membership.push_str(case_id);
        membership.push('\t');
        membership.push_str(term);
        membership.push('\t');
        membership.push_str(if present { "1\n" } else { "0\n" });
        if !present {
            oov_case_ids.push(case_id.clone());
        }
    }
    let membership_path = output_dir.join("term-membership.tsv");
    fs::write(&membership_path, membership)?;
    let total = rows.len();
    let present = total - oov_case_ids.len();
    let summary = serde_json::json!({
        "schema": "cnime-lexical-oov-audit-v1",
        "status": "passed",
        "terms": total,
        "unique_terms": wanted.len(),
        "present": present,
        "oov": oov_case_ids.len(),
        "oov_rate": oov_case_ids.len() as f64 / total as f64,
        "oov_case_ids": oov_case_ids,
        "membership": membership_path,
        "lexicon_entries": lexicon.entry_count(),
        "lexicon_keys": lexicon.key_count(),
    });
    fs::write(
        output_dir.join("lexical-oov.json"),
        serde_json::to_vec_pretty(&summary).map_err(io::Error::other)?,
    )?;
    println!(
        "{}",
        serde_json::to_string(&summary).map_err(io::Error::other)?
    );
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(2);
    }
}
