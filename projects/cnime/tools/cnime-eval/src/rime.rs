use crate::json;
use crate::metrics::{CaseOutcome, ScoreSummary, write_score_outputs};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

const ISSUE_SAMPLE_LIMIT: usize = 20_000;

#[derive(Debug, Clone)]
pub struct Entry {
    pub term: String,
    pub code: Option<String>,
    pub weight_raw: Option<String>,
    pub source: PathBuf,
    pub line: usize,
    pub order: u64,
    pub extra_fields: usize,
}

#[derive(Debug, Clone, Default)]
pub struct FileScan {
    pub path: PathBuf,
    pub bytes: u64,
    pub name: String,
    pub version: String,
    pub entries: usize,
    pub explicit_code_entries: usize,
    pub auto_code_entries: usize,
    pub weighted_entries: usize,
}

#[derive(Debug, Clone)]
pub struct Issue {
    pub severity: &'static str,
    pub code: &'static str,
    pub file: PathBuf,
    pub line: usize,
    pub term: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default)]
pub struct LexiconReport {
    pub source_root: PathBuf,
    pub source_revision: String,
    pub files: Vec<FileScan>,
    pub bytes: u64,
    pub entries: usize,
    pub explicit_code_entries: usize,
    pub auto_code_entries: usize,
    pub weighted_entries: usize,
    pub unique_terms: usize,
    pub unique_term_codes: usize,
    pub duplicate_term_codes: usize,
    pub invalid_weights: usize,
    pub invalid_pinyin_codes: usize,
    pub syllable_mismatches: usize,
    pub malformed_rows: usize,
    pub issue_count: usize,
    pub issue_samples: Vec<Issue>,
    pub length_buckets: BTreeMap<String, usize>,
}

#[derive(Debug, Clone)]
pub struct LexiconCase {
    pub case_id: String,
    pub domain: String,
    pub pinyin: String,
    pub expected: Vec<String>,
}

#[derive(Debug, Clone)]
struct Candidate {
    term: String,
    weight: f64,
    order: u64,
    source: String,
}

fn normalize_code(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_weight(value: &str) -> Option<f64> {
    value
        .strip_suffix('%')
        .unwrap_or(value)
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
}

fn is_han(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x323AF
    )
}

fn is_all_han(value: &str) -> bool {
    !value.is_empty() && value.chars().all(is_han)
}

fn is_valid_toneless_pinyin(value: &str) -> bool {
    let mut saw = false;
    for syllable in value.split_whitespace() {
        saw = true;
        if syllable.is_empty() || !syllable.chars().all(|ch| ch.is_ascii_lowercase()) {
            return false;
        }
    }
    saw
}

pub fn default_dictionary_files(source_root: &Path) -> io::Result<Vec<PathBuf>> {
    let root = source_root.join("rime_ice.dict.yaml");
    let content = fs::read_to_string(&root)?;
    let mut files = vec![root];
    let mut in_header = false;
    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed == "---" {
            in_header = true;
            continue;
        }
        if trimmed == "..." {
            break;
        }
        if !in_header {
            continue;
        }
        let active = raw_line.trim_start();
        if active.starts_with('#') {
            continue;
        }
        let Some(rest) = active.strip_prefix("- ") else {
            continue;
        };
        let import = rest.split('#').next().unwrap_or_default().trim();
        if import.is_empty() {
            continue;
        }
        let mut path = source_root.join(import.replace('/', "\\"));
        if path.extension().is_none() {
            path.set_extension("dict.yaml");
        }
        files.push(path);
    }
    Ok(files)
}

fn visit_dictionary<F>(path: &Path, order: &mut u64, mut visitor: F) -> io::Result<FileScan>
where
    F: FnMut(&Entry),
{
    let file = File::open(path)?;
    let bytes = file.metadata()?.len();
    let reader = BufReader::new(file);
    let mut in_body = false;
    let mut scan = FileScan {
        path: path.to_path_buf(),
        bytes,
        ..FileScan::default()
    };

    for (line_index, line) in reader.lines().enumerate() {
        let line = line?;
        let trimmed = line.trim();
        if !in_body {
            if let Some(value) = trimmed.strip_prefix("name:") {
                scan.name = value.trim().trim_matches('"').to_owned();
            } else if let Some(value) = trimmed.strip_prefix("version:") {
                scan.version = value.trim().trim_matches('"').to_owned();
            } else if trimmed == "..." {
                in_body = true;
            }
            continue;
        }
        if trimmed.is_empty() || line.trim_start().starts_with('#') {
            continue;
        }

        let fields: Vec<&str> = line.split('\t').collect();
        let term = fields.first().map(|value| value.trim()).unwrap_or_default();
        if term.is_empty() {
            continue;
        }
        let (code, weight_raw) = match fields.as_slice() {
            [_term] => (None, None),
            [_term, second] if parse_weight(second.trim()).is_some() => {
                (None, Some(second.trim().to_owned()))
            }
            [_term, second] => {
                let code = normalize_code(second);
                ((!code.is_empty()).then_some(code), None)
            }
            [_term, second, third, ..] => {
                let code = normalize_code(second);
                (
                    (!code.is_empty()).then_some(code),
                    (!third.trim().is_empty()).then(|| third.trim().to_owned()),
                )
            }
            [] => unreachable!(),
        };

        scan.entries += 1;
        if code.is_some() {
            scan.explicit_code_entries += 1;
        } else {
            scan.auto_code_entries += 1;
        }
        if weight_raw.is_some() {
            scan.weighted_entries += 1;
        }
        *order += 1;
        visitor(&Entry {
            term: term.to_owned(),
            code,
            weight_raw,
            source: path.to_path_buf(),
            line: line_index + 1,
            order: *order,
            extra_fields: fields.len().saturating_sub(3),
        });
    }
    Ok(scan)
}

fn length_bucket(length: usize) -> &'static str {
    match length {
        0 => "0",
        1 => "1",
        2 => "2",
        3 => "3",
        4 => "4",
        5..=8 => "5-8",
        _ => "9+",
    }
}

fn push_issue(report: &mut LexiconReport, issue: Issue) {
    report.issue_count += 1;
    if report.issue_samples.len() < ISSUE_SAMPLE_LIMIT {
        report.issue_samples.push(issue);
    }
}

pub fn inspect(source_root: &Path, source_revision: &str) -> io::Result<LexiconReport> {
    let files = default_dictionary_files(source_root)?;
    let mut report = LexiconReport {
        source_root: source_root.to_path_buf(),
        source_revision: source_revision.to_owned(),
        ..LexiconReport::default()
    };
    let mut unique_terms = HashSet::new();
    let mut unique_pairs = HashSet::new();
    let mut order = 0_u64;

    for path in files {
        if !path.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("dictionary import does not exist: {}", path.display()),
            ));
        }
        let scan = visit_dictionary(&path, &mut order, |entry| {
            report.entries += 1;
            if entry.code.is_some() {
                report.explicit_code_entries += 1;
            } else {
                report.auto_code_entries += 1;
            }
            if entry.weight_raw.is_some() {
                report.weighted_entries += 1;
            }
            *report
                .length_buckets
                .entry(length_bucket(entry.term.chars().count()).to_owned())
                .or_default() += 1;

            unique_terms.insert(entry.term.clone());
            let pair = format!(
                "{}\u{1f}{}",
                entry.term,
                entry.code.as_deref().unwrap_or_default()
            );
            if !unique_pairs.insert(pair) {
                report.duplicate_term_codes += 1;
                push_issue(
                    &mut report,
                    Issue {
                        severity: "warning",
                        code: "duplicate-term-code",
                        file: entry.source.clone(),
                        line: entry.line,
                        term: entry.term.clone(),
                        detail: entry.code.clone().unwrap_or_else(|| "<auto>".to_owned()),
                    },
                );
            }

            if entry.extra_fields > 0 {
                report.malformed_rows += 1;
                push_issue(
                    &mut report,
                    Issue {
                        severity: "error",
                        code: "extra-tsv-fields",
                        file: entry.source.clone(),
                        line: entry.line,
                        term: entry.term.clone(),
                        detail: format!("{} extra field(s)", entry.extra_fields),
                    },
                );
            }

            if let Some(weight) = &entry.weight_raw
                && parse_weight(weight).is_none()
            {
                report.invalid_weights += 1;
                push_issue(
                    &mut report,
                    Issue {
                        severity: "error",
                        code: "invalid-weight",
                        file: entry.source.clone(),
                        line: entry.line,
                        term: entry.term.clone(),
                        detail: weight.clone(),
                    },
                );
            }

            if is_all_han(&entry.term)
                && let Some(code) = &entry.code
            {
                if !is_valid_toneless_pinyin(code) {
                    report.invalid_pinyin_codes += 1;
                    push_issue(
                        &mut report,
                        Issue {
                            severity: "error",
                            code: "invalid-pinyin",
                            file: entry.source.clone(),
                            line: entry.line,
                            term: entry.term.clone(),
                            detail: code.clone(),
                        },
                    );
                }
                let chars = entry.term.chars().count();
                let syllables = code.split_whitespace().count();
                if chars != syllables {
                    report.syllable_mismatches += 1;
                    push_issue(
                        &mut report,
                        Issue {
                            severity: "error",
                            code: "syllable-count-mismatch",
                            file: entry.source.clone(),
                            line: entry.line,
                            term: entry.term.clone(),
                            detail: format!("{chars} chars, {syllables} syllables: {code}"),
                        },
                    );
                }
            }
        })?;
        report.bytes += scan.bytes;
        report.files.push(scan);
    }

    report.unique_terms = unique_terms.len();
    report.unique_term_codes = unique_pairs.len();
    Ok(report)
}

impl LexiconReport {
    pub fn to_json(&self) -> String {
        let mut files = String::new();
        for (index, file) in self.files.iter().enumerate() {
            if index > 0 {
                files.push_str(",\n");
            }
            files.push_str(&format!(
                concat!(
                    "    {{\"path\": {}, \"name\": {}, \"version\": {}, ",
                    "\"bytes\": {}, \"entries\": {}, \"explicit_code_entries\": {}, ",
                    "\"auto_code_entries\": {}, \"weighted_entries\": {}}}"
                ),
                json::string(&file.path.display().to_string()),
                json::string(&file.name),
                json::string(&file.version),
                file.bytes,
                file.entries,
                file.explicit_code_entries,
                file.auto_code_entries,
                file.weighted_entries
            ));
        }
        let mut buckets = String::new();
        for (index, (key, value)) in self.length_buckets.iter().enumerate() {
            if index > 0 {
                buckets.push_str(", ");
            }
            buckets.push_str(&format!("{}: {}", json::string(key), value));
        }
        format!(
            concat!(
                "{{\n",
                "  \"source_root\": {},\n",
                "  \"source_revision\": {},\n",
                "  \"bytes\": {},\n",
                "  \"entries\": {},\n",
                "  \"explicit_code_entries\": {},\n",
                "  \"auto_code_entries\": {},\n",
                "  \"weighted_entries\": {},\n",
                "  \"unique_terms\": {},\n",
                "  \"unique_term_codes\": {},\n",
                "  \"duplicate_term_codes\": {},\n",
                "  \"invalid_weights\": {},\n",
                "  \"invalid_pinyin_codes\": {},\n",
                "  \"syllable_mismatches\": {},\n",
                "  \"malformed_rows\": {},\n",
                "  \"issue_count\": {},\n",
                "  \"length_buckets\": {{{}}},\n",
                "  \"files\": [\n{}\n  ]\n",
                "}}\n"
            ),
            json::string(&self.source_root.display().to_string()),
            json::string(&self.source_revision),
            self.bytes,
            self.entries,
            self.explicit_code_entries,
            self.auto_code_entries,
            self.weighted_entries,
            self.unique_terms,
            self.unique_term_codes,
            self.duplicate_term_codes,
            self.invalid_weights,
            self.invalid_pinyin_codes,
            self.syllable_mismatches,
            self.malformed_rows,
            self.issue_count,
            buckets,
            files
        )
    }

    pub fn to_markdown(&self) -> String {
        let mib = self.bytes as f64 / 1024.0 / 1024.0;
        let mut output = format!(
            concat!(
                "# rime-ice 默认词库检查\n\n",
                "- 源修订：`{}`\n",
                "- 默认启用文件：{} 个\n",
                "- 原始文件体积：{:.2} MiB\n",
                "- 词条行：{}\n",
                "- 唯一词面：{}\n",
                "- 显式拼音词条：{}\n",
                "- 依赖 Rime 自动注音的词条：{}\n",
                "- 问题总数：{}（报告最多保留 {} 条样本）\n\n"
            ),
            self.source_revision,
            self.files.len(),
            mib,
            self.entries,
            self.unique_terms,
            self.explicit_code_entries,
            self.auto_code_entries,
            self.issue_count,
            ISSUE_SAMPLE_LIMIT
        );
        output.push_str("## 文件明细\n\n| 文件 | 版本 | 体积 MiB | 词条 | 显式拼音 | 自动注音 |\n|---|---|---:|---:|---:|---:|\n");
        for file in &self.files {
            output.push_str(&format!(
                "| {} | {} | {:.2} | {} | {} | {} |\n",
                file.path.file_name().unwrap_or_default().to_string_lossy(),
                file.version,
                file.bytes as f64 / 1024.0 / 1024.0,
                file.entries,
                file.explicit_code_entries,
                file.auto_code_entries
            ));
        }
        output.push_str("\n## 结构问题\n\n| 项目 | 数量 |\n|---|---:|\n");
        output.push_str(&format!(
            "| 完全重复词面+拼音 | {} |\n",
            self.duplicate_term_codes
        ));
        output.push_str(&format!("| 非法权重 | {} |\n", self.invalid_weights));
        output.push_str(&format!(
            "| 非法显式拼音 | {} |\n",
            self.invalid_pinyin_codes
        ));
        output.push_str(&format!(
            "| 汉字数/音节数不一致 | {} |\n",
            self.syllable_mismatches
        ));
        output.push_str(&format!("| 多余 TSV 字段 | {} |\n", self.malformed_rows));
        output.push_str(
            "\n> `tencent` 等无拼音词条依赖 Rime 自动注音，本轮只统计，不把它们当成显式拼音质量通过。\n",
        );
        output
    }
}

pub fn write_inspection(report: &LexiconReport, output_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(output_dir)?;
    fs::write(
        output_dir.join("rime-ice-inspection.json"),
        report.to_json(),
    )?;
    fs::write(
        output_dir.join("rime-ice-inspection.md"),
        report.to_markdown(),
    )?;
    let mut issues = String::from("severity\tcode\tfile\tline\tterm\tdetail\n");
    for issue in &report.issue_samples {
        issues.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\n",
            issue.severity,
            issue.code,
            issue.file.display(),
            issue.line,
            issue.term.replace('\t', " "),
            issue.detail.replace('\t', " ")
        ));
    }
    fs::write(output_dir.join("rime-ice-issues.tsv"), issues)?;
    Ok(())
}

pub fn read_lexicon_cases(path: &Path) -> io::Result<Vec<LexiconCase>> {
    let content = fs::read_to_string(path)?;
    let mut cases = Vec::new();
    for (index, raw_line) in content.lines().enumerate() {
        if index == 0 && raw_line.starts_with("case_id\t") {
            continue;
        }
        if raw_line.trim().is_empty() || raw_line.trim_start().starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = raw_line.split('\t').collect();
        if fields.len() != 4 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}:{} expected 4 TSV columns", path.display(), index + 1),
            ));
        }
        cases.push(LexiconCase {
            case_id: fields[0].to_owned(),
            domain: fields[1].to_owned(),
            pinyin: normalize_code(fields[2]),
            expected: fields[3].split('|').map(str::to_owned).collect(),
        });
    }
    Ok(cases)
}

pub fn evaluate_lexicon(
    source_root: &Path,
    cases_path: &Path,
    output_dir: &Path,
) -> io::Result<ScoreSummary> {
    let cases = read_lexicon_cases(cases_path)?;
    let wanted: HashSet<String> = cases.iter().map(|case| case.pinyin.clone()).collect();
    let files = default_dictionary_files(source_root)?;
    let mut candidates: HashMap<String, Vec<Candidate>> = HashMap::new();
    let mut order = 0_u64;
    for path in files {
        visit_dictionary(&path, &mut order, |entry| {
            let Some(code) = &entry.code else {
                return;
            };
            if !wanted.contains(code) {
                return;
            }
            let weight = entry
                .weight_raw
                .as_deref()
                .and_then(parse_weight)
                .unwrap_or(100.0);
            candidates.entry(code.clone()).or_default().push(Candidate {
                term: entry.term.clone(),
                weight,
                order: entry.order,
                source: entry
                    .source
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            });
        })?;
    }

    for rows in candidates.values_mut() {
        rows.sort_by(|left, right| {
            right
                .weight
                .partial_cmp(&left.weight)
                .unwrap_or(Ordering::Equal)
                .then_with(|| left.order.cmp(&right.order))
                .then_with(|| left.term.cmp(&right.term))
        });
        let mut seen = HashSet::new();
        rows.retain(|candidate| seen.insert(candidate.term.clone()));
    }

    fs::create_dir_all(output_dir)?;
    let mut prediction_tsv =
        String::from("case_id\tdomain\texpected\tcandidate\tscore\tsource\tpinyin\n");
    let mut outcomes = Vec::with_capacity(cases.len());
    let mut failures = String::from(
        "\n## 非 Top-1 用例\n\n| 用例 | 领域 | 拼音 | 期望 | 排名 | 静态前五候选 |\n|---|---|---|---|---:|---|\n",
    );
    for case in &cases {
        let ranked = candidates
            .get(&case.pinyin)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let rank = ranked
            .iter()
            .position(|candidate| case.expected.iter().any(|value| value == &candidate.term))
            .map(|position| position + 1);
        outcomes.push(CaseOutcome {
            case_id: case.case_id.clone(),
            domain: case.domain.clone(),
            candidate_count: ranked.len(),
            expected_rank: rank,
        });
        if rank != Some(1) {
            let top = ranked
                .iter()
                .take(5)
                .map(|candidate| candidate.term.as_str())
                .collect::<Vec<_>>()
                .join("、");
            failures.push_str(&format!(
                "| {} | {} | `{}` | {} | {} | {} |\n",
                case.case_id,
                case.domain,
                case.pinyin,
                case.expected.join("/"),
                rank.map(|value| value.to_string())
                    .unwrap_or_else(|| "未召回".to_owned()),
                if top.is_empty() { "—" } else { &top }
            ));
        }
        if ranked.is_empty() {
            prediction_tsv.push_str(&format!(
                "{}\t{}\t{}\t\t0\t\t{}\n",
                case.case_id,
                case.domain,
                case.expected.join("|"),
                case.pinyin
            ));
        } else {
            for candidate in ranked.iter().take(100) {
                prediction_tsv.push_str(&format!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                    case.case_id,
                    case.domain,
                    case.expected.join("|"),
                    candidate.term,
                    candidate.weight,
                    candidate.source,
                    case.pinyin
                ));
            }
        }
    }
    fs::write(
        output_dir.join("lexicon-baseline-predictions.tsv"),
        prediction_tsv,
    )?;

    let summary = ScoreSummary::from_outcomes(outcomes);
    write_score_outputs(
        &summary,
        output_dir,
        "lexicon-baseline",
        "rime-ice 显式拼音词条基线",
        false,
    )?;
    let report_path = output_dir.join("lexicon-baseline.md");
    let mut markdown = fs::read_to_string(&report_path)?;
    markdown.push_str(
        "\n## 适用边界\n\n本结果只按显式拼音和词条权重近似排序；未运行 librime，未包含 `tencent` 自动注音、整句切分、语法模型、用户词频或神经重排。因此它是召回与静态权重基线，不是 rime-ice 产品体验评分。\n",
    );
    markdown.push_str(&failures);
    fs::write(report_path, markdown)?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("cnime-eval-{}-{stamp}", std::process::id()));
        fs::create_dir_all(path.join("cn_dicts")).unwrap();
        path
    }

    #[test]
    fn parses_default_imports_and_entries() {
        let root = temp_dir();
        fs::write(
            root.join("rime_ice.dict.yaml"),
            "---\nname: rime_ice\nimport_tables:\n  - cn_dicts/base\n...\nA\tA\n",
        )
        .unwrap();
        fs::write(
            root.join("cn_dicts/base.dict.yaml"),
            "---\nname: base\nversion: \"1\"\n...\n你好\tni hao\t100\n",
        )
        .unwrap();
        let files = default_dictionary_files(&root).unwrap();
        assert_eq!(files.len(), 2);
        let report = inspect(&root, "test").unwrap();
        assert_eq!(report.entries, 2);
        assert_eq!(report.invalid_pinyin_codes, 0);
        assert_eq!(report.syllable_mismatches, 0);
        fs::remove_dir_all(root).unwrap();
    }
}
