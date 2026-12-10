use crate::json;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct PredictionRow {
    pub case_id: String,
    pub domain: String,
    pub expected: Vec<String>,
    pub candidate: String,
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct CaseOutcome {
    pub case_id: String,
    pub domain: String,
    pub candidate_count: usize,
    pub expected_rank: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct ScoreSummary {
    pub cases: usize,
    pub covered: usize,
    pub top1: usize,
    pub recall3: usize,
    pub recall5: usize,
    pub recall10: usize,
    pub reciprocal_rank_sum: f64,
    pub outcomes: Vec<CaseOutcome>,
}

impl ScoreSummary {
    pub fn from_outcomes(outcomes: Vec<CaseOutcome>) -> Self {
        let mut result = Self {
            cases: outcomes.len(),
            outcomes,
            ..Self::default()
        };
        for outcome in &result.outcomes {
            if outcome.candidate_count > 0 {
                result.covered += 1;
            }
            if let Some(rank) = outcome.expected_rank {
                if rank == 1 {
                    result.top1 += 1;
                }
                if rank <= 3 {
                    result.recall3 += 1;
                }
                if rank <= 5 {
                    result.recall5 += 1;
                }
                if rank <= 10 {
                    result.recall10 += 1;
                }
                result.reciprocal_rank_sum += 1.0 / rank as f64;
            }
        }
        result
    }

    fn ratio(&self, numerator: usize) -> f64 {
        if self.cases == 0 {
            0.0
        } else {
            numerator as f64 / self.cases as f64
        }
    }

    pub fn mrr(&self) -> f64 {
        if self.cases == 0 {
            0.0
        } else {
            self.reciprocal_rank_sum / self.cases as f64
        }
    }

    pub fn to_json(&self, metric_name: &str) -> String {
        format!(
            concat!(
                "{{\n",
                "  \"metric\": {},\n",
                "  \"cases\": {},\n",
                "  \"coverage\": {:.6},\n",
                "  \"top1\": {:.6},\n",
                "  \"recall_at_3\": {:.6},\n",
                "  \"recall_at_5\": {:.6},\n",
                "  \"recall_at_10\": {:.6},\n",
                "  \"mrr\": {:.6}\n",
                "}}\n"
            ),
            json::string(metric_name),
            self.cases,
            self.ratio(self.covered),
            self.ratio(self.top1),
            self.ratio(self.recall3),
            self.ratio(self.recall5),
            self.ratio(self.recall10),
            self.mrr()
        )
    }

    pub fn to_markdown(&self, title: &str, next_word: bool) -> String {
        let mut output = format!("# {title}\n\n");
        output.push_str("| 指标 | 结果 |\n|---|---:|\n");
        output.push_str(&format!("| 用例数 | {} |\n", self.cases));
        output.push_str(&format!(
            "| 覆盖率 | {:.2}% |\n",
            self.ratio(self.covered) * 100.0
        ));
        output.push_str(&format!(
            "| Top-1 | {:.2}% |\n",
            self.ratio(self.top1) * 100.0
        ));
        output.push_str(&format!(
            "| Recall@3 | {:.2}% |\n",
            self.ratio(self.recall3) * 100.0
        ));
        if !next_word {
            output.push_str(&format!(
                "| Recall@5 | {:.2}% |\n",
                self.ratio(self.recall5) * 100.0
            ));
            output.push_str(&format!(
                "| Recall@10 | {:.2}% |\n",
                self.ratio(self.recall10) * 100.0
            ));
        }
        output.push_str(&format!("| MRR | {:.4} |\n", self.mrr()));
        output.push_str("\n> 指标只描述输入文件中的候选排序，不代表端到端输入法体验。\n");
        output
    }
}

pub fn read_prediction_rows(path: &Path) -> io::Result<Vec<PredictionRow>> {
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
        if fields.len() != 5 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}:{} expected 5 TSV columns", path.display(), index + 1),
            ));
        }
        let score = fields[4].parse::<f64>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}:{} invalid score", path.display(), index + 1),
            )
        })?;
        rows.push(PredictionRow {
            case_id: fields[0].to_owned(),
            domain: fields[1].to_owned(),
            expected: fields[2]
                .split('|')
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect(),
            candidate: fields[3].to_owned(),
            score,
        });
    }
    Ok(rows)
}

pub fn score_prediction_rows(rows: Vec<PredictionRow>) -> ScoreSummary {
    let mut grouped: BTreeMap<String, Vec<PredictionRow>> = BTreeMap::new();
    for row in rows {
        grouped.entry(row.case_id.clone()).or_default().push(row);
    }

    let mut outcomes = Vec::with_capacity(grouped.len());
    for (case_id, mut rows) in grouped {
        rows.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| left.candidate.cmp(&right.candidate))
        });
        let domain = rows
            .first()
            .map(|row| row.domain.clone())
            .unwrap_or_default();
        let expected = rows
            .first()
            .map(|row| row.expected.clone())
            .unwrap_or_default();
        let candidates: Vec<&PredictionRow> = rows
            .iter()
            .filter(|row| !row.candidate.is_empty())
            .collect();
        let expected_rank = candidates
            .iter()
            .position(|row| expected.iter().any(|value| value == &row.candidate))
            .map(|position| position + 1);
        outcomes.push(CaseOutcome {
            case_id,
            domain,
            candidate_count: candidates.len(),
            expected_rank,
        });
    }
    ScoreSummary::from_outcomes(outcomes)
}

pub fn write_score_outputs(
    summary: &ScoreSummary,
    output_dir: &Path,
    stem: &str,
    title: &str,
    next_word: bool,
) -> io::Result<()> {
    fs::create_dir_all(output_dir)?;
    fs::write(
        output_dir.join(format!("{stem}.json")),
        summary.to_json(stem),
    )?;
    fs::write(
        output_dir.join(format!("{stem}.md")),
        summary.to_markdown(title, next_word),
    )?;
    let mut cases = String::from("case_id\tdomain\tcandidate_count\texpected_rank\n");
    for outcome in &summary.outcomes {
        cases.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            outcome.case_id,
            outcome.domain,
            outcome.candidate_count,
            outcome
                .expected_rank
                .map(|value| value.to_string())
                .unwrap_or_default()
        ));
    }
    fs::write(output_dir.join(format!("{stem}-cases.tsv")), cases)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scores_ranked_predictions() {
        let rows = vec![
            PredictionRow {
                case_id: "a".into(),
                domain: "daily".into(),
                expected: vec!["你好".into()],
                candidate: "你号".into(),
                score: 2.0,
            },
            PredictionRow {
                case_id: "a".into(),
                domain: "daily".into(),
                expected: vec!["你好".into()],
                candidate: "你好".into(),
                score: 1.0,
            },
        ];
        let summary = score_prediction_rows(rows);
        assert_eq!(summary.cases, 1);
        assert_eq!(summary.top1, 0);
        assert_eq!(summary.recall3, 1);
        assert_eq!(summary.outcomes[0].expected_rank, Some(2));
    }
}
