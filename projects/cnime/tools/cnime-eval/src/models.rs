use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct ModelCandidate {
    pub model_id: String,
    pub role: String,
    pub architecture: String,
    pub raw_mib: Option<f64>,
    pub quantized_min_mib: Option<f64>,
    pub quantized_max_mib: Option<f64>,
    pub license: String,
    pub license_status: String,
    pub source_url: String,
    pub notes: String,
}

#[derive(Debug, Clone)]
pub struct Assessment {
    pub candidate: ModelCandidate,
    pub decision: String,
    pub reasons: Vec<String>,
}

fn parse_optional_number(value: &str) -> io::Result<Option<f64>> {
    if value.is_empty() || value.eq_ignore_ascii_case("unknown") {
        return Ok(None);
    }
    value.parse::<f64>().map(Some).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid numeric value: {value}"),
        )
    })
}

pub fn read_manifest(path: &Path) -> io::Result<Vec<ModelCandidate>> {
    let content = fs::read_to_string(path)?;
    let mut models = Vec::new();
    for (index, raw_line) in content.lines().enumerate() {
        if index == 0 && raw_line.starts_with("model_id\t") {
            continue;
        }
        if raw_line.trim().is_empty() || raw_line.trim_start().starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = raw_line.split('\t').collect();
        if fields.len() != 10 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}:{} expected 10 TSV columns", path.display(), index + 1),
            ));
        }
        models.push(ModelCandidate {
            model_id: fields[0].to_owned(),
            role: fields[1].to_owned(),
            architecture: fields[2].to_owned(),
            raw_mib: parse_optional_number(fields[3])?,
            quantized_min_mib: parse_optional_number(fields[4])?,
            quantized_max_mib: parse_optional_number(fields[5])?,
            license: fields[6].to_owned(),
            license_status: fields[7].to_owned(),
            source_url: fields[8].to_owned(),
            notes: fields[9].to_owned(),
        });
    }
    Ok(models)
}

pub fn read_policy(path: &Path) -> io::Result<BTreeMap<String, f64>> {
    let content = fs::read_to_string(path)?;
    let mut policy = BTreeMap::new();
    for (index, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}:{} expected key=value", path.display(), index + 1),
            ));
        };
        let number = value.trim().parse::<f64>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}:{} invalid number", path.display(), index + 1),
            )
        })?;
        policy.insert(key.trim().to_owned(), number);
    }
    Ok(policy)
}

fn required(policy: &BTreeMap<String, f64>, key: &str) -> io::Result<f64> {
    policy.get(key).copied().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("policy is missing {key}"),
        )
    })
}

pub fn assess(
    models: Vec<ModelCandidate>,
    policy: &BTreeMap<String, f64>,
) -> io::Result<Vec<Assessment>> {
    let hard_max = required(policy, "base_model_file_mib_hard")?;
    let rerank_preferred = required(policy, "reranker_file_mib_preferred")?;
    let next_preferred = required(policy, "next_word_file_mib_preferred")?;
    let grammar_preferred = required(policy, "grammar_file_mib_preferred")?;

    let mut assessments = Vec::with_capacity(models.len());
    for candidate in models {
        let mut reasons = Vec::new();
        let mut decision = "benchmark".to_owned();

        if candidate.license_status != "cleared" {
            decision = "hold-license".to_owned();
            reasons.push(format!(
                "license status is {} ({})",
                candidate.license_status, candidate.license
            ));
        }

        let preferred = match candidate.role.as_str() {
            "rerank" => rerank_preferred,
            "next-word" => next_preferred,
            "grammar" => grammar_preferred,
            "experimental" => {
                if decision == "benchmark" {
                    decision = "experimental-only".to_owned();
                }
                hard_max
            }
            _ => hard_max,
        };

        match candidate.quantized_max_mib {
            None => {
                if decision == "benchmark" {
                    decision = "measure-size".to_owned();
                }
                reasons.push("quantized size is not measured".to_owned());
            }
            Some(size) if size > hard_max => {
                if decision != "hold-license" {
                    decision = "experimental-only".to_owned();
                }
                reasons.push(format!(
                    "estimated quantized size {size:.1} MiB exceeds hard limit {hard_max:.1} MiB"
                ));
            }
            Some(size) if size > preferred => {
                if decision == "benchmark" {
                    decision = "conditional".to_owned();
                }
                reasons.push(format!(
                    "estimated quantized size {size:.1} MiB exceeds preferred limit {preferred:.1} MiB"
                ));
            }
            Some(size) => reasons.push(format!(
                "estimated quantized size {size:.1} MiB is within preferred limit {preferred:.1} MiB"
            )),
        }

        if reasons.is_empty() {
            reasons.push("ready for measured benchmark".to_owned());
        }
        assessments.push(Assessment {
            candidate,
            decision,
            reasons,
        });
    }
    Ok(assessments)
}

fn number(value: Option<f64>) -> String {
    value.map(|v| format!("{v:.1}")).unwrap_or_default()
}

pub fn write_outputs(assessments: &[Assessment], output_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(output_dir)?;
    let mut tsv = String::from(
        "model_id\trole\tarchitecture\traw_mib\tquantized_min_mib\tquantized_max_mib\tlicense\tlicense_status\tdecision\treasons\tsource_url\n",
    );
    for assessment in assessments {
        let model = &assessment.candidate;
        tsv.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            model.model_id,
            model.role,
            model.architecture,
            number(model.raw_mib),
            number(model.quantized_min_mib),
            number(model.quantized_max_mib),
            model.license,
            model.license_status,
            assessment.decision,
            assessment.reasons.join("; "),
            model.source_url
        ));
    }
    fs::write(output_dir.join("model-assessment.tsv"), tsv)?;

    let mut markdown = String::from(
        "# 模型工程筛选\n\n> 这一步只筛选体积、角色和许可证，不代表模型输入法质量。\n\n| 模型 | 职责 | 量化体积估计 | 结论 | 原因 |\n|---|---|---:|---|---|\n",
    );
    for assessment in assessments {
        let model = &assessment.candidate;
        let size = match (model.quantized_min_mib, model.quantized_max_mib) {
            (Some(min), Some(max)) => format!("{min:.1}～{max:.1} MiB"),
            _ => "待测".to_owned(),
        };
        let model_label = if model.source_url.starts_with("https://")
            || model.source_url.starts_with("http://")
        {
            format!("[{}]({})", model.model_id, model.source_url)
        } else {
            format!("`{}`", model.model_id)
        };
        markdown.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            model_label,
            model.role,
            size,
            assessment.decision,
            assessment.reasons.join("；")
        ));
    }
    markdown.push_str(
        "\n真正进入短名单还必须完成冻结输入法数据集质量、Windows CPU 延迟、内存和量化损失评测。\n",
    );
    fs::write(output_dir.join("model-assessment.md"), markdown)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn license_gate_takes_precedence() {
        let mut policy = BTreeMap::new();
        policy.insert("base_model_file_mib_hard".into(), 160.0);
        policy.insert("reranker_file_mib_preferred".into(), 50.0);
        policy.insert("next_word_file_mib_preferred".into(), 100.0);
        policy.insert("grammar_file_mib_preferred".into(), 80.0);
        let model = ModelCandidate {
            model_id: "example".into(),
            role: "rerank".into(),
            architecture: "encoder".into(),
            raw_mib: Some(10.0),
            quantized_min_mib: Some(3.0),
            quantized_max_mib: Some(5.0),
            license: "unknown".into(),
            license_status: "review".into(),
            source_url: "https://example.invalid".into(),
            notes: String::new(),
        };
        let result = assess(vec![model], &policy).unwrap();
        assert_eq!(result[0].decision, "hold-license");
    }
}
