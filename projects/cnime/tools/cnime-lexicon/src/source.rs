use crate::{LayeredSourceEntry, LexiconLayerRole, SourceEntry, write_layered};
use ime_pinyin::normalize_reading;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const MAX_SOURCE_FILES: usize = 10_000;
const MAX_SOURCE_LINE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompileReport {
    pub source_files: usize,
    pub source_rows: usize,
    pub accepted_rows: usize,
    pub skipped_missing_pinyin: usize,
    pub duplicate_rows: usize,
    pub output_entries: usize,
    pub output_bytes: u64,
    pub recall_only_rows: usize,
    pub recall_only_entries: usize,
}

pub fn compile_source(source: &Path, output: &Path) -> io::Result<CompileReport> {
    compile_sources(&[source.to_path_buf()], output)
}

pub fn compile_source_with_overlay(
    source: &Path,
    overlay: &Path,
    output: &Path,
) -> io::Result<CompileReport> {
    compile_source_with_overlays(source, &[overlay.to_path_buf()], output)
}

pub fn compile_source_with_overlays(
    source: &Path,
    overlays: &[PathBuf],
    output: &Path,
) -> io::Result<CompileReport> {
    let mut sources = Vec::with_capacity(overlays.len() + 1);
    sources.push(source.to_path_buf());
    sources.extend_from_slice(overlays);
    compile_sources(&sources, output)
}

fn compile_sources(sources: &[PathBuf], output: &Path) -> io::Result<CompileReport> {
    let mut files = Vec::<PathBuf>::new();
    for source in sources {
        files.extend(discover_sources(source)?);
    }
    files.sort();
    files.dedup();
    if files.len() > MAX_SOURCE_FILES {
        return Err(invalid(format!(
            "source file count {} exceeds limit {MAX_SOURCE_FILES}",
            files.len()
        )));
    }
    let mut report = CompileReport {
        source_files: files.len(),
        ..CompileReport::default()
    };
    let mut merged: BTreeMap<(String, String), LayeredSourceEntry> = BTreeMap::new();
    for path in &files {
        let rows = if is_rime(path) {
            read_rime(path, &mut report)?
        } else {
            read_tsv(path, &mut report)?
        };
        for row in rows {
            let key = (row.entry.term.clone(), row.entry.pinyin.clone());
            if let Some(current) = merged.get_mut(&key) {
                report.duplicate_rows += 1;
                match (current.role.is_trusted(), row.role.is_trusted()) {
                    (true, true) | (false, false) => {
                        current.entry.weight = current.entry.weight.max(row.entry.weight);
                    }
                    (true, false) => {}
                    (false, true) => {
                        current.entry.weight = row.entry.weight;
                        current.role = LexiconLayerRole::Trusted;
                    }
                }
            } else {
                merged.insert(key, row);
            }
        }
    }
    let mut entries: Vec<LayeredSourceEntry> = merged.into_values().collect();
    entries.sort_by(|left, right| {
        left.entry
            .pinyin
            .cmp(&right.entry.pinyin)
            .then_with(|| {
                right
                    .entry
                    .weight
                    .partial_cmp(&left.entry.weight)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| left.entry.term.cmp(&right.entry.term))
    });
    report.recall_only_entries = entries
        .iter()
        .filter(|entry| entry.role == LexiconLayerRole::RecallOnly)
        .count();
    write_layered(output, &entries)?;
    report.output_entries = entries.len();
    report.output_bytes = fs::metadata(output)?.len();
    Ok(report)
}

fn discover_sources(source: &Path) -> io::Result<Vec<PathBuf>> {
    if source.is_file() {
        if is_rime(source) {
            let imports = active_rime_imports(source)?;
            if !imports.is_empty() {
                let parent = source.parent().unwrap_or_else(|| Path::new("."));
                let mut files = vec![source.to_path_buf()];
                for import in imports {
                    let mut path = parent.join(import.replace('/', std::path::MAIN_SEPARATOR_STR));
                    if path.extension().is_none() {
                        path.set_extension("dict.yaml");
                    }
                    if !path.is_file() {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("Rime import does not exist: {}", path.display()),
                        ));
                    }
                    files.push(path);
                }
                files.sort();
                files.dedup();
                return Ok(files);
            }
        }
        return Ok(vec![source.to_path_buf()]);
    }
    if !source.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("source path does not exist: {}", source.display()),
        ));
    }
    let mut files = Vec::new();
    collect_tsv(source, &mut files)?;
    files.sort();
    if files.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "source directory contains no TSV files: {}",
                source.display()
            ),
        ));
    }
    if files.len() > MAX_SOURCE_FILES {
        return Err(invalid(format!(
            "source file count {} exceeds limit {MAX_SOURCE_FILES}",
            files.len()
        )));
    }
    Ok(files)
}

fn collect_tsv(directory: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for item in fs::read_dir(directory)? {
        let path = item?.path();
        if path.is_dir() {
            collect_tsv(&path, files)?;
        } else if path
            .extension()
            .is_some_and(|value| value.eq_ignore_ascii_case("tsv"))
        {
            files.push(path);
        }
    }
    Ok(())
}

fn read_tsv(path: &Path, report: &mut CompileReport) -> io::Result<Vec<LayeredSourceEntry>> {
    let content = fs::read_to_string(path)?;
    let role = source_role(path, &content)?;
    let mut result = Vec::new();
    for (line_index, raw_line) in content.lines().enumerate() {
        if raw_line.len() > MAX_SOURCE_LINE_BYTES {
            return Err(invalid_at(path, line_index + 1, "line exceeds size limit"));
        }
        if raw_line.trim().is_empty() || raw_line.trim_start().starts_with('#') {
            continue;
        }
        if line_index == 0 && raw_line.starts_with("term\tpinyin") {
            continue;
        }
        report.source_rows += 1;
        let fields: Vec<&str> = raw_line.split('\t').collect();
        if !(2..=3).contains(&fields.len()) {
            return Err(invalid_at(
                path,
                line_index + 1,
                "expected 2 or 3 TSV columns",
            ));
        }
        result.push(LayeredSourceEntry {
            entry: parse_row(
                path,
                line_index + 1,
                fields[0],
                fields[1],
                fields.get(2).copied(),
            )?,
            role,
        });
        if role == LexiconLayerRole::RecallOnly {
            report.recall_only_rows += 1;
        }
        report.accepted_rows += 1;
    }
    Ok(result)
}

fn read_rime(path: &Path, report: &mut CompileReport) -> io::Result<Vec<LayeredSourceEntry>> {
    let content = fs::read_to_string(path)?;
    let mut in_body = false;
    let mut result = Vec::new();
    for (line_index, raw_line) in content.lines().enumerate() {
        if raw_line.len() > MAX_SOURCE_LINE_BYTES {
            return Err(invalid_at(path, line_index + 1, "line exceeds size limit"));
        }
        if !in_body {
            if raw_line.trim() == "..." {
                in_body = true;
            }
            continue;
        }
        if raw_line.trim().is_empty() || raw_line.trim_start().starts_with('#') {
            continue;
        }
        report.source_rows += 1;
        let fields: Vec<&str> = raw_line.split('\t').collect();
        if fields.len() < 2 || fields[1].trim().is_empty() || parse_weight(fields[1]).is_some() {
            report.skipped_missing_pinyin += 1;
            continue;
        }
        if fields.len() > 3 {
            return Err(invalid_at(
                path,
                line_index + 1,
                "Rime row has extra TSV columns",
            ));
        }
        result.push(LayeredSourceEntry {
            entry: parse_row(
                path,
                line_index + 1,
                fields[0],
                fields[1],
                fields.get(2).copied(),
            )?,
            role: LexiconLayerRole::Trusted,
        });
        report.accepted_rows += 1;
    }
    Ok(result)
}

fn source_role(path: &Path, content: &str) -> io::Result<LexiconLayerRole> {
    let mut declared = None;
    let mut external_layer = path.file_name().is_some_and(|name| name == "external.tsv");
    for (line_index, raw_line) in content.lines().take(16).enumerate() {
        let Some(metadata) = raw_line.trim().strip_prefix('#').map(str::trim) else {
            continue;
        };
        let fields = metadata.split(';').map(str::trim).collect::<Vec<_>>();
        external_layer |= fields
            .iter()
            .any(|field| field.strip_prefix("layer=").map(str::trim) == Some("external"));
        let Some(value) = fields
            .iter()
            .find_map(|field| field.strip_prefix("runtime_role=").map(str::trim))
        else {
            continue;
        };
        let role = match value {
            "trusted" => LexiconLayerRole::Trusted,
            "recall-only" => LexiconLayerRole::RecallOnly,
            _ => {
                return Err(invalid_at(
                    path,
                    line_index + 1,
                    format!("unknown runtime_role: {value}"),
                ));
            }
        };
        if declared
            .replace(role)
            .is_some_and(|current| current != role)
        {
            return Err(invalid_at(
                path,
                line_index + 1,
                "conflicting runtime_role declarations",
            ));
        }
    }
    if external_layer && declared != Some(LexiconLayerRole::RecallOnly) {
        return Err(invalid_at(
            path,
            1,
            "external layer must declare runtime_role=recall-only",
        ));
    }
    Ok(declared.unwrap_or(LexiconLayerRole::Trusted))
}

fn parse_row(
    path: &Path,
    line: usize,
    term: &str,
    pinyin: &str,
    weight: Option<&str>,
) -> io::Result<SourceEntry> {
    let term = term.trim();
    if term.is_empty() || term.contains(['\t', '\r', '\n']) {
        return Err(invalid_at(
            path,
            line,
            "term is empty or contains a control separator",
        ));
    }
    let pinyin = normalize_reading(pinyin)
        .map_err(|error| invalid_at(path, line, error))?
        .join(" ");
    let weight = weight.map(str::trim).filter(|value| !value.is_empty());
    let weight = match weight {
        Some(value) => parse_weight(value)
            .ok_or_else(|| invalid_at(path, line, format!("invalid weight: {value}")))?,
        None => 100.0,
    };
    if !weight.is_finite() || weight < 0.0 {
        return Err(invalid_at(
            path,
            line,
            "weight must be finite and non-negative",
        ));
    }
    Ok(SourceEntry {
        term: term.to_owned(),
        pinyin,
        weight,
    })
}

fn parse_weight(value: &str) -> Option<f32> {
    value
        .trim()
        .strip_suffix('%')
        .unwrap_or(value.trim())
        .parse::<f32>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0)
}

fn active_rime_imports(path: &Path) -> io::Result<Vec<String>> {
    let content = fs::read_to_string(path)?;
    let mut in_header = false;
    let mut in_import_tables = false;
    let mut imports = BTreeSet::new();
    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed == "---" {
            in_header = true;
            continue;
        }
        if trimmed == "..." {
            break;
        }
        if !in_header || raw_line.trim_start().starts_with('#') {
            continue;
        }
        if trimmed == "import_tables:" {
            in_import_tables = true;
            continue;
        }
        if in_import_tables
            && !(raw_line.starts_with(' ') || raw_line.starts_with('\t'))
            && !trimmed.starts_with('-')
        {
            in_import_tables = false;
        }
        if !in_import_tables {
            continue;
        }
        let Some(rest) = raw_line.trim_start().strip_prefix("- ") else {
            continue;
        };
        let value = rest.split('#').next().unwrap_or_default().trim();
        if !value.is_empty() {
            imports.insert(value.to_owned());
        }
    }
    Ok(imports.into_iter().collect())
}

fn is_rime(path: &Path) -> bool {
    path.file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.ends_with(".dict.yaml") || value.ends_with(".dict.yml"))
}

fn invalid_at(path: &Path, line: usize, message: impl std::fmt::Display) -> io::Error {
    invalid(format!("{}:{line}: {message}", path.display()))
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IncrementalDecoder, TolerancePolicy, load};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEMPORARY_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temporary_directory(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cnime-lexicon-source-{name}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            TEMPORARY_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn compiles_tsv_and_keeps_highest_duplicate_weight() {
        let root = temporary_directory("tsv");
        fs::write(
            root.join("a.tsv"),
            "term\tpinyin\tweight\n先进\txian jin\t100\n现金\txian jin\t90\n",
        )
        .unwrap();
        fs::write(root.join("b.tsv"), "先进\txian jin\t120\n").unwrap();
        let output = root.join("lexicon.bin");
        let report = compile_source(&root, &output).unwrap();
        assert_eq!(report.source_rows, 3);
        assert_eq!(report.duplicate_rows, 1);
        assert_eq!(report.output_entries, 2);
        let candidates = load(&output).unwrap().query("xianjin", 2).unwrap();
        assert_eq!(candidates[0].term, "先进");
        assert_eq!(candidates[0].weight, 120.0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn follows_active_rime_imports_and_skips_auto_pinyin_rows() {
        let root = temporary_directory("rime");
        let main = root.join("main.dict.yaml");
        fs::write(
            &main,
            "---\nname: main\ncolumns:\n  - text\n  - code\nimport_tables:\n  - imported\n  # - disabled\nsort: by_weight\n...\n本地\tben di\t100\n",
        )
        .unwrap();
        fs::write(
            root.join("imported.dict.yaml"),
            "---\nname: imported\n...\n模型\tmo xing\t200\n自动词\t50\n",
        )
        .unwrap();
        let output = root.join("lexicon.bin");
        let report = compile_source(&main, &output).unwrap();
        assert_eq!(report.source_files, 2);
        assert_eq!(report.accepted_rows, 2);
        assert_eq!(report.skipped_missing_pinyin, 1);
        assert_eq!(load(&output).unwrap().entry_count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn merges_a_project_overlay_without_mutating_the_upstream_source() {
        let root = temporary_directory("overlay");
        let upstream = root.join("upstream.tsv");
        let overlay = root.join("product.tsv");
        fs::write(
            &upstream,
            "term\tpinyin\tweight\n下一次\txia yi ci\t50000\n",
        )
        .unwrap();
        fs::write(&overlay, "term\tpinyin\tweight\n下一词\txia yi ci\t20000\n").unwrap();
        let output = root.join("lexicon.bin");

        let report = compile_source_with_overlay(&upstream, &overlay, &output).unwrap();
        assert_eq!(report.source_files, 2);
        assert_eq!(report.output_entries, 2);
        assert_eq!(
            load(&output)
                .unwrap()
                .query("xiayici", 2)
                .unwrap()
                .into_iter()
                .map(|candidate| candidate.term)
                .collect::<Vec<_>>(),
            ["下一次", "下一词"]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn merges_multiple_order_independent_processed_overlays() {
        let root = temporary_directory("multiple-overlays");
        let upstream = root.join("upstream.tsv");
        let project = root.join("project.tsv");
        let processed = root.join("processed.tsv");
        let output = root.join("system.lexicon");
        fs::write(&upstream, "term\tpinyin\tweight\n你好\tni hao\t100\n").unwrap();
        fs::write(&project, "term\tpinyin\tweight\n下一词\txia yi ci\t200\n").unwrap();
        fs::write(&processed, "term\tpinyin\tweight\n刀芒\tdao mang\t150\n").unwrap();

        let report =
            compile_source_with_overlays(&upstream, &[processed.clone(), project.clone()], &output)
                .unwrap();
        let lexicon = load(&output).unwrap();

        assert_eq!(report.source_files, 3);
        assert_eq!(report.output_entries, 3);
        assert_eq!(lexicon.query("dao mang", 1).unwrap()[0].term, "刀芒");
        assert_eq!(lexicon.query("xia yi ci", 1).unwrap()[0].term, "下一词");
        drop(lexicon);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recall_only_layer_remains_selectable_without_suppressing_correction() {
        let root = temporary_directory("recall-only-role");
        fs::write(
            root.join("trusted.tsv"),
            concat!(
                "term\tpinyin\tweight\n",
                "# runtime_role=trusted\n",
                "本地\tben di\t100000\n",
                "模型\tmo xing\t100000\n",
                "本地模型\tben di mo xing\t200000\n",
            ),
        )
        .unwrap();
        fs::write(
            root.join("external.tsv"),
            concat!(
                "term\tpinyin\tweight\n",
                "# runtime_role=recall-only\n",
                "魔心\tmo xin\t9000\n",
            ),
        )
        .unwrap();
        let output = root.join("system.lexicon");
        let report = compile_source(&root, &output).unwrap();
        let lexicon = load(&output).unwrap();

        assert_eq!(report.recall_only_rows, 1);
        assert_eq!(report.recall_only_entries, 1);
        assert_eq!(lexicon.query("moxin", 1).unwrap()[0].term, "魔心");
        let resolved = IncrementalDecoder::default()
            .resolve_with_policy(&lexicon, "bendimoxin", 8, 32, TolerancePolicy::joint_v1())
            .unwrap()
            .unwrap();
        assert_eq!(resolved.candidates[0].term, "本地模型");
        assert!(resolved.correction.is_some());
        drop(lexicon);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn external_layer_without_recall_only_role_is_rejected() {
        let root = temporary_directory("external-role-required");
        let source = root.join("external.tsv");
        fs::write(
            &source,
            "term\tpinyin\tweight\n# layer=external; quality=B\n芳香的\tfang xiang de\t5774\n",
        )
        .unwrap();

        let error = compile_source(&source, &root.join("system.lexicon")).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("external layer must declare runtime_role=recall-only")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recall_only_duplicates_cannot_override_trusted_weights_in_either_file_order() {
        let root = temporary_directory("recall-only-duplicate-weight");
        fs::write(
            root.join("a-recall.tsv"),
            "term\tpinyin\tweight\n# runtime_role=recall-only\n凭啥\tping sha\t7126\n",
        )
        .unwrap();
        fs::write(
            root.join("b-trusted.tsv"),
            "term\tpinyin\tweight\n# runtime_role=trusted\n凭啥\tping sha\t3820\n",
        )
        .unwrap();
        fs::write(
            root.join("c-trusted.tsv"),
            "term\tpinyin\tweight\n# runtime_role=trusted\n平沙\tping sha\t2\n",
        )
        .unwrap();
        fs::write(
            root.join("d-recall.tsv"),
            "term\tpinyin\tweight\n# runtime_role=recall-only\n平沙\tping sha\t7513\n",
        )
        .unwrap();
        let output = root.join("system.lexicon");

        let report = compile_source(&root, &output).unwrap();
        let candidates = load(&output).unwrap().query("pingsha", 2).unwrap();

        assert_eq!(report.duplicate_rows, 2);
        assert_eq!(candidates[0].term, "凭啥");
        assert_eq!(candidates[0].weight, 3_820.0);
        assert_eq!(candidates[1].term, "平沙");
        assert_eq!(candidates[1].weight, 2.0);
        assert!(
            candidates
                .iter()
                .all(|candidate| candidate.source_role == LexiconLayerRole::Trusted)
        );
        fs::remove_dir_all(root).unwrap();
    }
}
