use crate::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;

const SCHEMA_VERSION: &str = "cnime-keystroke-v1";
const MAX_CANDIDATES_PER_SNAPSHOT: usize = 64;

#[derive(Debug, Clone)]
pub struct KeystrokeCase {
    pub case_id: String,
    pub split: String,
    pub domain: String,
    pub input_mode: String,
    pub actions: Vec<String>,
    pub target_text: String,
    pub baseline_actions: usize,
    pub source_class: String,
    pub source_ref: String,
}

#[derive(Debug, Clone)]
pub struct SnapshotRow {
    pub case_id: String,
    pub step: usize,
    pub composition: String,
    pub latency_us: u64,
    pub rank: usize,
    pub candidate: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeystrokeCaseOutcome {
    pub case_id: String,
    pub split: String,
    pub domain: String,
    pub input_mode: String,
    pub source_class: String,
    pub target_text: String,
    pub action_count: usize,
    pub baseline_actions: usize,
    pub actual_actions: usize,
    pub final_rank: Option<usize>,
    pub first_reachable_step: Option<usize>,
    pub first_reachable_step_at_16: Option<usize>,
    pub first_reachable_step_at_64: Option<usize>,
    pub top1_changes: usize,
    pub target_dropouts: usize,
    pub snapshot_latencies_us: Vec<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct KeystrokeMetrics {
    pub cases: usize,
    pub snapshots: usize,
    pub final_top1: usize,
    pub final_recall5: usize,
    pub final_recall16: usize,
    pub final_recall64: usize,
    pub ever_recall5: usize,
    pub reciprocal_rank_sum_at5: f64,
    pub total_baseline_actions: usize,
    pub total_actual_actions: usize,
    pub top1_changes: usize,
    pub target_dropouts: usize,
    pub latency_p50_us: u64,
    pub latency_p95_us: u64,
    pub latency_p99_us: u64,
}

impl KeystrokeMetrics {
    fn ratio(&self, numerator: usize) -> f64 {
        if self.cases == 0 {
            0.0
        } else {
            numerator as f64 / self.cases as f64
        }
    }

    pub fn final_top1_rate(&self) -> f64 {
        self.ratio(self.final_top1)
    }

    pub fn final_recall5_rate(&self) -> f64 {
        self.ratio(self.final_recall5)
    }

    pub fn final_recall16_rate(&self) -> f64 {
        self.ratio(self.final_recall16)
    }

    pub fn final_recall64_rate(&self) -> f64 {
        self.ratio(self.final_recall64)
    }

    pub fn ever_recall5_rate(&self) -> f64 {
        self.ratio(self.ever_recall5)
    }

    pub fn mrr_at5(&self) -> f64 {
        if self.cases == 0 {
            0.0
        } else {
            self.reciprocal_rank_sum_at5 / self.cases as f64
        }
    }

    pub fn keystroke_saving_rate(&self) -> f64 {
        if self.total_baseline_actions == 0 {
            0.0
        } else {
            1.0 - self.total_actual_actions as f64 / self.total_baseline_actions as f64
        }
    }

    pub fn top1_changes_per_case(&self) -> f64 {
        if self.cases == 0 {
            0.0
        } else {
            self.top1_changes as f64 / self.cases as f64
        }
    }

    pub fn target_dropouts_per_case(&self) -> f64 {
        if self.cases == 0 {
            0.0
        } else {
            self.target_dropouts as f64 / self.cases as f64
        }
    }
}

#[derive(Debug, Clone)]
pub struct KeystrokeSummary {
    pub overall: KeystrokeMetrics,
    pub by_domain: BTreeMap<String, KeystrokeMetrics>,
    pub by_input_mode: BTreeMap<String, KeystrokeMetrics>,
    pub failure_counts: BTreeMap<String, usize>,
    pub outcomes: Vec<KeystrokeCaseOutcome>,
}

#[derive(Debug, Clone)]
struct Snapshot {
    latency_us: u64,
    candidates: Vec<String>,
}

#[derive(Debug, Default)]
struct SnapshotBuilder {
    composition: Option<String>,
    latency_us: Option<u64>,
    candidates: BTreeMap<usize, String>,
    empty_marker: bool,
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn validate_action_token(token: &str) -> bool {
    const NAMED_ACTIONS: &[&str] = &[
        "<BS>", "<DEL>", "<LEFT>", "<RIGHT>", "<HOME>", "<END>", "<ESC>", "<TAB>", "<SPACE>",
    ];
    NAMED_ACTIONS.contains(&token)
        || (token.chars().count() == 1
            && token.is_ascii()
            && !token.as_bytes()[0].is_ascii_control()
            && token != "|")
}

pub fn read_cases(path: &Path) -> io::Result<Vec<KeystrokeCase>> {
    let content = fs::read_to_string(path)?;
    let mut cases = Vec::new();
    let mut case_ids = BTreeSet::new();

    for (index, raw_line) in content.lines().enumerate() {
        if index == 0 && raw_line.starts_with("case_id\t") {
            continue;
        }
        if raw_line.trim().is_empty() || raw_line.trim_start().starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = raw_line.split('\t').collect();
        if fields.len() != 9 {
            return Err(invalid_data(format!(
                "{}:{} expected 9 TSV columns",
                path.display(),
                index + 1
            )));
        }
        if fields.iter().any(|field| field.contains(['\r', '\n'])) {
            return Err(invalid_data(format!(
                "{}:{} contains a line break in a field",
                path.display(),
                index + 1
            )));
        }

        let case_id = fields[0].to_owned();
        if case_id.is_empty() || !case_ids.insert(case_id.clone()) {
            return Err(invalid_data(format!(
                "{}:{} empty or duplicate case_id",
                path.display(),
                index + 1
            )));
        }
        if !matches!(fields[1], "train" | "validation" | "test" | "smoke") {
            return Err(invalid_data(format!(
                "{}:{} invalid split",
                path.display(),
                index + 1
            )));
        }
        if fields[2].is_empty() {
            return Err(invalid_data(format!(
                "{}:{} empty domain",
                path.display(),
                index + 1
            )));
        }
        if !matches!(
            fields[3],
            "exact" | "typo" | "abbreviation" | "correction" | "mixed"
        ) {
            return Err(invalid_data(format!(
                "{}:{} invalid input_mode",
                path.display(),
                index + 1
            )));
        }

        let actions: Vec<String> = fields[4].split('|').map(str::to_owned).collect();
        if actions.is_empty() || actions.iter().any(|action| !validate_action_token(action)) {
            return Err(invalid_data(format!(
                "{}:{} invalid action sequence",
                path.display(),
                index + 1
            )));
        }
        if fields[5].is_empty() {
            return Err(invalid_data(format!(
                "{}:{} empty target_text",
                path.display(),
                index + 1
            )));
        }
        let baseline_actions = fields[6].parse::<usize>().map_err(|_| {
            invalid_data(format!(
                "{}:{} invalid baseline_actions",
                path.display(),
                index + 1
            ))
        })?;
        if baseline_actions == 0 {
            return Err(invalid_data(format!(
                "{}:{} baseline_actions must be positive",
                path.display(),
                index + 1
            )));
        }
        if !matches!(
            fields[7],
            "synthetic" | "licensed" | "consented-deidentified"
        ) {
            return Err(invalid_data(format!(
                "{}:{} invalid source_class",
                path.display(),
                index + 1
            )));
        }
        if fields[8].is_empty() {
            return Err(invalid_data(format!(
                "{}:{} empty source_ref",
                path.display(),
                index + 1
            )));
        }

        cases.push(KeystrokeCase {
            case_id,
            split: fields[1].to_owned(),
            domain: fields[2].to_owned(),
            input_mode: fields[3].to_owned(),
            actions,
            target_text: fields[5].to_owned(),
            baseline_actions,
            source_class: fields[7].to_owned(),
            source_ref: fields[8].to_owned(),
        });
    }

    if cases.is_empty() {
        return Err(invalid_data(format!(
            "{} contains no keystroke cases",
            path.display()
        )));
    }
    Ok(cases)
}

pub fn read_snapshot_rows(path: &Path) -> io::Result<Vec<SnapshotRow>> {
    let content = fs::read_to_string(path)?;
    let mut rows = Vec::new();

    for (index, raw_line) in content.lines().enumerate() {
        if index == 0 && raw_line.starts_with("case_id\t") {
            continue;
        }
        if raw_line.trim().is_empty() || raw_line.trim_start().starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = raw_line.split('\t').collect();
        if fields.len() != 6 {
            return Err(invalid_data(format!(
                "{}:{} expected 6 TSV columns",
                path.display(),
                index + 1
            )));
        }
        let step = fields[1]
            .parse::<usize>()
            .map_err(|_| invalid_data(format!("{}:{} invalid step", path.display(), index + 1)))?;
        let latency_us = fields[3].parse::<u64>().map_err(|_| {
            invalid_data(format!(
                "{}:{} invalid latency_us",
                path.display(),
                index + 1
            ))
        })?;
        let rank = fields[4]
            .parse::<usize>()
            .map_err(|_| invalid_data(format!("{}:{} invalid rank", path.display(), index + 1)))?;
        if fields[0].is_empty() || step == 0 {
            return Err(invalid_data(format!(
                "{}:{} empty case_id or zero step",
                path.display(),
                index + 1
            )));
        }
        if (rank == 0) != fields[5].is_empty() {
            return Err(invalid_data(format!(
                "{}:{} rank 0 must be the empty-candidate marker",
                path.display(),
                index + 1
            )));
        }
        rows.push(SnapshotRow {
            case_id: fields[0].to_owned(),
            step,
            composition: fields[2].to_owned(),
            latency_us,
            rank,
            candidate: fields[5].to_owned(),
        });
    }

    if rows.is_empty() {
        return Err(invalid_data(format!(
            "{} contains no candidate snapshots",
            path.display()
        )));
    }
    Ok(rows)
}

fn percentile(sorted: &[u64], quantile: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (quantile * sorted.len() as f64).ceil() as usize;
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

fn metrics_for(outcomes: &[&KeystrokeCaseOutcome]) -> KeystrokeMetrics {
    let mut metrics = KeystrokeMetrics {
        cases: outcomes.len(),
        ..KeystrokeMetrics::default()
    };
    let mut latencies = Vec::new();

    for outcome in outcomes {
        metrics.snapshots += outcome.snapshot_latencies_us.len();
        metrics.total_baseline_actions += outcome.baseline_actions;
        metrics.total_actual_actions += outcome.actual_actions;
        metrics.top1_changes += outcome.top1_changes;
        metrics.target_dropouts += outcome.target_dropouts;
        if let Some(rank) = outcome.final_rank {
            if rank == 1 {
                metrics.final_top1 += 1;
            }
            if rank <= 5 {
                metrics.final_recall5 += 1;
                metrics.reciprocal_rank_sum_at5 += 1.0 / rank as f64;
            }
            if rank <= 16 {
                metrics.final_recall16 += 1;
            }
            if rank <= 64 {
                metrics.final_recall64 += 1;
            }
        }
        if outcome.first_reachable_step.is_some() {
            metrics.ever_recall5 += 1;
        }
        latencies.extend_from_slice(&outcome.snapshot_latencies_us);
    }

    latencies.sort_unstable();
    metrics.latency_p50_us = percentile(&latencies, 0.50);
    metrics.latency_p95_us = percentile(&latencies, 0.95);
    metrics.latency_p99_us = percentile(&latencies, 0.99);
    metrics
}

fn failures_for(outcome: &KeystrokeCaseOutcome) -> Vec<(&'static str, String)> {
    let mut failures = Vec::new();
    match outcome.final_rank {
        None => failures.push((
            "final-miss",
            "target absent from final candidates".to_owned(),
        )),
        Some(rank) if rank > 5 => {
            failures.push(("final-outside-top5", format!("target final rank is {rank}")))
        }
        Some(rank) if rank > 1 => {
            failures.push(("final-not-top1", format!("target final rank is {rank}")))
        }
        Some(_) => {}
    }
    if outcome.first_reachable_step.is_none() {
        failures.push((
            "never-top5",
            "target never entered Top-5 during the trace".to_owned(),
        ));
    }
    if outcome.actual_actions > outcome.baseline_actions {
        failures.push((
            "negative-savings",
            format!(
                "actual actions {} exceed baseline {}",
                outcome.actual_actions, outcome.baseline_actions
            ),
        ));
    }
    let mut latencies = outcome.snapshot_latencies_us.clone();
    latencies.sort_unstable();
    let p95 = percentile(&latencies, 0.95);
    if p95 > 25_000 {
        failures.push(("slow-p95", format!("per-case snapshot P95 is {p95} us")));
    }
    failures
}

pub fn score(cases: Vec<KeystrokeCase>, rows: Vec<SnapshotRow>) -> io::Result<KeystrokeSummary> {
    let case_map: BTreeMap<&str, &KeystrokeCase> = cases
        .iter()
        .map(|case| (case.case_id.as_str(), case))
        .collect();
    let mut builders: BTreeMap<(String, usize), SnapshotBuilder> = BTreeMap::new();

    for row in rows {
        let Some(case) = case_map.get(row.case_id.as_str()) else {
            return Err(invalid_data(format!(
                "snapshot references unknown case_id {}",
                row.case_id
            )));
        };
        if row.step > case.actions.len() {
            return Err(invalid_data(format!(
                "{} step {} exceeds {} action(s)",
                row.case_id,
                row.step,
                case.actions.len()
            )));
        }

        let builder = builders.entry((row.case_id.clone(), row.step)).or_default();
        if let Some(composition) = &builder.composition {
            if composition != &row.composition {
                return Err(invalid_data(format!(
                    "{} step {} has inconsistent composition",
                    row.case_id, row.step
                )));
            }
        } else {
            builder.composition = Some(row.composition);
        }
        if let Some(latency_us) = builder.latency_us {
            if latency_us != row.latency_us {
                return Err(invalid_data(format!(
                    "{} step {} has inconsistent latency",
                    row.case_id, row.step
                )));
            }
        } else {
            builder.latency_us = Some(row.latency_us);
        }

        if row.rank == 0 {
            if builder.empty_marker || !builder.candidates.is_empty() {
                return Err(invalid_data(format!(
                    "{} step {} has a duplicate or mixed empty marker",
                    row.case_id, row.step
                )));
            }
            builder.empty_marker = true;
        } else {
            if builder.empty_marker || builder.candidates.insert(row.rank, row.candidate).is_some()
            {
                return Err(invalid_data(format!(
                    "{} step {} has a duplicate rank or mixed empty marker",
                    row.case_id, row.step
                )));
            }
        }
    }

    let mut outcomes = Vec::with_capacity(cases.len());
    for case in &cases {
        let mut snapshots = Vec::with_capacity(case.actions.len());
        for step in 1..=case.actions.len() {
            let Some(builder) = builders.remove(&(case.case_id.clone(), step)) else {
                return Err(invalid_data(format!(
                    "{} is missing snapshot step {}",
                    case.case_id, step
                )));
            };
            if builder.candidates.len() > MAX_CANDIDATES_PER_SNAPSHOT {
                return Err(invalid_data(format!(
                    "{} step {} exceeds {} candidates",
                    case.case_id, step, MAX_CANDIDATES_PER_SNAPSHOT
                )));
            }
            if !builder.empty_marker {
                for expected_rank in 1..=builder.candidates.len() {
                    if !builder.candidates.contains_key(&expected_rank) {
                        return Err(invalid_data(format!(
                            "{} step {} candidate ranks are not contiguous",
                            case.case_id, step
                        )));
                    }
                }
            }
            let candidates: Vec<String> = builder.candidates.into_values().collect();
            let unique_candidates: BTreeSet<&str> = candidates.iter().map(String::as_str).collect();
            if unique_candidates.len() != candidates.len() {
                return Err(invalid_data(format!(
                    "{} step {} contains duplicate candidates",
                    case.case_id, step
                )));
            }
            snapshots.push(Snapshot {
                latency_us: builder.latency_us.unwrap_or_default(),
                candidates,
            });
        }

        let final_rank = snapshots
            .last()
            .and_then(|snapshot| {
                snapshot
                    .candidates
                    .iter()
                    .position(|candidate| candidate == &case.target_text)
            })
            .map(|position| position + 1);
        let first_reachable_step = snapshots.iter().enumerate().find_map(|(index, snapshot)| {
            snapshot
                .candidates
                .iter()
                .take(5)
                .any(|candidate| candidate == &case.target_text)
                .then_some(index + 1)
        });
        let first_reachable_step_at_16 =
            snapshots.iter().enumerate().find_map(|(index, snapshot)| {
                snapshot
                    .candidates
                    .iter()
                    .take(16)
                    .any(|candidate| candidate == &case.target_text)
                    .then_some(index + 1)
            });
        let first_reachable_step_at_64 =
            snapshots.iter().enumerate().find_map(|(index, snapshot)| {
                snapshot
                    .candidates
                    .iter()
                    .take(64)
                    .any(|candidate| candidate == &case.target_text)
                    .then_some(index + 1)
            });
        let actual_actions = first_reachable_step
            .map(|step| step + 1)
            .unwrap_or(case.actions.len() + 1);
        let top1_changes = snapshots
            .windows(2)
            .filter(|pair| pair[0].candidates.first() != pair[1].candidates.first())
            .count();
        let target_in_top5: Vec<bool> = snapshots
            .iter()
            .map(|snapshot| {
                snapshot
                    .candidates
                    .iter()
                    .take(5)
                    .any(|candidate| candidate == &case.target_text)
            })
            .collect();
        let target_dropouts = target_in_top5
            .windows(2)
            .filter(|pair| pair[0] && !pair[1])
            .count();

        outcomes.push(KeystrokeCaseOutcome {
            case_id: case.case_id.clone(),
            split: case.split.clone(),
            domain: case.domain.clone(),
            input_mode: case.input_mode.clone(),
            source_class: case.source_class.clone(),
            target_text: case.target_text.clone(),
            action_count: case.actions.len(),
            baseline_actions: case.baseline_actions,
            actual_actions,
            final_rank,
            first_reachable_step,
            first_reachable_step_at_16,
            first_reachable_step_at_64,
            top1_changes,
            target_dropouts,
            snapshot_latencies_us: snapshots
                .iter()
                .map(|snapshot| snapshot.latency_us)
                .collect(),
        });
    }

    if !builders.is_empty() {
        return Err(invalid_data("unconsumed candidate snapshots"));
    }

    let outcome_refs: Vec<&KeystrokeCaseOutcome> = outcomes.iter().collect();
    let overall = metrics_for(&outcome_refs);
    let mut domain_groups: BTreeMap<String, Vec<&KeystrokeCaseOutcome>> = BTreeMap::new();
    let mut mode_groups: BTreeMap<String, Vec<&KeystrokeCaseOutcome>> = BTreeMap::new();
    for outcome in &outcomes {
        domain_groups
            .entry(outcome.domain.clone())
            .or_default()
            .push(outcome);
        mode_groups
            .entry(outcome.input_mode.clone())
            .or_default()
            .push(outcome);
    }

    let mut failure_counts = BTreeMap::new();
    for outcome in &outcomes {
        for (kind, _) in failures_for(outcome) {
            *failure_counts.entry(kind.to_owned()).or_insert(0) += 1;
        }
    }

    Ok(KeystrokeSummary {
        overall,
        by_domain: domain_groups
            .into_iter()
            .map(|(name, outcomes)| (name, metrics_for(&outcomes)))
            .collect(),
        by_input_mode: mode_groups
            .into_iter()
            .map(|(name, outcomes)| (name, metrics_for(&outcomes)))
            .collect(),
        failure_counts,
        outcomes,
    })
}

fn metrics_json(metrics: &KeystrokeMetrics, indent: &str) -> String {
    format!(
        concat!(
            "{{\n",
            "{indent}  \"cases\": {cases},\n",
            "{indent}  \"snapshots\": {snapshots},\n",
            "{indent}  \"final_top1\": {top1:.6},\n",
            "{indent}  \"final_recall_at_5\": {recall5:.6},\n",
            "{indent}  \"final_recall_at_16\": {recall16:.6},\n",
            "{indent}  \"final_recall_at_64\": {recall64:.6},\n",
            "{indent}  \"final_mrr_at_5\": {mrr5:.6},\n",
            "{indent}  \"ever_recall_at_5\": {ever5:.6},\n",
            "{indent}  \"keystroke_saving_rate\": {ksr:.6},\n",
            "{indent}  \"total_baseline_actions\": {baseline},\n",
            "{indent}  \"total_actual_actions\": {actual},\n",
            "{indent}  \"top1_changes_per_case\": {changes:.6},\n",
            "{indent}  \"target_dropouts_per_case\": {dropouts:.6},\n",
            "{indent}  \"latency_us\": {{\"p50\": {p50}, \"p95\": {p95}, \"p99\": {p99}}}\n",
            "{indent}}}"
        ),
        indent = indent,
        cases = metrics.cases,
        snapshots = metrics.snapshots,
        top1 = metrics.final_top1_rate(),
        recall5 = metrics.final_recall5_rate(),
        recall16 = metrics.final_recall16_rate(),
        recall64 = metrics.final_recall64_rate(),
        mrr5 = metrics.mrr_at5(),
        ever5 = metrics.ever_recall5_rate(),
        ksr = metrics.keystroke_saving_rate(),
        baseline = metrics.total_baseline_actions,
        actual = metrics.total_actual_actions,
        changes = metrics.top1_changes_per_case(),
        dropouts = metrics.target_dropouts_per_case(),
        p50 = metrics.latency_p50_us,
        p95 = metrics.latency_p95_us,
        p99 = metrics.latency_p99_us
    )
}

fn slice_json(slices: &BTreeMap<String, KeystrokeMetrics>, indent: &str) -> String {
    let mut output = String::from("{\n");
    for (index, (name, metrics)) in slices.iter().enumerate() {
        let _ = write!(
            output,
            "{indent}  {}: {}{}",
            json::string(name),
            metrics_json(metrics, &format!("{indent}  ")),
            if index + 1 == slices.len() {
                "\n"
            } else {
                ",\n"
            }
        );
    }
    output.push_str(indent);
    output.push('}');
    output
}

fn counts_json(counts: &BTreeMap<String, usize>, indent: &str) -> String {
    let mut output = String::from("{");
    if !counts.is_empty() {
        output.push('\n');
    }
    for (index, (name, count)) in counts.iter().enumerate() {
        let _ = write!(
            output,
            "{indent}  {}: {}{}",
            json::string(name),
            count,
            if index + 1 == counts.len() {
                "\n"
            } else {
                ",\n"
            }
        );
    }
    if !counts.is_empty() {
        output.push_str(indent);
    }
    output.push('}');
    output
}

impl KeystrokeSummary {
    pub fn to_json(&self) -> String {
        format!(
            concat!(
                "{{\n",
                "  \"schema_version\": {},\n",
                "  \"overall\": {},\n",
                "  \"by_domain\": {},\n",
                "  \"by_input_mode\": {},\n",
                "  \"failure_counts\": {}\n",
                "}}\n"
            ),
            json::string(SCHEMA_VERSION),
            metrics_json(&self.overall, "  "),
            slice_json(&self.by_domain, "  "),
            slice_json(&self.by_input_mode, "  "),
            counts_json(&self.failure_counts, "  ")
        )
    }

    pub fn to_markdown(&self) -> String {
        let mut output = String::from("# 真实按键轨迹评分\n\n");
        output.push_str("| 指标 | 结果 |\n|---|---:|\n");
        let _ = writeln!(output, "| 用例数 | {} |", self.overall.cases);
        let _ = writeln!(output, "| 候选快照数 | {} |", self.overall.snapshots);
        let _ = writeln!(
            output,
            "| 最终 Top-1 | {:.2}% |",
            self.overall.final_top1_rate() * 100.0
        );
        let _ = writeln!(
            output,
            "| 最终 Recall@5 | {:.2}% |",
            self.overall.final_recall5_rate() * 100.0
        );
        let _ = writeln!(
            output,
            "| 最终 Recall@16 | {:.2}% |",
            self.overall.final_recall16_rate() * 100.0
        );
        let _ = writeln!(
            output,
            "| 最终 Recall@64 | {:.2}% |",
            self.overall.final_recall64_rate() * 100.0
        );
        let _ = writeln!(output, "| 最终 MRR@5 | {:.4} |", self.overall.mrr_at5());
        let _ = writeln!(
            output,
            "| 任一步 Recall@5 | {:.2}% |",
            self.overall.ever_recall5_rate() * 100.0
        );
        let _ = writeln!(
            output,
            "| 按键节省率 | {:.2}% |",
            self.overall.keystroke_saving_rate() * 100.0
        );
        let _ = writeln!(
            output,
            "| Top-1 变化/用例 | {:.2} |",
            self.overall.top1_changes_per_case()
        );
        let _ = writeln!(
            output,
            "| 目标跌出 Top-5/用例 | {:.2} |",
            self.overall.target_dropouts_per_case()
        );
        let _ = writeln!(
            output,
            "| 快照延迟 P50/P95/P99 | {}/{}/{} us |",
            self.overall.latency_p50_us, self.overall.latency_p95_us, self.overall.latency_p99_us
        );
        let _ = writeln!(
            output,
            "| 失败标签数 | {} |",
            self.failure_counts.values().sum::<usize>()
        );
        output.push_str(
            "\n> 本报告只评分显式提供的离线轨迹和候选快照；smoke 夹具不能代表产品质量。\n",
        );
        output
    }
}

pub fn write_outputs(summary: &KeystrokeSummary, output_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(output_dir)?;
    fs::write(output_dir.join("keystroke-score.json"), summary.to_json())?;
    fs::write(output_dir.join("keystroke-score.md"), summary.to_markdown())?;

    let mut cases = String::from(
        "case_id\tsplit\tdomain\tinput_mode\tsource_class\ttarget_text\taction_count\tbaseline_actions\tactual_actions\tfinal_rank\tfirst_reachable_step_at_5\tfirst_reachable_step_at_16\tfirst_reachable_step_at_64\ttop1_changes\ttarget_dropouts\n",
    );
    for outcome in &summary.outcomes {
        let _ = writeln!(
            cases,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            outcome.case_id,
            outcome.split,
            outcome.domain,
            outcome.input_mode,
            outcome.source_class,
            outcome.target_text,
            outcome.action_count,
            outcome.baseline_actions,
            outcome.actual_actions,
            outcome
                .final_rank
                .map(|value| value.to_string())
                .unwrap_or_default(),
            outcome
                .first_reachable_step
                .map(|value| value.to_string())
                .unwrap_or_default(),
            outcome
                .first_reachable_step_at_16
                .map(|value| value.to_string())
                .unwrap_or_default(),
            outcome
                .first_reachable_step_at_64
                .map(|value| value.to_string())
                .unwrap_or_default(),
            outcome.top1_changes,
            outcome.target_dropouts
        );
    }
    fs::write(output_dir.join("keystroke-score-cases.tsv"), cases)?;

    let mut failures = String::from("case_id\tdomain\tinput_mode\tfailure_kind\tdetail\n");
    for outcome in &summary.outcomes {
        for (kind, detail) in failures_for(outcome) {
            let _ = writeln!(
                failures,
                "{}\t{}\t{}\t{}\t{}",
                outcome.case_id, outcome.domain, outcome.input_mode, kind, detail
            );
        }
    }
    fs::write(output_dir.join("keystroke-score-failures.tsv"), failures)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case() -> KeystrokeCase {
        KeystrokeCase {
            case_id: "k1".into(),
            split: "smoke".into(),
            domain: "daily".into(),
            input_mode: "typo".into(),
            actions: vec!["n".into(), "i".into()],
            target_text: "你".into(),
            baseline_actions: 3,
            source_class: "synthetic".into(),
            source_ref: "unit".into(),
        }
    }

    #[test]
    fn scores_earliest_reachable_candidate_and_final_rank() {
        let rows = vec![
            SnapshotRow {
                case_id: "k1".into(),
                step: 1,
                composition: "n".into(),
                latency_us: 10,
                rank: 1,
                candidate: "呢".into(),
            },
            SnapshotRow {
                case_id: "k1".into(),
                step: 1,
                composition: "n".into(),
                latency_us: 10,
                rank: 2,
                candidate: "你".into(),
            },
            SnapshotRow {
                case_id: "k1".into(),
                step: 2,
                composition: "ni".into(),
                latency_us: 20,
                rank: 1,
                candidate: "你".into(),
            },
        ];
        let summary = score(vec![case()], rows).expect("score");
        assert_eq!(summary.overall.cases, 1);
        assert_eq!(summary.overall.final_top1, 1);
        assert_eq!(summary.overall.final_recall5, 1);
        assert_eq!(summary.outcomes[0].first_reachable_step, Some(1));
        assert_eq!(summary.outcomes[0].actual_actions, 2);
        assert_eq!(summary.overall.latency_p95_us, 20);
        assert!((summary.overall.keystroke_saving_rate() - 1.0 / 3.0).abs() < 1e-9);
        assert!(summary.failure_counts.is_empty());
    }

    #[test]
    fn clusters_missing_and_unreachable_targets() {
        let rows = vec![
            SnapshotRow {
                case_id: "k1".into(),
                step: 1,
                composition: "n".into(),
                latency_us: 10,
                rank: 1,
                candidate: "呢".into(),
            },
            SnapshotRow {
                case_id: "k1".into(),
                step: 2,
                composition: "ni".into(),
                latency_us: 20,
                rank: 1,
                candidate: "尼".into(),
            },
        ];
        let summary = score(vec![case()], rows).expect("score");
        assert_eq!(summary.failure_counts.get("final-miss"), Some(&1));
        assert_eq!(summary.failure_counts.get("never-top5"), Some(&1));
    }

    #[test]
    fn rejects_a_missing_snapshot_step() {
        let rows = vec![SnapshotRow {
            case_id: "k1".into(),
            step: 2,
            composition: "ni".into(),
            latency_us: 20,
            rank: 1,
            candidate: "你".into(),
        }];
        let error = score(vec![case()], rows).expect_err("missing step must fail");
        assert!(error.to_string().contains("missing snapshot step 1"));
    }
}
