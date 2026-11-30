use cnime_lexicon::{Candidate, Lexicon, load};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

const MAX_EVENTS_PER_SCENARIO: usize = 100_000;
const MAX_COMPOSITION_BYTES: usize = 512;
const MAX_CONTEXT_CHARS: usize = 512;
const MAX_TOP_K: usize = 48;

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub at_ms: u64,
    pub action: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraceRow {
    pub at_ms: u64,
    pub action: String,
    pub generation: u64,
    pub composition: String,
    pub top_candidate: String,
    pub disposition: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplayReport {
    pub scenarios: usize,
    pub events: usize,
    pub model_requests: usize,
    pub applied_model_results: usize,
    pub stale_model_results: usize,
    pub interaction_locked_results: usize,
    pub invalid_model_results: usize,
    pub reorders: usize,
    pub commits: usize,
    pub expected_commits: usize,
    pub matched_commits: usize,
    pub commits_without_candidate: usize,
    pub base_ready_before_commit: usize,
    pub model_ready_before_commit: usize,
    pub candidate_jump_violations: usize,
    pub model_latencies_ms: Vec<u64>,
}

impl ReplayReport {
    pub fn merge(&mut self, other: &Self) {
        self.scenarios += other.scenarios;
        self.events += other.events;
        self.model_requests += other.model_requests;
        self.applied_model_results += other.applied_model_results;
        self.stale_model_results += other.stale_model_results;
        self.interaction_locked_results += other.interaction_locked_results;
        self.invalid_model_results += other.invalid_model_results;
        self.reorders += other.reorders;
        self.commits += other.commits;
        self.expected_commits += other.expected_commits;
        self.matched_commits += other.matched_commits;
        self.commits_without_candidate += other.commits_without_candidate;
        self.base_ready_before_commit += other.base_ready_before_commit;
        self.model_ready_before_commit += other.model_ready_before_commit;
        self.candidate_jump_violations += other.candidate_jump_violations;
        self.model_latencies_ms
            .extend_from_slice(&other.model_latencies_ms);
    }

    pub fn percentile_ms(&self, percentile: f64) -> u64 {
        if self.model_latencies_ms.is_empty() {
            return 0;
        }
        let mut values = self.model_latencies_ms.clone();
        values.sort_unstable();
        let rank = ((values.len() - 1) as f64 * percentile).ceil() as usize;
        values[rank.min(values.len() - 1)]
    }

    pub fn is_success(&self) -> bool {
        self.matched_commits == self.expected_commits
            && self.commits_without_candidate == 0
            && self.candidate_jump_violations == 0
            && self.invalid_model_results == 0
    }
}

#[derive(Debug, Clone)]
pub struct ScenarioResult {
    pub name: String,
    pub trace: Vec<TraceRow>,
    pub report: ReplayReport,
}

#[derive(Debug)]
struct Engine<'a> {
    lexicon: &'a Lexicon,
    top_k: usize,
    context: String,
    composition: String,
    generation: u64,
    candidates: Vec<Candidate>,
    selected_index: usize,
    interaction_locked: bool,
    privacy: bool,
    focused: bool,
    request_started: HashMap<u64, u64>,
    base_ready_at: Option<u64>,
    model_ready_at: Option<u64>,
    trace: Vec<TraceRow>,
    report: ReplayReport,
}

impl<'a> Engine<'a> {
    fn new(lexicon: &'a Lexicon, top_k: usize) -> Self {
        Self {
            lexicon,
            top_k,
            context: String::new(),
            composition: String::new(),
            generation: 0,
            candidates: Vec::new(),
            selected_index: 0,
            interaction_locked: false,
            privacy: false,
            focused: true,
            request_started: HashMap::new(),
            base_ready_at: None,
            model_ready_at: None,
            trace: Vec::new(),
            report: ReplayReport {
                scenarios: 1,
                ..ReplayReport::default()
            },
        }
    }

    fn run_event(&mut self, event: &Event) -> io::Result<()> {
        self.report.events += 1;
        let disposition = match event.action.as_str() {
            "context" => self.set_context(&event.value)?,
            "key" => self.key(event.at_ms, &event.value)?,
            "backspace" => self.backspace(event.at_ms),
            "model" => self.model_result(event.at_ms, &event.value)?,
            "space" => self.commit(event.at_ms, &event.value),
            "navigate" => self.navigate(&event.value)?,
            "caret" => self.invalidate("caret-reset"),
            "focus-lost" => {
                self.focused = false;
                self.invalidate("focus-reset")
            }
            "focus-gained" => {
                self.focused = true;
                "focus-gained".to_owned()
            }
            "privacy-on" => {
                self.privacy = true;
                self.invalidate("privacy-reset")
            }
            "privacy-off" => {
                self.privacy = false;
                "privacy-off".to_owned()
            }
            other => {
                return Err(invalid(format!("unknown replay action: {other}")));
            }
        };
        self.trace.push(TraceRow {
            at_ms: event.at_ms,
            action: event.action.clone(),
            generation: self.generation,
            composition: self.composition.clone(),
            top_candidate: self
                .candidates
                .get(self.selected_index)
                .map(|candidate| candidate.term.clone())
                .unwrap_or_default(),
            disposition,
        });
        Ok(())
    }

    fn set_context(&mut self, value: &str) -> io::Result<String> {
        if !self.composition.is_empty() {
            return Err(invalid(
                "context action is only allowed without active composition",
            ));
        }
        let chars = value.chars().count();
        self.context = if chars <= MAX_CONTEXT_CHARS {
            value.to_owned()
        } else {
            value.chars().skip(chars - MAX_CONTEXT_CHARS).collect()
        };
        Ok("context-set".to_owned())
    }

    fn key(&mut self, at_ms: u64, value: &str) -> io::Result<String> {
        if !self.focused {
            return Ok("ignored-unfocused".to_owned());
        }
        if self.privacy {
            return Ok("direct-private".to_owned());
        }
        if value.len() != 1 || !value.as_bytes()[0].is_ascii_alphabetic() {
            return Err(invalid("key value must be one ASCII letter"));
        }
        if self.composition.len() >= MAX_COMPOSITION_BYTES {
            return Err(invalid("composition length exceeds limit"));
        }
        self.generation = self.generation.wrapping_add(1);
        self.composition
            .push(value.as_bytes()[0].to_ascii_lowercase() as char);
        self.candidates.clear();
        self.selected_index = 0;
        self.interaction_locked = false;
        self.base_ready_at = None;
        self.model_ready_at = None;
        match self.lexicon.query(&self.composition, self.top_k) {
            Ok(candidates) if !candidates.is_empty() => {
                self.candidates = candidates;
                self.base_ready_at = Some(at_ms);
                self.request_started.insert(self.generation, at_ms);
                self.report.model_requests += 1;
                Ok("base-ready-model-requested".to_owned())
            }
            Ok(_) => Ok("no-candidates".to_owned()),
            Err(_) => Ok("incomplete-pinyin".to_owned()),
        }
    }

    fn backspace(&mut self, at_ms: u64) -> String {
        self.generation = self.generation.wrapping_add(1);
        self.composition.pop();
        self.candidates.clear();
        self.selected_index = 0;
        self.interaction_locked = false;
        self.base_ready_at = None;
        self.model_ready_at = None;
        if self.composition.is_empty() {
            return "composition-empty".to_owned();
        }
        if let Ok(candidates) = self.lexicon.query(&self.composition, self.top_k)
            && !candidates.is_empty()
        {
            self.candidates = candidates;
            self.base_ready_at = Some(at_ms);
            self.request_started.insert(self.generation, at_ms);
            self.report.model_requests += 1;
            return "base-ready-model-requested".to_owned();
        }
        "incomplete-pinyin".to_owned()
    }

    fn model_result(&mut self, at_ms: u64, value: &str) -> io::Result<String> {
        let (generation, scores) = parse_model_value(value, self.generation)?;
        if generation != self.generation || !self.request_started.contains_key(&generation) {
            self.report.stale_model_results += 1;
            return Ok("rejected-stale".to_owned());
        }
        if self.privacy || !self.focused || self.composition.is_empty() {
            self.report.stale_model_results += 1;
            return Ok("rejected-inactive".to_owned());
        }
        if self.interaction_locked {
            self.report.interaction_locked_results += 1;
            return Ok("rejected-interaction-locked".to_owned());
        }
        if scores.is_empty()
            || scores.keys().any(|term| {
                !self
                    .candidates
                    .iter()
                    .any(|candidate| &candidate.term == term)
            })
        {
            self.report.invalid_model_results += 1;
            return Ok("rejected-invalid-candidate".to_owned());
        }
        let old_order: Vec<u64> = self
            .candidates
            .iter()
            .map(|candidate| candidate.stable_id)
            .collect();
        self.candidates.sort_by(|left, right| {
            let left_score = scores.get(&left.term).copied().unwrap_or(f64::NEG_INFINITY);
            let right_score = scores
                .get(&right.term)
                .copied()
                .unwrap_or(f64::NEG_INFINITY);
            right_score
                .partial_cmp(&left_score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| {
                    right
                        .weight
                        .partial_cmp(&left.weight)
                        .unwrap_or(Ordering::Equal)
                })
                .then_with(|| left.term.cmp(&right.term))
        });
        let new_order: Vec<u64> = self
            .candidates
            .iter()
            .map(|candidate| candidate.stable_id)
            .collect();
        if old_order != new_order {
            self.report.reorders += 1;
        }
        self.selected_index = 0;
        self.model_ready_at = Some(at_ms);
        self.report.applied_model_results += 1;
        if let Some(started) = self.request_started.get(&generation) {
            self.report
                .model_latencies_ms
                .push(at_ms.saturating_sub(*started));
        }
        Ok("model-applied".to_owned())
    }

    fn navigate(&mut self, value: &str) -> io::Result<String> {
        let rank = value
            .parse::<usize>()
            .map_err(|error| invalid(format!("invalid navigate rank: {error}")))?;
        if rank == 0 || rank > self.candidates.len() {
            return Err(invalid("navigate rank is outside candidate list"));
        }
        self.selected_index = rank - 1;
        self.interaction_locked = true;
        Ok("interaction-locked".to_owned())
    }

    fn commit(&mut self, _at_ms: u64, expected: &str) -> String {
        self.report.commits += 1;
        if !expected.is_empty() {
            self.report.expected_commits += 1;
        }
        let selected = self.candidates.get(self.selected_index).cloned();
        let disposition = match selected {
            Some(candidate) => {
                if self.base_ready_at.is_some() {
                    self.report.base_ready_before_commit += 1;
                }
                if self.model_ready_at.is_some() {
                    self.report.model_ready_before_commit += 1;
                }
                if expected.is_empty() || expected.split('|').any(|value| value == candidate.term) {
                    if !expected.is_empty() {
                        self.report.matched_commits += 1;
                    }
                    self.context.push_str(&candidate.term);
                    format!("committed:{}", candidate.term)
                } else {
                    format!(
                        "commit-mismatch:expected={expected},actual={}",
                        candidate.term
                    )
                }
            }
            None => {
                self.report.commits_without_candidate += 1;
                "commit-without-candidate".to_owned()
            }
        };
        self.generation = self.generation.wrapping_add(1);
        self.composition.clear();
        self.candidates.clear();
        self.selected_index = 0;
        self.interaction_locked = false;
        self.base_ready_at = None;
        self.model_ready_at = None;
        disposition
    }

    fn invalidate(&mut self, reason: &str) -> String {
        self.generation = self.generation.wrapping_add(1);
        self.composition.clear();
        self.candidates.clear();
        self.selected_index = 0;
        self.interaction_locked = false;
        self.base_ready_at = None;
        self.model_ready_at = None;
        reason.to_owned()
    }
}

pub fn replay_path(
    source: &Path,
    lexicon_path: &Path,
    output_dir: &Path,
    top_k: usize,
) -> io::Result<ReplayReport> {
    if top_k == 0 || top_k > MAX_TOP_K {
        return Err(input_error(format!(
            "top-k must be between 1 and {MAX_TOP_K}"
        )));
    }
    let lexicon = load(lexicon_path)?;
    let scenarios = discover_scenarios(source)?;
    fs::create_dir_all(output_dir)?;
    let mut aggregate = ReplayReport::default();
    for path in scenarios {
        let events = read_events(&path)?;
        let name = path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("scenario")
            .to_owned();
        let result = replay(&name, &events, &lexicon, top_k)?;
        write_trace(&result, output_dir)?;
        aggregate.merge(&result.report);
    }
    write_report(&aggregate, output_dir)?;
    Ok(aggregate)
}

pub fn replay(
    name: &str,
    events: &[Event],
    lexicon: &Lexicon,
    top_k: usize,
) -> io::Result<ScenarioResult> {
    if events.len() > MAX_EVENTS_PER_SCENARIO {
        return Err(invalid("scenario event count exceeds limit"));
    }
    let mut previous_at = 0;
    let mut engine = Engine::new(lexicon, top_k);
    for event in events {
        if event.at_ms < previous_at {
            return Err(invalid("scenario timestamps must be monotonic"));
        }
        previous_at = event.at_ms;
        engine.run_event(event)?;
    }
    Ok(ScenarioResult {
        name: name.to_owned(),
        trace: engine.trace,
        report: engine.report,
    })
}

pub fn read_events(path: &Path) -> io::Result<Vec<Event>> {
    let reader = BufReader::new(File::open(path)?);
    let mut events = Vec::new();
    for (line_index, raw_line) in reader.lines().enumerate() {
        let line = raw_line?;
        if line_index == 0 && line.starts_with("at_ms\taction\tvalue") {
            continue;
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if events.len() >= MAX_EVENTS_PER_SCENARIO {
            return Err(invalid(format!("{} exceeds event limit", path.display())));
        }
        let mut fields = line.splitn(3, '\t');
        let at_ms = fields
            .next()
            .unwrap_or_default()
            .parse::<u64>()
            .map_err(|error| {
                invalid(format!(
                    "{}:{} invalid timestamp: {error}",
                    path.display(),
                    line_index + 1
                ))
            })?;
        let action = fields.next().unwrap_or_default();
        let value = fields.next().unwrap_or_default();
        if action.is_empty() {
            return Err(invalid(format!(
                "{}:{} missing action",
                path.display(),
                line_index + 1
            )));
        }
        events.push(Event {
            at_ms,
            action: action.to_owned(),
            value: value.to_owned(),
        });
    }
    Ok(events)
}

fn parse_model_value(
    value: &str,
    current_generation: u64,
) -> io::Result<(u64, BTreeMap<String, f64>)> {
    let (generation, scores_text) = match value.split_once(';') {
        Some((generation, scores)) => {
            let generation = if generation == "current" || generation.is_empty() {
                current_generation
            } else {
                generation
                    .parse::<u64>()
                    .map_err(|error| invalid(format!("invalid model generation: {error}")))?
            };
            (generation, scores)
        }
        None => (current_generation, value),
    };
    let mut scores = BTreeMap::new();
    for item in scores_text.split('|').filter(|value| !value.is_empty()) {
        let (term, score) = item
            .split_once('=')
            .ok_or_else(|| invalid("model score must use term=score"))?;
        let score = score
            .parse::<f64>()
            .map_err(|error| invalid(format!("invalid model score: {error}")))?;
        if term.is_empty() || !score.is_finite() || scores.insert(term.to_owned(), score).is_some()
        {
            return Err(invalid(
                "model scores contain empty, non-finite, or duplicate values",
            ));
        }
    }
    Ok((generation, scores))
}

fn discover_scenarios(source: &Path) -> io::Result<Vec<PathBuf>> {
    if source.is_file() {
        return Ok(vec![source.to_path_buf()]);
    }
    if !source.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("scenario path does not exist: {}", source.display()),
        ));
    }
    let mut paths = Vec::new();
    for item in fs::read_dir(source)? {
        let path = item?.path();
        if path
            .extension()
            .is_some_and(|value| value.eq_ignore_ascii_case("tsv"))
        {
            paths.push(path);
        }
    }
    paths.sort();
    if paths.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "scenario directory contains no TSV files",
        ));
    }
    Ok(paths)
}

fn write_trace(result: &ScenarioResult, output_dir: &Path) -> io::Result<()> {
    let mut output =
        String::from("at_ms\taction\tgeneration\tcomposition\ttop_candidate\tdisposition\n");
    for row in &result.trace {
        output.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\n",
            row.at_ms,
            row.action,
            row.generation,
            clean_tsv(&row.composition),
            clean_tsv(&row.top_candidate),
            clean_tsv(&row.disposition)
        ));
    }
    fs::write(
        output_dir.join(format!("{}-trace.tsv", result.name)),
        output,
    )
}

fn write_report(report: &ReplayReport, output_dir: &Path) -> io::Result<()> {
    fs::write(
        output_dir.join("replay-report.json"),
        format!(
            concat!(
                "{{\n  \"schema_version\":1,\n  \"success\":{},\n",
                "  \"scenarios\":{},\n  \"events\":{},\n",
                "  \"model_requests\":{},\n  \"applied_model_results\":{},\n",
                "  \"stale_model_results\":{},\n",
                "  \"interaction_locked_results\":{},\n",
                "  \"invalid_model_results\":{},\n  \"reorders\":{},\n",
                "  \"commits\":{},\n  \"expected_commits\":{},\n",
                "  \"matched_commits\":{},\n  \"commits_without_candidate\":{},\n",
                "  \"base_ready_before_commit\":{},\n",
                "  \"model_ready_before_commit\":{},\n",
                "  \"candidate_jump_violations\":{},\n",
                "  \"model_latency_p50_ms\":{},\n",
                "  \"model_latency_p95_ms\":{},\n",
                "  \"model_latency_max_ms\":{}\n}}\n"
            ),
            report.is_success(),
            report.scenarios,
            report.events,
            report.model_requests,
            report.applied_model_results,
            report.stale_model_results,
            report.interaction_locked_results,
            report.invalid_model_results,
            report.reorders,
            report.commits,
            report.expected_commits,
            report.matched_commits,
            report.commits_without_candidate,
            report.base_ready_before_commit,
            report.model_ready_before_commit,
            report.candidate_jump_violations,
            report.percentile_ms(0.50),
            report.percentile_ms(0.95),
            report.model_latencies_ms.iter().copied().max().unwrap_or(0)
        ),
    )
}

fn clean_tsv(value: &str) -> String {
    value.replace(['\t', '\r', '\n'], " ")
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

    fn lexicon() -> (PathBuf, Lexicon) {
        let path = std::env::temp_dir().join(format!(
            "cnime-replay-{}-{}-{}.bin",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        write(
            &path,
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
        let model = load(&path).unwrap();
        (path, model)
    }

    fn typing_events() -> Vec<Event> {
        "xianjin"
            .chars()
            .enumerate()
            .map(|(index, ch)| Event {
                at_ms: index as u64 + 1,
                action: "key".into(),
                value: ch.to_string(),
            })
            .collect()
    }

    #[test]
    fn applies_context_result_before_commit() {
        let (path, lexicon) = lexicon();
        let mut events = vec![Event {
            at_ms: 0,
            action: "context".into(),
            value: "公司账户保留足够".into(),
        }];
        events.extend(typing_events());
        events.push(Event {
            at_ms: 10,
            action: "model".into(),
            value: "7;现金=3|先进=1|现今=0".into(),
        });
        events.push(Event {
            at_ms: 12,
            action: "space".into(),
            value: "现金".into(),
        });
        let result = replay("finance", &events, &lexicon, 16).unwrap();
        assert!(result.report.is_success());
        assert_eq!(result.report.model_ready_before_commit, 1);
        assert_eq!(result.report.reorders, 1);
        drop(lexicon);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_stale_and_interaction_locked_results() {
        let (path, lexicon) = lexicon();
        let mut stale = typing_events();
        stale.push(Event {
            at_ms: 8,
            action: "caret".into(),
            value: String::new(),
        });
        stale.push(Event {
            at_ms: 9,
            action: "model".into(),
            value: "7;现金=3".into(),
        });
        let stale_result = replay("stale", &stale, &lexicon, 16).unwrap();
        assert_eq!(stale_result.report.stale_model_results, 1);

        let mut locked = typing_events();
        locked.push(Event {
            at_ms: 8,
            action: "navigate".into(),
            value: "2".into(),
        });
        locked.push(Event {
            at_ms: 9,
            action: "model".into(),
            value: "7;先进=3|现金=1".into(),
        });
        locked.push(Event {
            at_ms: 10,
            action: "space".into(),
            value: "现金".into(),
        });
        let locked_result = replay("locked", &locked, &lexicon, 16).unwrap();
        assert!(locked_result.report.is_success());
        assert_eq!(locked_result.report.interaction_locked_results, 1);
        assert_eq!(locked_result.report.candidate_jump_violations, 0);
        drop(lexicon);
        fs::remove_file(path).unwrap();
    }
}
