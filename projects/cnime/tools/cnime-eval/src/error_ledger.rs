use crate::json;
use crate::keystroke::{self, KeystrokeCase, KeystrokeCaseOutcome, SnapshotRow};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;

const SCHEMA_VERSION: &str = "cnime-error-ledger-v1";
const REQUIRED_REPRODUCIBILITY_ROUNDS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FailureClass {
    Oov,
    NotGenerated,
    RecalledMisranked,
    CorrectionPathMissing,
    CorrectionCostLost,
    TargetDropped,
    Deadline,
    UnstableTop1,
    Passed,
}

impl FailureClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Oov => "oov",
            Self::NotGenerated => "not-generated",
            Self::RecalledMisranked => "recalled-misranked",
            Self::CorrectionPathMissing => "correction-path-missing",
            Self::CorrectionCostLost => "correction-cost-lost",
            Self::TargetDropped => "target-dropped",
            Self::Deadline => "deadline",
            Self::UnstableTop1 => "unstable-top1",
            Self::Passed => "passed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DiagnosticRow {
    pub case_id: String,
    pub correction_kind: String,
    pub correction_path: String,
    pub lexicon_hit: bool,
    pub correction_path_available: bool,
    pub generation_rank: Option<usize>,
    pub after_cost_rank: Option<usize>,
    pub deadline_exceeded: bool,
}

#[derive(Debug, Clone)]
pub struct LedgerRow {
    pub case_id: String,
    pub split: String,
    pub domain: String,
    pub input_mode: String,
    pub target_text: String,
    pub correction_kind: String,
    pub correction_path: String,
    pub final_rank: Option<usize>,
    pub first_reachable_step_at_5: Option<usize>,
    pub first_reachable_step_at_16: Option<usize>,
    pub first_reachable_step_at_64: Option<usize>,
    pub target_dropouts: usize,
    pub latency_p95_us: u64,
    pub generation_rank: Option<usize>,
    pub after_cost_rank: Option<usize>,
    pub failure_class: FailureClass,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct ErrorLedger {
    pub rounds: usize,
    pub rounds_identical: bool,
    pub rows: Vec<LedgerRow>,
    pub counts: BTreeMap<FailureClass, usize>,
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn parse_bool(path: &Path, line: usize, name: &str, value: &str) -> io::Result<bool> {
    match value {
        "1" | "true" => Ok(true),
        "0" | "false" => Ok(false),
        _ => Err(invalid_data(format!(
            "{}:{line} invalid {name}; expected 0/1/true/false",
            path.display()
        ))),
    }
}

fn parse_rank(path: &Path, line: usize, name: &str, value: &str) -> io::Result<Option<usize>> {
    if value.is_empty() {
        return Ok(None);
    }
    let rank = value
        .parse::<usize>()
        .map_err(|_| invalid_data(format!("{}:{line} invalid {name}", path.display())))?;
    if rank == 0 {
        return Err(invalid_data(format!(
            "{}:{line} {name} must be positive",
            path.display()
        )));
    }
    Ok(Some(rank))
}

fn valid_correction_kind(value: &str) -> bool {
    matches!(
        value,
        "exact"
            | "missing-letter"
            | "neighbor-key"
            | "transposition"
            | "extra-letter"
            | "syllable-boundary"
            | "fuzzy-initial"
            | "fuzzy-final"
            | "abbreviation"
            | "other"
    )
}

pub fn read_diagnostics(path: &Path) -> io::Result<Vec<DiagnosticRow>> {
    let content = fs::read_to_string(path)?;
    let mut rows = Vec::new();
    let mut ids = BTreeSet::new();
    for (index, raw_line) in content.lines().enumerate() {
        if index == 0 && raw_line.starts_with("case_id\t") {
            continue;
        }
        if raw_line.trim().is_empty() || raw_line.trim_start().starts_with('#') {
            continue;
        }
        let line = index + 1;
        let fields: Vec<&str> = raw_line.split('\t').collect();
        if fields.len() != 8 {
            return Err(invalid_data(format!(
                "{}:{line} expected 8 TSV columns",
                path.display()
            )));
        }
        if fields[0].is_empty() || !ids.insert(fields[0].to_owned()) {
            return Err(invalid_data(format!(
                "{}:{line} empty or duplicate case_id",
                path.display()
            )));
        }
        if !valid_correction_kind(fields[1]) {
            return Err(invalid_data(format!(
                "{}:{line} invalid correction_kind",
                path.display()
            )));
        }
        if fields[2].is_empty() {
            return Err(invalid_data(format!(
                "{}:{line} empty correction_path",
                path.display()
            )));
        }
        rows.push(DiagnosticRow {
            case_id: fields[0].to_owned(),
            correction_kind: fields[1].to_owned(),
            correction_path: fields[2].to_owned(),
            lexicon_hit: parse_bool(path, line, "lexicon_hit", fields[3])?,
            correction_path_available: parse_bool(
                path,
                line,
                "correction_path_available",
                fields[4],
            )?,
            generation_rank: parse_rank(path, line, "generation_rank", fields[5])?,
            after_cost_rank: parse_rank(path, line, "after_cost_rank", fields[6])?,
            deadline_exceeded: parse_bool(path, line, "deadline_exceeded", fields[7])?,
        });
    }
    if rows.is_empty() {
        return Err(invalid_data(format!(
            "{} contains no diagnostic rows",
            path.display()
        )));
    }
    Ok(rows)
}

pub fn apply_deadline_rounds(
    diagnostics: &mut [DiagnosticRow],
    paths: &[std::path::PathBuf],
) -> io::Result<()> {
    if paths.len() != REQUIRED_REPRODUCIBILITY_ROUNDS {
        return Err(invalid_data(format!(
            "expected exactly {REQUIRED_REPRODUCIBILITY_ROUNDS} deadline rounds, got {}",
            paths.len()
        )));
    }
    let diagnostic_ids = diagnostics
        .iter()
        .map(|row| row.case_id.as_str())
        .collect::<BTreeSet<_>>();
    let mut exceeded = BTreeSet::new();
    for path in paths {
        let content = fs::read_to_string(path)?;
        let mut round_ids = BTreeSet::new();
        for (index, raw_line) in content.lines().enumerate() {
            if index == 0 && raw_line.starts_with("case_id\t") {
                continue;
            }
            if raw_line.trim().is_empty() || raw_line.trim_start().starts_with('#') {
                continue;
            }
            let fields = raw_line.split('\t').collect::<Vec<_>>();
            if fields.len() != 3
                || fields[0].is_empty()
                || !round_ids.insert(fields[0])
                || !matches!(fields[1], "0" | "1")
                || fields[2].parse::<u64>().is_err()
            {
                return Err(invalid_data(format!(
                    "{}:{} invalid deadline audit row",
                    path.display(),
                    index + 1
                )));
            }
            if fields[1] == "1" {
                exceeded.insert(fields[0].to_owned());
            }
        }
        if round_ids != diagnostic_ids {
            return Err(invalid_data(format!(
                "{} deadline case IDs do not match diagnostics",
                path.display()
            )));
        }
    }
    for diagnostic in diagnostics {
        diagnostic.deadline_exceeded = exceeded.contains(&diagnostic.case_id);
    }
    Ok(())
}

fn percentile(sorted: &[u64], quantile: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (quantile * sorted.len() as f64).ceil() as usize;
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

fn classify(outcome: &KeystrokeCaseOutcome, diagnostic: &DiagnosticRow) -> (FailureClass, String) {
    if diagnostic.deadline_exceeded {
        return (
            FailureClass::Deadline,
            "request exceeded its deadline".into(),
        );
    }
    if !diagnostic.lexicon_hit {
        return (
            FailureClass::Oov,
            "target absent from all enabled lexicon layers".into(),
        );
    }
    if diagnostic.correction_kind != "exact" && !diagnostic.correction_path_available {
        return (
            FailureClass::CorrectionPathMissing,
            "required correction path was not enumerated".into(),
        );
    }
    if diagnostic.generation_rank.is_none() {
        return (
            FailureClass::NotGenerated,
            "target was known but absent from generator output".into(),
        );
    }
    if diagnostic.after_cost_rank.is_none() {
        return (
            FailureClass::CorrectionCostLost,
            "target was generated but removed by correction cost/pruning".into(),
        );
    }
    if outcome.final_rank.is_none() {
        return (
            FailureClass::TargetDropped,
            "target survived generation cost but was dropped before final candidates".into(),
        );
    }
    if outcome.final_rank != Some(1) {
        return (
            FailureClass::RecalledMisranked,
            format!(
                "target final rank is {}",
                outcome.final_rank.unwrap_or_default()
            ),
        );
    }
    if outcome.target_dropouts > 0 || outcome.top1_changes > 2 {
        return (
            FailureClass::UnstableTop1,
            format!(
                "top1_changes={}, target_dropouts={}",
                outcome.top1_changes, outcome.target_dropouts
            ),
        );
    }
    (FailureClass::Passed, "target is stable final Top-1".into())
}

pub fn build(
    cases: Vec<KeystrokeCase>,
    snapshot_rounds: Vec<Vec<SnapshotRow>>,
    diagnostics: Vec<DiagnosticRow>,
) -> io::Result<ErrorLedger> {
    if snapshot_rounds.len() != REQUIRED_REPRODUCIBILITY_ROUNDS {
        return Err(invalid_data(format!(
            "expected exactly {REQUIRED_REPRODUCIBILITY_ROUNDS} snapshot rounds, got {}",
            snapshot_rounds.len()
        )));
    }
    let mut summaries = Vec::with_capacity(snapshot_rounds.len());
    for rows in snapshot_rounds {
        summaries.push(keystroke::score(cases.clone(), rows)?);
    }
    let reference = &summaries[0].outcomes;
    let rounds_identical = summaries
        .iter()
        .skip(1)
        .all(|summary| semantic_outcomes_equal(&summary.outcomes, reference));
    if !rounds_identical {
        return Err(invalid_data(
            "five-round baseline is not reproducible: outcomes differ",
        ));
    }

    let diagnostic_map: BTreeMap<&str, &DiagnosticRow> = diagnostics
        .iter()
        .map(|row| (row.case_id.as_str(), row))
        .collect();
    if diagnostic_map.len() != reference.len() {
        return Err(invalid_data(format!(
            "diagnostic row count {} does not match case count {}",
            diagnostic_map.len(),
            reference.len()
        )));
    }

    let mut rows = Vec::with_capacity(reference.len());
    let mut counts = BTreeMap::new();
    for outcome in reference {
        let diagnostic = diagnostic_map
            .get(outcome.case_id.as_str())
            .ok_or_else(|| {
                invalid_data(format!(
                    "missing diagnostic row for case_id {}",
                    outcome.case_id
                ))
            })?;
        let (failure_class, detail) = classify(outcome, diagnostic);
        *counts.entry(failure_class).or_insert(0) += 1;
        let mut latencies = outcome.snapshot_latencies_us.clone();
        latencies.sort_unstable();
        rows.push(LedgerRow {
            case_id: outcome.case_id.clone(),
            split: outcome.split.clone(),
            domain: outcome.domain.clone(),
            input_mode: outcome.input_mode.clone(),
            target_text: outcome.target_text.clone(),
            correction_kind: diagnostic.correction_kind.clone(),
            correction_path: diagnostic.correction_path.clone(),
            final_rank: outcome.final_rank,
            first_reachable_step_at_5: outcome.first_reachable_step,
            first_reachable_step_at_16: outcome.first_reachable_step_at_16,
            first_reachable_step_at_64: outcome.first_reachable_step_at_64,
            target_dropouts: outcome.target_dropouts,
            latency_p95_us: percentile(&latencies, 0.95),
            generation_rank: diagnostic.generation_rank,
            after_cost_rank: diagnostic.after_cost_rank,
            failure_class,
            detail,
        });
    }
    Ok(ErrorLedger {
        rounds: summaries.len(),
        rounds_identical,
        rows,
        counts,
    })
}

fn semantic_outcomes_equal(left: &[KeystrokeCaseOutcome], right: &[KeystrokeCaseOutcome]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(left, right)| {
            left.case_id == right.case_id
                && left.split == right.split
                && left.domain == right.domain
                && left.input_mode == right.input_mode
                && left.source_class == right.source_class
                && left.target_text == right.target_text
                && left.action_count == right.action_count
                && left.baseline_actions == right.baseline_actions
                && left.actual_actions == right.actual_actions
                && left.final_rank == right.final_rank
                && left.first_reachable_step == right.first_reachable_step
                && left.first_reachable_step_at_16 == right.first_reachable_step_at_16
                && left.first_reachable_step_at_64 == right.first_reachable_step_at_64
                && left.top1_changes == right.top1_changes
                && left.target_dropouts == right.target_dropouts
        })
}

fn optional_number(value: Option<usize>) -> String {
    value
        .map(|number| number.to_string())
        .unwrap_or_else(|| "null".into())
}

impl ErrorLedger {
    pub fn to_json(&self) -> String {
        let mut output = String::from("{\n");
        let _ = writeln!(
            output,
            "  \"schema_version\": {},",
            json::string(SCHEMA_VERSION)
        );
        let _ = writeln!(output, "  \"rounds\": {},", self.rounds);
        let _ = writeln!(output, "  \"rounds_identical\": {},", self.rounds_identical);
        let _ = writeln!(output, "  \"cases\": {},", self.rows.len());
        let _ = writeln!(output, "  \"classified\": {},", self.rows.len());
        output.push_str("  \"failure_counts\": {\n");
        for (index, (kind, count)) in self.counts.iter().enumerate() {
            let _ = writeln!(
                output,
                "    {}: {}{}",
                json::string(kind.as_str()),
                count,
                if index + 1 == self.counts.len() {
                    ""
                } else {
                    ","
                }
            );
        }
        output.push_str("  },\n  \"rows\": [\n");
        for (index, row) in self.rows.iter().enumerate() {
            let _ = write!(
                output,
                concat!(
                    "    {{\"case_id\": {}, \"split\": {}, \"domain\": {}, ",
                    "\"input_mode\": {}, \"target_text\": {}, \"correction_kind\": {}, ",
                    "\"correction_path\": {}, \"final_rank\": {}, ",
                    "\"first_reachable_step_at_5\": {}, \"first_reachable_step_at_16\": {}, ",
                    "\"first_reachable_step_at_64\": {}, \"target_dropouts\": {}, ",
                    "\"latency_p95_us\": {}, \"generation_rank\": {}, \"after_cost_rank\": {}, ",
                    "\"failure_class\": {}, \"detail\": {}}}{}\n"
                ),
                json::string(&row.case_id),
                json::string(&row.split),
                json::string(&row.domain),
                json::string(&row.input_mode),
                json::string(&row.target_text),
                json::string(&row.correction_kind),
                json::string(&row.correction_path),
                optional_number(row.final_rank),
                optional_number(row.first_reachable_step_at_5),
                optional_number(row.first_reachable_step_at_16),
                optional_number(row.first_reachable_step_at_64),
                row.target_dropouts,
                row.latency_p95_us,
                optional_number(row.generation_rank),
                optional_number(row.after_cost_rank),
                json::string(row.failure_class.as_str()),
                json::string(&row.detail),
                if index + 1 == self.rows.len() {
                    ""
                } else {
                    ","
                }
            );
        }
        output.push_str("  ]\n}\n");
        output
    }
}

pub fn write_outputs(ledger: &ErrorLedger, output_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(output_dir)?;
    fs::write(output_dir.join("error-ledger.json"), ledger.to_json())?;
    let mut tsv = String::from(
        "case_id\tsplit\tdomain\tinput_mode\ttarget_text\tcorrection_kind\tcorrection_path\tfinal_rank\tfirst_reachable_step_at_5\tfirst_reachable_step_at_16\tfirst_reachable_step_at_64\ttarget_dropouts\tlatency_p95_us\tgeneration_rank\tafter_cost_rank\tfailure_class\tdetail\n",
    );
    for row in &ledger.rows {
        let _ = writeln!(
            tsv,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            row.case_id,
            row.split,
            row.domain,
            row.input_mode,
            row.target_text,
            row.correction_kind,
            row.correction_path,
            row.final_rank
                .map(|value| value.to_string())
                .unwrap_or_default(),
            row.first_reachable_step_at_5
                .map(|value| value.to_string())
                .unwrap_or_default(),
            row.first_reachable_step_at_16
                .map(|value| value.to_string())
                .unwrap_or_default(),
            row.first_reachable_step_at_64
                .map(|value| value.to_string())
                .unwrap_or_default(),
            row.target_dropouts,
            row.latency_p95_us,
            row.generation_rank
                .map(|value| value.to_string())
                .unwrap_or_default(),
            row.after_cost_rank
                .map(|value| value.to_string())
                .unwrap_or_default(),
            row.failure_class.as_str(),
            row.detail
        );
    }
    fs::write(output_dir.join("error-ledger.tsv"), tsv)?;

    let mut markdown = String::from("# 准确性错误账本\n\n");
    let _ = writeln!(markdown, "- 用例：{}", ledger.rows.len());
    let _ = writeln!(markdown, "- 重放轮数：{}", ledger.rounds);
    let _ = writeln!(markdown, "- 五轮完全一致：{}", ledger.rounds_identical);
    markdown.push_str("\n| 单一归因 | 用例数 |\n|---|---:|\n");
    for (kind, count) in &ledger.counts {
        let _ = writeln!(markdown, "| {} | {} |", kind.as_str(), count);
    }
    markdown.push_str(
        "\n> 每个用例恰好一个归因；先排查超时和词库，再依次定位纠错路径、生成、代价剪枝、最终剪枝与排序。\n",
    );
    fs::write(output_dir.join("error-ledger.md"), markdown)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case() -> KeystrokeCase {
        KeystrokeCase {
            case_id: "e1".into(),
            split: "test".into(),
            domain: "conversation".into(),
            input_mode: "correction".into(),
            actions: vec!["n".into()],
            target_text: "你".into(),
            baseline_actions: 2,
            source_class: "licensed".into(),
            source_ref: "fixture".into(),
        }
    }

    fn snapshots(candidate: &str) -> Vec<SnapshotRow> {
        vec![SnapshotRow {
            case_id: "e1".into(),
            step: 1,
            composition: "n".into(),
            latency_us: 11,
            rank: 1,
            candidate: candidate.into(),
        }]
    }

    fn diagnostic() -> DiagnosticRow {
        DiagnosticRow {
            case_id: "e1".into(),
            correction_kind: "extra-letter".into(),
            correction_path: "bounded-qwerty-insertion".into(),
            lexicon_hit: true,
            correction_path_available: true,
            generation_rank: Some(2),
            after_cost_rank: Some(1),
            deadline_exceeded: false,
        }
    }

    #[test]
    fn assigns_exactly_one_failure_class() {
        let ledger = build(
            vec![case()],
            vec![snapshots("尼"); REQUIRED_REPRODUCIBILITY_ROUNDS],
            vec![diagnostic()],
        )
        .expect("ledger");
        assert_eq!(ledger.rows.len(), 1);
        assert_eq!(ledger.rows[0].failure_class, FailureClass::TargetDropped);
        assert_eq!(ledger.counts.values().sum::<usize>(), 1);
    }

    #[test]
    fn refuses_non_reproducible_rounds() {
        let mut rounds = vec![snapshots("你"); REQUIRED_REPRODUCIBILITY_ROUNDS];
        rounds[4] = snapshots("尼");
        let error = build(vec![case()], rounds, vec![diagnostic()])
            .expect_err("different rounds must fail");
        assert!(error.to_string().contains("not reproducible"));
    }
}
