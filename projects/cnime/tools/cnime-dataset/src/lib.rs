use cnime_lexicon::{
    Candidate, CorrectionKind, DEFAULT_BEAM_WIDTH, IncrementalDecoder, Lexicon,
    TargetDiagnosisRequest, TolerancePolicy, load,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

const MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_CONTEXT_CHARS: usize = 512;
const MAX_CANDIDATES: usize = 64;
const MAX_CASES: usize = 10_000_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TraceDiagnosticReport {
    pub cases: usize,
    pub lexicon_hits: usize,
    pub correction_paths: usize,
    pub generated: usize,
    pub survived_cost: usize,
}

#[derive(Debug, Clone)]
struct TraceTarget {
    case_id: String,
    raw_pinyin: String,
    target: String,
}

fn read_trace_targets(path: &Path) -> io::Result<Vec<TraceTarget>> {
    let source = fs::read_to_string(path)?;
    let mut result = Vec::new();
    let mut ids = BTreeSet::new();
    for (index, line) in source.lines().enumerate() {
        if index == 0 && line.starts_with("case_id\t") {
            continue;
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let fields = line.split('\t').collect::<Vec<_>>();
        if fields.len() != 9 {
            return Err(invalid(format!(
                "{}:{} expected 9 trace columns",
                path.display(),
                index + 1
            )));
        }
        if fields[0].is_empty() || !ids.insert(fields[0].to_owned()) {
            return Err(invalid(format!(
                "{}:{} empty or duplicate case_id",
                path.display(),
                index + 1
            )));
        }
        let raw_pinyin = fields[4].replace('|', "");
        if raw_pinyin.is_empty()
            || raw_pinyin.len() > 64
            || !raw_pinyin.bytes().all(|byte| byte.is_ascii_lowercase())
        {
            return Err(invalid(format!(
                "{}:{} invalid lowercase raw pinyin",
                path.display(),
                index + 1
            )));
        }
        result.push(TraceTarget {
            case_id: fields[0].to_owned(),
            raw_pinyin,
            target: fields[5].to_owned(),
        });
    }
    if result.is_empty() {
        return Err(invalid(format!(
            "{} contains no trace targets",
            path.display()
        )));
    }
    Ok(result)
}

fn read_trace_correction_kinds(path: &Path) -> io::Result<BTreeMap<String, String>> {
    let source = fs::read_to_string(path)?;
    let mut result = BTreeMap::new();
    for (index, line) in source.lines().enumerate() {
        if index == 0 && line.starts_with("case_id\t") {
            continue;
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let fields = line.split('\t').collect::<Vec<_>>();
        if fields.len() != 4
            || fields[0].is_empty()
            || fields[1].is_empty()
            || result
                .insert(fields[0].to_owned(), fields[1].to_owned())
                .is_some()
        {
            return Err(invalid(format!(
                "{}:{} invalid or duplicate trace audit row",
                path.display(),
                index + 1
            )));
        }
    }
    Ok(result)
}

pub fn diagnose_traces(
    cases_path: &Path,
    audit_path: &Path,
    lexicon_path: &Path,
    output_path: &Path,
) -> io::Result<TraceDiagnosticReport> {
    let cases = read_trace_targets(cases_path)?;
    let correction_kinds = read_trace_correction_kinds(audit_path)?;
    if correction_kinds.len() != cases.len() {
        return Err(invalid(format!(
            "trace audit count {} does not match cases {}",
            correction_kinds.len(),
            cases.len()
        )));
    }
    let lexicon = load(lexicon_path)?;
    let pronunciation_index = lexicon.pronunciation_index()?;
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut output = BufWriter::new(File::create(output_path)?);
    writeln!(
        output,
        "case_id\tcorrection_kind\tcorrection_path\tlexicon_hit\tcorrection_path_available\tgeneration_rank\tafter_cost_rank\tdeadline_exceeded"
    )?;
    let mut report = TraceDiagnosticReport::default();
    let mut decoder = IncrementalDecoder::default();
    for case in cases {
        let correction_kind = correction_kinds
            .get(&case.case_id)
            .ok_or_else(|| invalid(format!("missing audit row for case_id {}", case.case_id)))?;
        let pronunciations = pronunciation_index
            .get(&case.target)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let diagnostics = decoder.diagnose_target(
            &lexicon,
            TargetDiagnosisRequest {
                input: &case.raw_pinyin,
                target: &case.target,
                pronunciations,
                top_k: MAX_CANDIDATES,
                beam_width: DEFAULT_BEAM_WIDTH,
                tolerance: TolerancePolicy::joint_v1(),
            },
        )?;
        report.cases += 1;
        report.lexicon_hits += usize::from(diagnostics.lexicon_hit);
        report.correction_paths += usize::from(diagnostics.correction_path_available);
        report.generated += usize::from(diagnostics.generation_rank.is_some());
        report.survived_cost += usize::from(diagnostics.after_cost_rank.is_some());
        writeln!(
            output,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t0",
            case.case_id,
            correction_kind,
            diagnostics.correction_path,
            u8::from(diagnostics.lexicon_hit),
            u8::from(diagnostics.correction_path_available),
            diagnostics
                .generation_rank
                .map(|value| value.to_string())
                .unwrap_or_default(),
            diagnostics
                .after_cost_rank
                .map(|value| value.to_string())
                .unwrap_or_default(),
        )?;
    }
    output.flush()?;
    Ok(report)
}

#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub domain: String,
    pub source_class: String,
    pub context_chars: usize,
    pub top_k: usize,
    pub min_candidates: usize,
    pub max_cases: usize,
    /// Deterministically retain one target position out of each modulus bucket.
    /// A value greater than one spreads a bounded training set across the whole
    /// source instead of stopping after a prefix of a large corpus.
    pub sample_modulus: usize,
    /// Retain the first N occurrences of every target before applying the
    /// global hash sampler. This gives rare words at least one real context.
    pub sample_per_target_cap: usize,
    /// Ignore target positions that have fewer than this many preceding tokens.
    /// Phrase-boundary training uses this to avoid turning every dictionary row
    /// into another context-free frequency sample.
    pub minimum_context_tokens: usize,
    /// Emit only the final token in each source line. Dictionary phrase rows use
    /// this to train the actual phrase boundary once without duplicating prefixes.
    pub final_target_only: bool,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            domain: "unknown".to_owned(),
            source_class: "synthetic".to_owned(),
            context_chars: 64,
            top_k: 16,
            min_candidates: 2,
            max_cases: 1_000_000,
            sample_modulus: 1,
            sample_per_target_cap: 0,
            minimum_context_tokens: 0,
            final_target_only: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BuildReport {
    pub files: usize,
    pub lines: usize,
    pub tokens: usize,
    pub cases: usize,
    pub sampled_out: usize,
    pub sampled_target_types: usize,
    pub skipped_not_in_lexicon: usize,
    pub skipped_ambiguous_pronunciation: usize,
    pub skipped_few_candidates: usize,
    pub split_cases: BTreeMap<String, usize>,
    pub candidate_count_buckets: BTreeMap<String, usize>,
}

#[derive(Debug, Clone)]
pub struct RecallOptions {
    pub top_k: usize,
    pub max_tokens: usize,
}

impl Default for RecallOptions {
    fn default() -> Self {
        Self {
            top_k: 64,
            max_tokens: 1_000_000,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecallReport {
    pub files: usize,
    pub lines: usize,
    pub tokens_seen: usize,
    pub cjk_tokens: usize,
    pub skipped_non_cjk: usize,
    pub oov: usize,
    pub ambiguous_pronunciation: usize,
    pub ranked: usize,
    pub recall_at_1: usize,
    pub recall_at_5: usize,
    pub recall_at_16: usize,
    pub recall_at_64: usize,
    pub rank_sum: usize,
    pub query_groups: usize,
}

#[derive(Debug, Clone)]
pub struct HardNegativeOptions {
    pub source_split: String,
    pub sample_modulus: usize,
    pub maximum_cases: usize,
    pub top_k: usize,
    pub include_two_insertions: bool,
    pub all_corrections: bool,
}

impl Default for HardNegativeOptions {
    fn default() -> Self {
        Self {
            source_split: "train".to_owned(),
            sample_modulus: 8,
            maximum_cases: 50_000,
            top_k: 16,
            include_two_insertions: true,
            all_corrections: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct HardNegativeReport {
    pub scanned_cases: usize,
    pub sampled_source_cases: usize,
    pub generated_cases: usize,
    pub one_insertion_cases: usize,
    pub two_insertion_cases: usize,
    pub skipped_ineligible: usize,
    pub skipped_no_resolution: usize,
    pub skipped_target_not_recalled: usize,
    pub skipped_target_already_top1: usize,
    pub correction_kinds: BTreeMap<String, usize>,
}

#[derive(Debug, Deserialize)]
struct RankingJsonCase {
    case_id: String,
    split: String,
    domain: String,
    source_class: String,
    source_group: String,
    context: String,
    pinyin: String,
    target: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RankingCase {
    pub case_id: String,
    pub split: String,
    pub domain: String,
    pub source_class: String,
    pub source_group: String,
    pub context: String,
    pub pinyin: String,
    pub target: String,
    pub candidates: Vec<Candidate>,
}

pub fn build(
    source: &Path,
    lexicon_path: &Path,
    output: &Path,
    options: &BuildOptions,
) -> io::Result<BuildReport> {
    validate_options(options)?;
    let lexicon = load(lexicon_path)?;
    let pronunciation_index = lexicon.pronunciation_index()?;
    let files = discover_text_files(source)?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = File::create(output)?;
    let mut writer = BufWriter::new(file);
    let flat_path = output.with_extension("tsv");
    let mut flat_writer = BufWriter::new(File::create(&flat_path)?);
    writeln!(
        flat_writer,
        "case_id\tsplit\tdomain\tsource_group\tcontext\tpinyin\ttarget\tcandidate\tstable_id\tbase_weight\tbase_rank\tsource_class\tinput_mode\tcorrection_kind\tcorrection_cost\tcorrection_count\tsegment_count"
    )?;
    let mut report = BuildReport {
        files: files.len(),
        ..BuildReport::default()
    };
    let mut sampled_target_occurrences = HashMap::<String, usize>::new();
    for path in files {
        let split = infer_split(&path);
        let source_group = source_group(source, &path);
        let mut outputs = OutputWriters {
            jsonl: &mut writer,
            flat: &mut flat_writer,
        };
        build_file(
            &path,
            BuildFileContext {
                split: &split,
                source_group: &source_group,
                lexicon: &lexicon,
                pronunciation_index: &pronunciation_index,
                options,
            },
            &mut sampled_target_occurrences,
            &mut report,
            &mut outputs,
        )?;
        if report.cases >= options.max_cases {
            break;
        }
    }
    writer.flush()?;
    flat_writer.flush()?;
    report.sampled_target_types = sampled_target_occurrences.len();
    write_report(output, options, &report)?;
    Ok(report)
}

pub fn measure_recall(
    source: &Path,
    lexicon_path: &Path,
    options: &RecallOptions,
) -> io::Result<RecallReport> {
    if options.top_k == 0 || options.top_k > MAX_CANDIDATES {
        return Err(input_error(format!(
            "top-k must be between 1 and {MAX_CANDIDATES}"
        )));
    }
    if options.max_tokens == 0 || options.max_tokens > 100_000_000 {
        return Err(input_error("max-tokens must be between 1 and 100000000"));
    }
    let lexicon = load(lexicon_path)?;
    let pronunciation_index = lexicon.pronunciation_index()?;
    let files = discover_text_files(source)?;
    let mut report = RecallReport {
        files: files.len(),
        ..RecallReport::default()
    };
    let mut cache: HashMap<String, Vec<Candidate>> = HashMap::new();
    for path in files {
        let reader = BufReader::new(File::open(path)?);
        for raw_line in reader.lines() {
            if report.tokens_seen >= options.max_tokens {
                break;
            }
            let line = raw_line?;
            if line.trim().is_empty() {
                continue;
            }
            report.lines += 1;
            for target in line.split_whitespace() {
                if report.tokens_seen >= options.max_tokens {
                    break;
                }
                report.tokens_seen += 1;
                if !target.chars().any(is_cjk) {
                    report.skipped_non_cjk += 1;
                    continue;
                }
                report.cjk_tokens += 1;
                let Some(pronunciations) = pronunciation_index.get(target) else {
                    report.oov += 1;
                    continue;
                };
                let unique_codes: BTreeSet<&str> = pronunciations
                    .iter()
                    .map(|candidate| candidate.pinyin.as_str())
                    .collect();
                if unique_codes.len() != 1 {
                    report.ambiguous_pronunciation += 1;
                    continue;
                }
                let code = unique_codes.into_iter().next().unwrap();
                if !cache.contains_key(code) {
                    cache.insert(code.to_owned(), lexicon.query(code, options.top_k)?);
                }
                let candidates = cache.get(code).unwrap();
                let rank = candidates
                    .iter()
                    .position(|candidate| candidate.term == target)
                    .map(|value| value + 1);
                let Some(rank) = rank else {
                    continue;
                };
                report.ranked += 1;
                report.rank_sum += rank;
                if rank <= 1 {
                    report.recall_at_1 += 1;
                }
                if rank <= 5 {
                    report.recall_at_5 += 1;
                }
                if rank <= 16 {
                    report.recall_at_16 += 1;
                }
                if rank <= 64 {
                    report.recall_at_64 += 1;
                }
            }
        }
        if report.tokens_seen >= options.max_tokens {
            break;
        }
    }
    report.query_groups = cache.len();
    Ok(report)
}

/// Mines deterministic, decoder-real hard negatives from the training split.
///
/// The frozen validation/test splits are never read into the output. Each selected training
/// example is mutated through the same bounded QWERTY insertion channel used by the product
/// decoder, then decoded against the real lexicon. Only cases where the target remains recalled
/// but is not base Top-1 are retained, so every emitted negative is an observed decoder confuser
/// rather than a randomly paired word.
pub fn mine_insertion_hard_negatives(
    ranking_jsonl: &Path,
    lexicon_path: &Path,
    output_tsv: &Path,
    options: &HardNegativeOptions,
) -> io::Result<HardNegativeReport> {
    if options.sample_modulus == 0 || options.sample_modulus > 1_000_000 {
        return Err(input_error("sample-modulus must be between 1 and 1000000"));
    }
    if !matches!(
        options.source_split.as_str(),
        "train" | "validation" | "test"
    ) {
        return Err(input_error(
            "source-split must be train, validation, or test",
        ));
    }
    if options.maximum_cases == 0 || options.maximum_cases > MAX_CASES {
        return Err(input_error(format!(
            "maximum-cases must be between 1 and {MAX_CASES}"
        )));
    }
    if !(2..=MAX_CANDIDATES).contains(&options.top_k) {
        return Err(input_error(format!(
            "top-k must be between 2 and {MAX_CANDIDATES}"
        )));
    }
    let lexicon = load(lexicon_path)?;
    if let Some(parent) = output_tsv.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut output = BufWriter::new(File::create(output_tsv)?);
    writeln!(
        output,
        "case_id\tsplit\tdomain\tsource_group\tcontext\tpinyin\ttarget\tcandidate\tstable_id\tbase_weight\tbase_rank\tsource_class\tinput_mode\tcorrection_kind\tcorrection_cost\tcorrection_count\tsegment_count"
    )?;
    let mut report = HardNegativeReport::default();
    let reader = BufReader::new(File::open(ranking_jsonl)?);
    let mut decoder = IncrementalDecoder::default();
    for (line_index, raw_line) in reader.lines().enumerate() {
        if report.generated_cases >= options.maximum_cases {
            break;
        }
        let line = raw_line?;
        if line.len() > MAX_LINE_BYTES {
            return Err(invalid(format!(
                "{}:{} line exceeds size limit",
                ranking_jsonl.display(),
                line_index + 1
            )));
        }
        if line.trim().is_empty() {
            continue;
        }
        let case: RankingJsonCase = serde_json::from_str(&line).map_err(|error| {
            invalid(format!(
                "{}:{} invalid ranking JSON: {error}",
                ranking_jsonl.display(),
                line_index + 1
            ))
        })?;
        report.scanned_cases += 1;
        if case.split != options.source_split
            || !(stable_hash(case.case_id.as_bytes()) as usize)
                .is_multiple_of(options.sample_modulus)
        {
            continue;
        }
        report.sampled_source_cases += 1;
        let syllables = case.pinyin.split_ascii_whitespace().collect::<Vec<_>>();
        if syllables.len() < 2
            || syllables.len() > 16
            || syllables
                .iter()
                .any(|syllable| syllable.len() < 2 || !syllable.is_ascii())
        {
            report.skipped_ineligible += 1;
            continue;
        }
        let seed = stable_hash(
            format!(
                "cnime-hard-negative-insert-v1\0{}\0{}\0{}",
                case.domain, case.case_id, case.pinyin
            )
            .as_bytes(),
        );
        let requested_insertions =
            if options.include_two_insertions && syllables.len() >= 3 && seed & 1 == 1 {
                2
            } else {
                1
            };
        let variants = correction_variants(
            &syllables,
            seed.rotate_left(17),
            requested_insertions,
            options.all_corrections,
        );
        if variants.is_empty() {
            report.skipped_ineligible += 1;
            continue;
        }
        for variant in variants {
            if report.generated_cases >= options.maximum_cases {
                break;
            }
            decoder.reset();
            let policy = if matches!(
                variant.kind,
                CorrectionKind::FuzzyInitial | CorrectionKind::FuzzyFinal
            ) {
                TolerancePolicy::joint_v1().with_fuzzy(true, true)
            } else {
                TolerancePolicy::joint_v1()
            };
            let Some(resolution) = decoder.resolve_with_policy(
                &lexicon,
                &variant.raw_pinyin,
                options.top_k,
                DEFAULT_BEAM_WIDTH,
                policy,
            )?
            else {
                report.skipped_no_resolution += 1;
                continue;
            };
            if resolution.correction.as_ref().map(|value| value.kind) != Some(variant.kind)
                || usize::from(resolution.correction_count) != variant.correction_count
            {
                report.skipped_no_resolution += 1;
                continue;
            }
            let Some(target_rank) = resolution
                .candidates
                .iter()
                .position(|candidate| candidate.term == case.target)
            else {
                report.skipped_target_not_recalled += 1;
                continue;
            };
            if target_rank == 0 {
                report.skipped_target_already_top1 += 1;
                continue;
            }
            let correction_kind = correction_kind_name(variant.kind);
            let source_suffix = if variant.kind == CorrectionKind::ExtraLetter {
                "extra"
            } else {
                correction_kind
            };
            let hard_prefix = if variant.kind == CorrectionKind::ExtraLetter {
                format!("HN-INS{}", variant.correction_count)
            } else {
                format!("HN-{}", correction_kind.to_ascii_uppercase())
            };
            let hard_id = format!(
                "{hard_prefix}-{:016x}",
                stable_hash(format!("{}\0{}", case.case_id, variant.raw_pinyin).as_bytes())
            );
            let decoded_log_scores = resolution
                .candidates
                .iter()
                .any(|candidate| candidate.weight < 0.0);
            let maximum_log_score = resolution
                .candidates
                .iter()
                .map(|candidate| candidate.weight)
                .fold(f32::NEG_INFINITY, f32::max);
            for (base_rank, candidate) in resolution.candidates.iter().enumerate() {
                let base_weight = if decoded_log_scores {
                    (candidate.weight - maximum_log_score).exp()
                } else {
                    candidate.weight
                };
                writeln!(
                    output,
                    "{}\t{}\tunknown\t{}#hard-negative-{}\t{}\t{}\t{}\t{}\t{:016x}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    hard_id,
                    options.source_split,
                    clean_tsv(&case.source_group),
                    source_suffix,
                    clean_tsv(&case.context),
                    variant.raw_pinyin,
                    clean_tsv(&case.target),
                    clean_tsv(&candidate.term),
                    candidate.stable_id,
                    base_weight,
                    base_rank + 1,
                    clean_tsv(&case.source_class),
                    correction_input_mode(variant.kind),
                    correction_kind,
                    resolution.correction_cost,
                    resolution.correction_count,
                    syllables.len(),
                )?;
            }
            report.generated_cases += 1;
            *report
                .correction_kinds
                .entry(correction_kind.to_owned())
                .or_default() += 1;
            if variant.kind == CorrectionKind::ExtraLetter {
                if variant.correction_count == 1 {
                    report.one_insertion_cases += 1;
                } else {
                    report.two_insertion_cases += 1;
                }
            }
        }
    }
    output.flush()?;
    let manifest_path = output_tsv.with_extension("manifest.json");
    fs::write(
        manifest_path,
        serde_json::to_string_pretty(&report)
            .map_err(|error| invalid(format!("hard-negative report serialization: {error}")))?
            + "\n",
    )?;
    Ok(report)
}

#[derive(Debug)]
struct CorrectionVariant {
    kind: CorrectionKind,
    raw_pinyin: String,
    correction_count: usize,
}

fn correction_variants(
    syllables: &[&str],
    seed: u64,
    requested_insertions: usize,
    all_corrections: bool,
) -> Vec<CorrectionVariant> {
    let mut kinds = vec![CorrectionKind::ExtraLetter];
    if all_corrections {
        kinds = vec![
            CorrectionKind::KeyboardNeighbor,
            CorrectionKind::TransposedLetters,
            CorrectionKind::MissingLetter,
            CorrectionKind::ExtraLetter,
            CorrectionKind::FuzzyInitial,
            CorrectionKind::FuzzyFinal,
        ];
    }
    kinds
        .into_iter()
        .enumerate()
        .filter_map(|(index, kind)| {
            let local_seed = seed.rotate_left((index * 9 + 3) as u32);
            let correction_count = if kind == CorrectionKind::ExtraLetter {
                requested_insertions
            } else {
                1
            };
            mutate_syllables(syllables, kind, local_seed, correction_count).map(|raw_pinyin| {
                CorrectionVariant {
                    kind,
                    raw_pinyin,
                    correction_count,
                }
            })
        })
        .collect()
}

fn mutate_syllables(
    syllables: &[&str],
    kind: CorrectionKind,
    seed: u64,
    count: usize,
) -> Option<String> {
    if kind == CorrectionKind::ExtraLetter {
        return mutate_syllables_with_insertions(syllables, seed, count);
    }
    for offset in 0..syllables.len() {
        let index = (seed as usize + offset) % syllables.len();
        let syllable = syllables[index];
        let mutated = match kind {
            CorrectionKind::KeyboardNeighbor => replace_qwerty_neighbor(syllable, seed),
            CorrectionKind::TransposedLetters => transpose_letters(syllable, seed),
            CorrectionKind::MissingLetter => remove_letter(syllable, seed),
            CorrectionKind::FuzzyInitial => fuzzy_initial(syllable),
            CorrectionKind::FuzzyFinal => fuzzy_final(syllable),
            CorrectionKind::ExtraLetter => unreachable!(),
        };
        if let Some(mutated) = mutated {
            let mut output = String::new();
            for (syllable_index, value) in syllables.iter().enumerate() {
                if syllable_index == index {
                    output.push_str(&mutated);
                } else {
                    output.push_str(value);
                }
            }
            return Some(output);
        }
    }
    None
}

fn replace_qwerty_neighbor(syllable: &str, seed: u64) -> Option<String> {
    let mut bytes = syllable.as_bytes().to_vec();
    if bytes.len() < 2 || !bytes.iter().all(u8::is_ascii_lowercase) {
        return None;
    }
    let index = seed as usize % bytes.len();
    let neighbors = qwerty_neighbors(bytes[index]);
    if neighbors.is_empty() {
        return None;
    }
    bytes[index] = neighbors[seed.rotate_left(19) as usize % neighbors.len()];
    String::from_utf8(bytes).ok()
}

fn transpose_letters(syllable: &str, seed: u64) -> Option<String> {
    let mut bytes = syllable.as_bytes().to_vec();
    let positions = bytes
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0] != pair[1])
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if positions.is_empty() || !bytes.iter().all(u8::is_ascii_lowercase) {
        return None;
    }
    let index = positions[seed as usize % positions.len()];
    bytes.swap(index, index + 1);
    String::from_utf8(bytes).ok()
}

fn remove_letter(syllable: &str, seed: u64) -> Option<String> {
    let mut bytes = syllable.as_bytes().to_vec();
    if bytes.len() <= 2 || !bytes.iter().all(u8::is_ascii_lowercase) {
        return None;
    }
    bytes.remove(seed as usize % bytes.len());
    String::from_utf8(bytes).ok()
}

fn fuzzy_initial(syllable: &str) -> Option<String> {
    for (left, right) in [("zh", "z"), ("ch", "c"), ("sh", "s"), ("n", "l")] {
        if let Some(suffix) = syllable.strip_prefix(left) {
            return Some(format!("{right}{suffix}"));
        }
        if let Some(suffix) = syllable.strip_prefix(right) {
            return Some(format!("{left}{suffix}"));
        }
    }
    None
}

fn fuzzy_final(syllable: &str) -> Option<String> {
    for (left, right) in [("ang", "an"), ("eng", "en"), ("ing", "in")] {
        if let Some(prefix) = syllable.strip_suffix(left) {
            return Some(format!("{prefix}{right}"));
        }
        if let Some(prefix) = syllable.strip_suffix(right) {
            return Some(format!("{prefix}{left}"));
        }
    }
    None
}

fn correction_kind_name(kind: CorrectionKind) -> &'static str {
    match kind {
        CorrectionKind::KeyboardNeighbor => "keyboard-neighbor",
        CorrectionKind::TransposedLetters => "transposition",
        CorrectionKind::MissingLetter => "missing-letter",
        CorrectionKind::ExtraLetter => "extra-letter",
        CorrectionKind::FuzzyInitial => "fuzzy-initial",
        CorrectionKind::FuzzyFinal => "fuzzy-final",
    }
}

fn correction_input_mode(kind: CorrectionKind) -> &'static str {
    match kind {
        CorrectionKind::FuzzyInitial | CorrectionKind::FuzzyFinal => "correction",
        _ => "typo",
    }
}

fn mutate_syllables_with_insertions(syllables: &[&str], seed: u64, count: usize) -> Option<String> {
    if count == 0 || count > 2 || syllables.len() < count {
        return None;
    }
    let eligible = syllables
        .iter()
        .enumerate()
        .filter(|(_, syllable)| syllable.len() >= 2)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if eligible.len() < count {
        return None;
    }
    let first = eligible[seed as usize % eligible.len()];
    let second = if count == 2 {
        let remaining = eligible
            .iter()
            .copied()
            .filter(|index| *index != first)
            .collect::<Vec<_>>();
        Some(remaining[seed.rotate_left(11) as usize % remaining.len()])
    } else {
        None
    };
    let mut output = String::new();
    for (syllable_index, syllable) in syllables.iter().enumerate() {
        let local_seed = seed
            ^ (syllable_index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ stable_hash(syllable.as_bytes());
        if syllable_index == first || second == Some(syllable_index) {
            output.push_str(&insert_qwerty_neighbor(syllable, local_seed)?);
        } else {
            output.push_str(syllable);
        }
    }
    Some(output)
}

fn insert_qwerty_neighbor(syllable: &str, seed: u64) -> Option<String> {
    let bytes = syllable.as_bytes();
    if bytes.len() < 2 || !bytes.iter().all(u8::is_ascii_lowercase) {
        return None;
    }
    let position = seed as usize % (bytes.len() - 1);
    let neighbors = qwerty_neighbors(bytes[position]);
    if neighbors.is_empty() {
        return None;
    }
    let inserted = neighbors[seed.rotate_left(23) as usize % neighbors.len()];
    let mut mutated = Vec::with_capacity(bytes.len() + 1);
    mutated.extend_from_slice(&bytes[..=position]);
    mutated.push(inserted);
    mutated.extend_from_slice(&bytes[position + 1..]);
    String::from_utf8(mutated).ok()
}

fn qwerty_neighbors(key: u8) -> &'static [u8] {
    match key {
        b'q' => b"wa",
        b'w' => b"qase",
        b'e' => b"wsdr",
        b'r' => b"edft",
        b't' => b"rfgy",
        b'y' => b"tghu",
        b'u' => b"yhji",
        b'i' => b"ujko",
        b'o' => b"iklp",
        b'p' => b"ol",
        b'a' => b"qwsz",
        b's' => b"awedxz",
        b'd' => b"serfcx",
        b'f' => b"drtgvc",
        b'g' => b"ftyhbv",
        b'h' => b"gyujnb",
        b'j' => b"huikmn",
        b'k' => b"jiolm",
        b'l' => b"kop",
        b'z' => b"asx",
        b'x' => b"zsdc",
        b'c' => b"xdfv",
        b'v' => b"cfgb",
        b'b' => b"vghn",
        b'n' => b"bhjm",
        b'm' => b"njk",
        _ => b"",
    }
}

fn stable_hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn is_cjk(character: char) -> bool {
    matches!(
        character as u32,
        0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff
    )
}

pub fn recall_report_json(report: &RecallReport, options: &RecallOptions) -> String {
    let denominator = report.cjk_tokens as f64;
    let ratio = |value: usize| {
        if denominator == 0.0 {
            0.0
        } else {
            value as f64 / denominator
        }
    };
    let mean_rank = if report.ranked == 0 {
        0.0
    } else {
        report.rank_sum as f64 / report.ranked as f64
    };
    format!(
        concat!(
            "{{\n  \"schema\":\"cnime-lexicon-recall-v1\",\n",
            "  \"top_k\":{},\n  \"max_tokens\":{},\n",
            "  \"files\":{},\n  \"lines\":{},\n  \"tokens_seen\":{},\n",
            "  \"cjk_tokens\":{},\n  \"skipped_non_cjk\":{},\n",
            "  \"oov\":{},\n  \"ambiguous_pronunciation\":{},\n",
            "  \"ranked\":{},\n  \"query_groups\":{},\n",
            "  \"recall_at_1\":{{\"count\":{},\"rate\":{:.9}}},\n",
            "  \"recall_at_5\":{{\"count\":{},\"rate\":{:.9}}},\n",
            "  \"recall_at_16\":{{\"count\":{},\"rate\":{:.9}}},\n",
            "  \"recall_at_64\":{{\"count\":{},\"rate\":{:.9}}},\n",
            "  \"mean_rank_when_recalled\":{:.6}\n}}\n"
        ),
        options.top_k,
        options.max_tokens,
        report.files,
        report.lines,
        report.tokens_seen,
        report.cjk_tokens,
        report.skipped_non_cjk,
        report.oov,
        report.ambiguous_pronunciation,
        report.ranked,
        report.query_groups,
        report.recall_at_1,
        ratio(report.recall_at_1),
        report.recall_at_5,
        ratio(report.recall_at_5),
        report.recall_at_16,
        ratio(report.recall_at_16),
        report.recall_at_64,
        ratio(report.recall_at_64),
        mean_rank
    )
}

struct OutputWriters<'a> {
    jsonl: &'a mut dyn Write,
    flat: &'a mut dyn Write,
}

struct BuildFileContext<'a> {
    split: &'a str,
    source_group: &'a str,
    lexicon: &'a Lexicon,
    pronunciation_index: &'a BTreeMap<String, Vec<Candidate>>,
    options: &'a BuildOptions,
}

fn build_file(
    path: &Path,
    context: BuildFileContext<'_>,
    sampled_target_occurrences: &mut HashMap<String, usize>,
    report: &mut BuildReport,
    outputs: &mut OutputWriters<'_>,
) -> io::Result<()> {
    let BuildFileContext {
        split,
        source_group,
        lexicon,
        pronunciation_index,
        options,
    } = context;
    let reader = BufReader::new(File::open(path)?);
    for (line_index, raw_line) in reader.lines().enumerate() {
        if report.cases >= options.max_cases {
            break;
        }
        let line = raw_line?;
        if line.len() > MAX_LINE_BYTES {
            return Err(invalid(format!(
                "{}:{} line length exceeds limit",
                path.display(),
                line_index + 1
            )));
        }
        if line.trim().is_empty() {
            continue;
        }
        report.lines += 1;
        let tokens: Vec<&str> = line.split_whitespace().collect();
        report.tokens += tokens.len();
        let target_start = if options.final_target_only {
            tokens
                .len()
                .saturating_sub(1)
                .max(options.minimum_context_tokens)
        } else {
            options.minimum_context_tokens
        };
        for target_index in target_start..tokens.len() {
            if report.cases >= options.max_cases {
                break;
            }
            let target = tokens[target_index];
            let occurrence = sampled_target_occurrences
                .entry(target.to_owned())
                .or_default();
            let retained_by_target_cap = *occurrence < options.sample_per_target_cap;
            *occurrence += 1;
            let retained_by_hash =
                stable_sample_id(source_group, line_index + 1, target_index, target)
                    .is_multiple_of(options.sample_modulus as u64);
            if !retained_by_target_cap && !retained_by_hash {
                report.sampled_out += 1;
                continue;
            }
            let Some(pronunciations) = pronunciation_index.get(target) else {
                report.skipped_not_in_lexicon += 1;
                continue;
            };
            let unique_codes: BTreeSet<&str> = pronunciations
                .iter()
                .map(|candidate| candidate.pinyin.as_str())
                .collect();
            if unique_codes.len() != 1 {
                report.skipped_ambiguous_pronunciation += 1;
                continue;
            }
            let pinyin = unique_codes.into_iter().next().unwrap();
            let mut candidates = lexicon.query(pinyin, options.top_k)?;
            if !candidates.iter().any(|candidate| candidate.term == target) {
                let target_candidate = pronunciations
                    .iter()
                    .find(|candidate| candidate.pinyin == pinyin)
                    .cloned()
                    .unwrap();
                if candidates.len() >= options.top_k {
                    candidates.pop();
                }
                candidates.push(target_candidate);
            }
            candidates.sort_by(|left, right| {
                right
                    .weight
                    .partial_cmp(&left.weight)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| left.term.cmp(&right.term))
            });
            candidates.dedup_by(|left, right| left.term == right.term);
            if candidates.len() < options.min_candidates {
                report.skipped_few_candidates += 1;
                continue;
            }
            let context = bounded_context(&tokens[..target_index], options.context_chars);
            let case_id = format!(
                "{:016x}",
                stable_case_id(source_group, line_index + 1, target_index, target, pinyin)
            );
            let case = RankingCase {
                case_id,
                split: split.to_owned(),
                domain: options.domain.clone(),
                source_class: options.source_class.clone(),
                source_group: source_group.to_owned(),
                context,
                pinyin: pinyin.to_owned(),
                target: target.to_owned(),
                candidates,
            };
            writeln!(outputs.jsonl, "{}", case_to_json(&case))?;
            write_flat_rows(outputs.flat, &case)?;
            report.cases += 1;
            *report.split_cases.entry(split.to_owned()).or_default() += 1;
            *report
                .candidate_count_buckets
                .entry(candidate_bucket(case.candidates.len()).to_owned())
                .or_default() += 1;
        }
    }
    Ok(())
}

fn write_flat_rows(writer: &mut dyn Write, case: &RankingCase) -> io::Result<()> {
    for (index, candidate) in case.candidates.iter().enumerate() {
        writeln!(
            writer,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:016x}\t{:.6}\t{}\t{}\texact\tnone\t0\t0\t1",
            clean_tsv(&case.case_id),
            clean_tsv(&case.split),
            clean_tsv(&case.domain),
            clean_tsv(&case.source_group),
            clean_tsv(&case.context),
            clean_tsv(&case.pinyin),
            clean_tsv(&case.target),
            clean_tsv(&candidate.term),
            candidate.stable_id,
            candidate.weight,
            index + 1,
            clean_tsv(&case.source_class)
        )?;
    }
    Ok(())
}

pub fn validate_contrast(path: &Path, lexicon_path: &Path) -> io::Result<ContrastReport> {
    let lexicon = load(lexicon_path)?;
    let reader = BufReader::new(File::open(path)?);
    let mut report = ContrastReport::default();
    let mut ids = BTreeSet::new();
    for (line_index, raw_line) in reader.lines().enumerate() {
        let line = raw_line?;
        if line_index == 0 && line.starts_with("case_id\t") {
            continue;
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        report.cases += 1;
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 6 {
            return Err(invalid(format!(
                "{}:{} expected 6 TSV columns",
                path.display(),
                line_index + 1
            )));
        }
        if !ids.insert(fields[0].to_owned()) {
            return Err(invalid(format!(
                "{}:{} duplicate case_id {}",
                path.display(),
                line_index + 1,
                fields[0]
            )));
        }
        let expected: BTreeSet<&str> = fields[4]
            .split('|')
            .filter(|value| !value.is_empty())
            .collect();
        let declared: BTreeSet<&str> = fields[5]
            .split('|')
            .filter(|value| !value.is_empty())
            .collect();
        if expected.is_empty() || !expected.is_subset(&declared) {
            return Err(invalid(format!(
                "{}:{} expected terms must be present in declared candidates",
                path.display(),
                line_index + 1
            )));
        }
        let recalled: BTreeSet<String> = lexicon
            .query(fields[3], MAX_CANDIDATES)?
            .into_iter()
            .map(|candidate| candidate.term)
            .collect();
        let missing_declared: Vec<&str> = declared
            .iter()
            .copied()
            .filter(|candidate| !recalled.contains(*candidate))
            .collect();
        if !missing_declared.is_empty() {
            return Err(invalid(format!(
                "{}:{} candidates absent from lexicon for {}: {}",
                path.display(),
                line_index + 1,
                fields[3],
                missing_declared.join("|")
            )));
        }
        *report.domains.entry(fields[1].to_owned()).or_default() += 1;
        *report
            .pinyin_groups
            .entry(normalize_code(fields[3]))
            .or_default() += 1;
        if expected.len() > 1 {
            report.ambiguous_cases += 1;
        }
    }
    if report.cases == 0 {
        return Err(invalid("contrast set contains no cases"));
    }
    Ok(report)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContrastReport {
    pub cases: usize,
    pub ambiguous_cases: usize,
    pub domains: BTreeMap<String, usize>,
    pub pinyin_groups: BTreeMap<String, usize>,
}

fn discover_text_files(source: &Path) -> io::Result<Vec<PathBuf>> {
    if source.is_file() {
        return Ok(vec![source.to_path_buf()]);
    }
    if !source.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("source path does not exist: {}", source.display()),
        ));
    }
    let mut files = Vec::new();
    collect_text_files(source, &mut files)?;
    files.sort();
    if files.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "source directory contains no .txt files",
        ));
    }
    Ok(files)
}

fn collect_text_files(directory: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for item in fs::read_dir(directory)? {
        let path = item?.path();
        if path.is_dir() {
            collect_text_files(&path, files)?;
        } else if path
            .extension()
            .is_some_and(|value| value.eq_ignore_ascii_case("txt"))
        {
            files.push(path);
        }
    }
    Ok(())
}

fn infer_split(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name.contains("validation") || name.contains("valid") || name.contains("dev") {
        "validation".to_owned()
    } else if name.contains("test") {
        "test".to_owned()
    } else {
        "train".to_owned()
    }
}

fn source_group(root: &Path, path: &Path) -> String {
    if root.is_file() {
        return path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_owned();
    }
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn bounded_context(tokens: &[&str], maximum_chars: usize) -> String {
    let mut selected = Vec::new();
    let mut chars = 0;
    for token in tokens.iter().rev() {
        let token_chars = token.chars().count();
        if !selected.is_empty() && chars + token_chars > maximum_chars {
            break;
        }
        if selected.is_empty() && token_chars > maximum_chars {
            let suffix: String = token
                .chars()
                .rev()
                .take(maximum_chars)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            selected.push(suffix);
            break;
        }
        selected.push((*token).to_owned());
        chars += token_chars;
    }
    selected.reverse();
    selected.concat()
}

fn stable_case_id(
    source_group: &str,
    line: usize,
    token: usize,
    target: &str,
    pinyin: &str,
) -> u64 {
    let value = format!("{source_group}\u{1f}{line}\u{1f}{token}\u{1f}{target}\u{1f}{pinyin}");
    fnv1a(value.as_bytes())
}

fn stable_sample_id(source_group: &str, line: usize, token: usize, target: &str) -> u64 {
    let value = format!("{source_group}\u{1f}{line}\u{1f}{token}\u{1f}{target}");
    fnv1a(value.as_bytes())
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn case_to_json(case: &RankingCase) -> String {
    let candidates = case
        .candidates
        .iter()
        .map(|candidate| {
            format!(
                "{{\"term\":{},\"stable_id\":\"{:016x}\",\"base_weight\":{:.6}}}",
                json_string(&candidate.term),
                candidate.stable_id,
                candidate.weight
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        concat!(
            "{{\"case_id\":{},\"split\":{},\"domain\":{},",
            "\"source_class\":{},\"source_group\":{},\"context\":{},\"pinyin\":{},",
            "\"input_mode\":\"exact\",\"correction_kind\":\"none\",",
            "\"correction_cost\":0,\"correction_count\":0,\"segment_count\":1,",
            "\"target\":{},\"candidates\":[{}]}}"
        ),
        json_string(&case.case_id),
        json_string(&case.split),
        json_string(&case.domain),
        json_string(&case.source_class),
        json_string(&case.source_group),
        json_string(&case.context),
        json_string(&case.pinyin),
        json_string(&case.target),
        candidates
    )
}

fn json_string(value: &str) -> String {
    let mut output = String::from("\"");
    for ch in value.chars() {
        match ch {
            '\"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            ch if ch < ' ' => output.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => output.push(ch),
        }
    }
    output.push('\"');
    output
}

fn clean_tsv(value: &str) -> String {
    value.replace(['\t', '\r', '\n'], " ")
}

fn candidate_bucket(count: usize) -> &'static str {
    match count {
        0..=1 => "0-1",
        2..=4 => "2-4",
        5..=8 => "5-8",
        9..=16 => "9-16",
        _ => "17+",
    }
}

fn normalize_code(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn write_report(output: &Path, options: &BuildOptions, report: &BuildReport) -> io::Result<()> {
    let path = output.with_extension("manifest.json");
    let splits = report
        .split_cases
        .iter()
        .map(|(key, value)| format!("{}:{}", json_string(key), value))
        .collect::<Vec<_>>()
        .join(",");
    let buckets = report
        .candidate_count_buckets
        .iter()
        .map(|(key, value)| format!("{}:{}", json_string(key), value))
        .collect::<Vec<_>>()
        .join(",");
    fs::write(
        path,
        format!(
            concat!(
                "{{\n  \"schema_version\":1,\n  \"domain\":{},\n",
                "  \"context_chars\":{},\n  \"top_k\":{},\n",
                "  \"min_candidates\":{},\n  \"files\":{},\n",
                "  \"sample_modulus\":{},\n",
                "  \"sample_per_target_cap\":{},\n",
                "  \"minimum_context_tokens\":{},\n",
                "  \"final_target_only\":{},\n",
                "  \"lines\":{},\n  \"tokens\":{},\n  \"cases\":{},\n",
                "  \"sampled_out\":{},\n",
                "  \"sampled_target_types\":{},\n",
                "  \"skipped_not_in_lexicon\":{},\n",
                "  \"skipped_ambiguous_pronunciation\":{},\n",
                "  \"skipped_few_candidates\":{},\n",
                "  \"split_cases\":{{{}}},\n",
                "  \"candidate_count_buckets\":{{{}}}\n}}\n"
            ),
            json_string(&options.domain),
            options.context_chars,
            options.top_k,
            options.min_candidates,
            report.files,
            options.sample_modulus,
            options.sample_per_target_cap,
            options.minimum_context_tokens,
            options.final_target_only,
            report.lines,
            report.tokens,
            report.cases,
            report.sampled_out,
            report.sampled_target_types,
            report.skipped_not_in_lexicon,
            report.skipped_ambiguous_pronunciation,
            report.skipped_few_candidates,
            splits,
            buckets
        ),
    )
}

fn validate_options(options: &BuildOptions) -> io::Result<()> {
    if !matches!(
        options.source_class.as_str(),
        "synthetic" | "licensed" | "consented-deidentified"
    ) {
        return Err(input_error(
            "source-class must be synthetic, licensed, or consented-deidentified",
        ));
    }
    if options.context_chars == 0 || options.context_chars > MAX_CONTEXT_CHARS {
        return Err(input_error(format!(
            "context-chars must be between 1 and {MAX_CONTEXT_CHARS}"
        )));
    }
    if options.top_k == 0 || options.top_k > MAX_CANDIDATES {
        return Err(input_error(format!(
            "top-k must be between 1 and {MAX_CANDIDATES}"
        )));
    }
    if options.min_candidates < 2 || options.min_candidates > options.top_k {
        return Err(input_error("min-candidates must be between 2 and top-k"));
    }
    if options.max_cases == 0 || options.max_cases > MAX_CASES {
        return Err(input_error(format!(
            "max-cases must be between 1 and {MAX_CASES}"
        )));
    }
    if options.sample_modulus == 0 || options.sample_modulus > 1_000_000 {
        return Err(input_error("sample-modulus must be between 1 and 1000000"));
    }
    if options.sample_per_target_cap > 64 {
        return Err(input_error(
            "sample-per-target-cap must be between 0 and 64",
        ));
    }
    if options.minimum_context_tokens > 64 {
        return Err(input_error(
            "minimum-context-tokens must be between 0 and 64",
        ));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn input_error(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cnime_lexicon::{SourceEntry, write};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temporary_directory() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cnime-dataset-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn write_test_lexicon(path: &Path) {
        write(
            path,
            &[
                SourceEntry {
                    term: "先进".into(),
                    pinyin: "xian jin".into(),
                    weight: 300.0,
                },
                SourceEntry {
                    term: "现金".into(),
                    pinyin: "xian jin".into(),
                    weight: 200.0,
                },
                SourceEntry {
                    term: "现今".into(),
                    pinyin: "xian jin".into(),
                    weight: 100.0,
                },
            ],
        )
        .unwrap();
    }

    #[test]
    fn builds_contextual_homophone_cases() {
        let root = temporary_directory();
        let lexicon = root.join("lexicon.bin");
        write_test_lexicon(&lexicon);
        let source = root.join("train.tokens.txt");
        fs::write(&source, "这个 系统 使用 先进 模型\n账户 保留 足够 现金\n").unwrap();
        let output = root.join("ranking.jsonl");
        let report = build(
            &source,
            &lexicon,
            &output,
            &BuildOptions {
                domain: "mixed".into(),
                ..BuildOptions::default()
            },
        )
        .unwrap();
        assert_eq!(report.cases, 2);
        let data = fs::read_to_string(output).unwrap();
        assert!(data.contains("\"source_group\":\"train.tokens.txt\""));
        assert!(data.contains("\"context\":\"这个系统使用\""));
        assert!(data.contains("\"target\":\"先进\""));
        assert!(data.contains("\"target\":\"现金\""));
        let flat = fs::read_to_string(root.join("ranking.tsv")).unwrap();
        assert_eq!(flat.lines().count(), 7);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deterministic_sampling_spreads_a_bounded_build_beyond_the_source_prefix() {
        let root = temporary_directory();
        let lexicon = root.join("lexicon.bin");
        write_test_lexicon(&lexicon);
        let source = root.join("train.tokens.txt");
        fs::write(&source, "先进\n".repeat(512)).unwrap();
        let output = root.join("ranking.jsonl");
        let report = build(
            &source,
            &lexicon,
            &output,
            &BuildOptions {
                domain: "mixed".into(),
                max_cases: 2,
                sample_modulus: 64,
                ..BuildOptions::default()
            },
        )
        .unwrap();
        assert_eq!(report.cases, 2);
        assert!(report.lines > report.cases);
        assert!(report.sampled_out > 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn minimum_context_tokens_skips_context_free_phrase_targets() {
        let root = temporary_directory();
        let lexicon = root.join("lexicon.bin");
        write_test_lexicon(&lexicon);
        let source = root.join("train.tokens.txt");
        fs::write(&source, "系统 使用 现金\n").unwrap();
        let output = root.join("ranking.jsonl");
        let report = build(
            &source,
            &lexicon,
            &output,
            &BuildOptions {
                domain: "phrase-context".into(),
                minimum_context_tokens: 2,
                final_target_only: true,
                ..BuildOptions::default()
            },
        )
        .unwrap();
        assert_eq!(report.cases, 1);
        let data = fs::read_to_string(output).unwrap();
        assert!(data.contains("\"context\":\"系统使用\""));
        assert!(data.contains("\"target\":\"现金\""));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mines_decoder_real_insertion_confusers_from_train_only() {
        let root = temporary_directory();
        let lexicon = root.join("lexicon.bin");
        write_test_lexicon(&lexicon);
        let ranking = root.join("ranking.jsonl");
        fs::write(
            &ranking,
            concat!(
                "{\"case_id\":\"train-1\",\"split\":\"train\",\"domain\":\"finance\",",
                "\"source_class\":\"licensed\",\"source_group\":\"train.tokens.txt\",",
                "\"context\":\"账户保留足够\",\"pinyin\":\"xian jin\",\"target\":\"现金\"}\n",
                "{\"case_id\":\"test-1\",\"split\":\"test\",\"domain\":\"finance\",",
                "\"source_class\":\"licensed\",\"source_group\":\"test.tokens.txt\",",
                "\"context\":\"测试\",\"pinyin\":\"xian jin\",\"target\":\"现金\"}\n"
            ),
        )
        .unwrap();
        let output = root.join("hard-negatives.tsv");
        let report = mine_insertion_hard_negatives(
            &ranking,
            &lexicon,
            &output,
            &HardNegativeOptions {
                source_split: "train".to_owned(),
                sample_modulus: 1,
                maximum_cases: 10,
                top_k: 3,
                include_two_insertions: false,
                all_corrections: false,
            },
        )
        .unwrap();
        assert_eq!(report.scanned_cases, 2);
        assert_eq!(report.sampled_source_cases, 1);
        assert_eq!(report.generated_cases, 1);
        assert_eq!(report.one_insertion_cases, 1);
        let data = fs::read_to_string(output).unwrap();
        assert!(data.contains("HN-INS1-"));
        assert!(data.contains("\ttrain\tunknown\ttrain.tokens.txt#hard-negative-extra\t"));
        assert!(data.contains("\t现金\t现金\t"));
        assert!(data.contains("\ttypo\textra-letter\t180\t1\t2"));
        assert!(!data.contains("test.tokens.txt"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn builds_each_bounded_correction_channel_from_canonical_pinyin() {
        let variants = correction_variants(&["shan", "jing"], 7719, 1, true);
        assert_eq!(variants.len(), 6);
        let kinds = variants
            .iter()
            .map(|variant| variant.kind)
            .collect::<BTreeSet<_>>();
        assert_eq!(
            kinds,
            BTreeSet::from([
                CorrectionKind::KeyboardNeighbor,
                CorrectionKind::TransposedLetters,
                CorrectionKind::MissingLetter,
                CorrectionKind::ExtraLetter,
                CorrectionKind::FuzzyInitial,
                CorrectionKind::FuzzyFinal,
            ])
        );
        assert!(
            variants.iter().all(|variant| {
                variant.raw_pinyin != "shanjing" && variant.correction_count == 1
            })
        );
    }

    #[test]
    fn validates_contrast_membership() {
        let root = temporary_directory();
        let lexicon = root.join("lexicon.bin");
        write_test_lexicon(&lexicon);
        let cases = root.join("contrast.tsv");
        fs::write(
            &cases,
            "case_id\tdomain\tcontext\tpinyin\texpected\tcandidates\n1\ttech\t使用\txian jin\t先进\t先进|现金|现今\n",
        )
        .unwrap();
        let report = validate_contrast(&cases, &lexicon).unwrap();
        assert_eq!(report.cases, 1);
        assert_eq!(report.domains["tech"], 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn measures_unforced_lexicon_recall() {
        let root = temporary_directory();
        let lexicon = root.join("lexicon.bin");
        write_test_lexicon(&lexicon);
        let source = root.join("test.tokens.txt");
        fs::write(&source, "先进 现金 现今 不存在 abc\n").unwrap();
        let report = measure_recall(
            &source,
            &lexicon,
            &RecallOptions {
                top_k: 64,
                max_tokens: 100,
            },
        )
        .unwrap();
        assert_eq!(report.tokens_seen, 5);
        assert_eq!(report.cjk_tokens, 4);
        assert_eq!(report.skipped_non_cjk, 1);
        assert_eq!(report.oov, 1);
        assert_eq!(report.ranked, 3);
        assert_eq!(report.recall_at_1, 1);
        assert_eq!(report.recall_at_5, 3);
        fs::remove_dir_all(root).unwrap();
    }
}
