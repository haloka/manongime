use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::Path;

const MAGIC: &[u8; 8] = b"CNIMEPS1";
const VERSION: u32 = 1;
const MAX_SCENARIO_EVENTS: usize = 1_000_000;
const MAX_CONTEXT_CHARS: usize = 512;
const MAX_CANDIDATES: usize = 128;
const MAX_STATE_ENTRIES: usize = 1_000_000;
const MAX_UNDO_STEPS: usize = 128;

#[derive(Debug, Clone)]
pub struct Config {
    pub learning_rate: f32,
    pub half_life_steps: f32,
    pub max_abs_weight: f32,
    pub max_entries: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            learning_rate: 0.35,
            half_life_steps: 100.0,
            max_abs_weight: 2.0,
            max_entries: 10_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub term: String,
    pub base_score: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RankedCandidate {
    pub term: String,
    pub base_score: f32,
    pub personal_score: f32,
    pub total_score: f32,
}

#[derive(Debug, Clone, PartialEq)]
struct StateEntry {
    weight: f32,
    last_step: u64,
    updates: u32,
}

#[derive(Debug, Clone)]
pub struct Personalizer {
    config: Config,
    entries: HashMap<u64, StateEntry>,
    undo: Vec<CorrectionDelta>,
}

#[derive(Debug, Clone)]
struct CorrectionDelta {
    previous: Vec<(u64, Option<StateEntry>)>,
}

impl Personalizer {
    pub fn new(config: Config) -> io::Result<Self> {
        validate_config(&config)?;
        Ok(Self {
            config,
            entries: HashMap::new(),
            undo: Vec::new(),
        })
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    pub fn max_abs_effective_weight(&self, step: u64) -> f32 {
        self.entries
            .values()
            .map(|entry| effective_weight(entry, step, self.config.half_life_steps).abs())
            .fold(0.0, f32::max)
    }

    pub fn rank(
        &self,
        step: u64,
        context: &str,
        pinyin: &str,
        candidates: &[Candidate],
        private: bool,
    ) -> io::Result<Vec<RankedCandidate>> {
        validate_request(context, pinyin, candidates)?;
        let mut ranked = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            let personal_score = if private {
                0.0
            } else {
                feature_keys(context, pinyin, &candidate.term)
                    .into_iter()
                    .filter_map(|key| self.entries.get(&key))
                    .map(|entry| effective_weight(entry, step, self.config.half_life_steps))
                    .sum()
            };
            ranked.push(RankedCandidate {
                term: candidate.term.clone(),
                base_score: candidate.base_score,
                personal_score,
                total_score: candidate.base_score + personal_score,
            });
        }
        ranked.sort_by(|left, right| {
            right
                .total_score
                .partial_cmp(&left.total_score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| {
                    right
                        .base_score
                        .partial_cmp(&left.base_score)
                        .unwrap_or(Ordering::Equal)
                })
                .then_with(|| left.term.cmp(&right.term))
        });
        Ok(ranked)
    }

    pub fn select(
        &mut self,
        step: u64,
        context: &str,
        pinyin: &str,
        candidates: &[Candidate],
        selected: &str,
        private: bool,
    ) -> io::Result<UpdateOutcome> {
        let ranked = self.rank(step, context, pinyin, candidates, private)?;
        if !candidates
            .iter()
            .any(|candidate| candidate.term == selected)
        {
            return Err(invalid("selected term is absent from candidates"));
        }
        if private {
            return Ok(UpdateOutcome::SuppressedPrivate);
        }
        if context.is_empty() {
            return Ok(UpdateOutcome::SuppressedNoContext);
        }
        let previous_top = &ranked[0].term;
        if previous_top == selected {
            return Ok(UpdateOutcome::NoCorrection);
        }
        let positive = feature_keys(context, pinyin, selected);
        let negative = feature_keys(context, pinyin, previous_top);
        let mut previous = HashMap::<u64, Option<StateEntry>>::new();
        for key in positive.iter().chain(&negative) {
            previous
                .entry(*key)
                .or_insert_with(|| self.entries.get(key).cloned());
        }
        for key in positive {
            self.update_key(key, step, self.config.learning_rate);
        }
        for key in negative {
            self.update_key(key, step, -self.config.learning_rate);
        }
        for (key, entry) in self.prune_to_limit() {
            previous.entry(key).or_insert(Some(entry));
        }
        let mut previous = previous.into_iter().collect::<Vec<_>>();
        previous.sort_by_key(|(key, _)| *key);
        self.undo.push(CorrectionDelta { previous });
        if self.undo.len() > MAX_UNDO_STEPS {
            self.undo.remove(0);
        }
        Ok(UpdateOutcome::CorrectionApplied)
    }

    /// Reverts the most recent correction update in this process.
    ///
    /// Undo history is intentionally not persisted: a snapshot contains only the current
    /// numeric state, never raw text or an interaction log.
    pub fn undo_last_correction(&mut self) -> bool {
        let Some(delta) = self.undo.pop() else {
            return false;
        };
        for (key, previous) in delta.previous {
            if let Some(entry) = previous {
                self.entries.insert(key, entry);
            } else {
                self.entries.remove(&key);
            }
        }
        true
    }

    /// Erases all learned state and in-memory undo history.
    pub fn clear_learning(&mut self) -> usize {
        let removed = self.entries.len();
        self.entries.clear();
        self.undo.clear();
        removed
    }

    fn update_key(&mut self, key: u64, step: u64, delta: f32) {
        let entry = self.entries.entry(key).or_insert(StateEntry {
            weight: 0.0,
            last_step: step,
            updates: 0,
        });
        entry.weight = effective_weight(entry, step, self.config.half_life_steps);
        entry.weight =
            (entry.weight + delta).clamp(-self.config.max_abs_weight, self.config.max_abs_weight);
        entry.last_step = step;
        entry.updates = entry.updates.saturating_add(1);
    }

    fn prune_to_limit(&mut self) -> Vec<(u64, StateEntry)> {
        let mut removed = Vec::new();
        while self.entries.len() > self.config.max_entries {
            let Some(key) = self
                .entries
                .iter()
                .min_by(|(left_key, left), (right_key, right)| {
                    left.last_step
                        .cmp(&right.last_step)
                        .then_with(|| {
                            left.weight
                                .abs()
                                .partial_cmp(&right.weight.abs())
                                .unwrap_or(Ordering::Equal)
                        })
                        .then_with(|| left_key.cmp(right_key))
                })
                .map(|(key, _)| *key)
            else {
                break;
            };
            if let Some(entry) = self.entries.remove(&key) {
                removed.push((key, entry));
            }
        }
        removed
    }

    pub fn write_snapshot(&self, path: &Path) -> io::Result<()> {
        let mut entries: Vec<(u64, &StateEntry)> = self
            .entries
            .iter()
            .map(|(key, value)| (*key, value))
            .collect();
        entries.sort_by_key(|(key, _)| *key);
        let mut payload = Vec::with_capacity(24 + entries.len() * 24);
        payload.extend_from_slice(&self.config.learning_rate.to_le_bytes());
        payload.extend_from_slice(&self.config.half_life_steps.to_le_bytes());
        payload.extend_from_slice(&self.config.max_abs_weight.to_le_bytes());
        payload.extend_from_slice(&(self.config.max_entries as u64).to_le_bytes());
        payload.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (key, entry) in entries {
            payload.extend_from_slice(&key.to_le_bytes());
            payload.extend_from_slice(&entry.weight.to_le_bytes());
            payload.extend_from_slice(&entry.last_step.to_le_bytes());
            payload.extend_from_slice(&entry.updates.to_le_bytes());
        }
        let mut output = Vec::with_capacity(16 + payload.len());
        output.extend_from_slice(MAGIC);
        output.extend_from_slice(&VERSION.to_le_bytes());
        output.extend_from_slice(&crc32(&payload).to_le_bytes());
        output.extend_from_slice(&payload);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, output)
    }

    pub fn read_snapshot(path: &Path) -> io::Result<Self> {
        let data = fs::read(path)?;
        if data.len() < 40 || &data[..8] != MAGIC {
            return Err(invalid("invalid personalization snapshot header"));
        }
        let version = u32::from_le_bytes(data[8..12].try_into().unwrap());
        if version != VERSION {
            return Err(invalid(format!(
                "unsupported personalization snapshot version {version}"
            )));
        }
        let expected_crc = u32::from_le_bytes(data[12..16].try_into().unwrap());
        let payload = &data[16..];
        if crc32(payload) != expected_crc {
            return Err(invalid("personalization snapshot checksum mismatch"));
        }
        let learning_rate = f32::from_le_bytes(payload[..4].try_into().unwrap());
        let half_life_steps = f32::from_le_bytes(payload[4..8].try_into().unwrap());
        let max_abs_weight = f32::from_le_bytes(payload[8..12].try_into().unwrap());
        let max_entries = u64::from_le_bytes(payload[12..20].try_into().unwrap()) as usize;
        let count = u32::from_le_bytes(payload[20..24].try_into().unwrap()) as usize;
        if count > MAX_STATE_ENTRIES || payload.len() != 24 + count * 24 {
            return Err(invalid("personalization snapshot length/count mismatch"));
        }
        let config = Config {
            learning_rate,
            half_life_steps,
            max_abs_weight,
            max_entries,
        };
        validate_config(&config)?;
        let mut entries = HashMap::with_capacity(count);
        let mut offset = 24;
        for _ in 0..count {
            let key = u64::from_le_bytes(payload[offset..offset + 8].try_into().unwrap());
            let weight = f32::from_le_bytes(payload[offset + 8..offset + 12].try_into().unwrap());
            let last_step =
                u64::from_le_bytes(payload[offset + 12..offset + 20].try_into().unwrap());
            let updates = u32::from_le_bytes(payload[offset + 20..offset + 24].try_into().unwrap());
            offset += 24;
            if !weight.is_finite()
                || weight.abs() > config.max_abs_weight
                || entries
                    .insert(
                        key,
                        StateEntry {
                            weight,
                            last_step,
                            updates,
                        },
                    )
                    .is_some()
            {
                return Err(invalid("personalization snapshot contains invalid entries"));
            }
        }
        Ok(Self {
            config,
            entries,
            undo: Vec::new(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOutcome {
    CorrectionApplied,
    NoCorrection,
    SuppressedPrivate,
    SuppressedNoContext,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SimulationReport {
    pub events: usize,
    pub expectations: usize,
    pub matched_expectations: usize,
    pub corrections: usize,
    pub no_corrections: usize,
    pub suppressed_private: usize,
    pub suppressed_no_context: usize,
    pub undos: usize,
    pub clears: usize,
    pub final_entries: usize,
    pub max_abs_effective_weight: f32,
}

impl SimulationReport {
    pub fn success(&self) -> bool {
        self.expectations > 0 && self.matched_expectations == self.expectations
    }
}

#[derive(Debug, Clone, PartialEq)]
struct ScenarioEvent {
    step: u64,
    action: String,
    context: String,
    pinyin: String,
    candidates: Vec<Candidate>,
    selected: String,
    expected: String,
}

pub fn run_scenario(
    scenario: &Path,
    output_dir: &Path,
    snapshot: &Path,
    config: Config,
) -> io::Result<SimulationReport> {
    let events = read_scenario(scenario)?;
    let mut personalizer = Personalizer::new(config)?;
    let mut report = SimulationReport::default();
    let mut trace = String::from(
        "step\taction\tcontext\tpinyin\tbase_top\tpersonal_top\tselected\texpected\tdisposition\tentries\n",
    );
    let mut last_step = 0;
    for event in events {
        if event.step < last_step {
            return Err(invalid("scenario steps must be monotonic"));
        }
        last_step = event.step;
        report.events += 1;
        let private = event.action.starts_with("private-");
        let ranked = personalizer.rank(
            event.step,
            &event.context,
            &event.pinyin,
            &event.candidates,
            private,
        )?;
        let base_top = event
            .candidates
            .iter()
            .max_by(|left, right| {
                left.base_score
                    .partial_cmp(&right.base_score)
                    .unwrap_or(Ordering::Equal)
            })
            .map(|candidate| candidate.term.clone())
            .unwrap_or_default();
        let personal_top = ranked[0].term.clone();
        let disposition = match event.action.as_str() {
            "expect" | "private-expect" => {
                report.expectations += 1;
                let matched = event.expected.split('|').any(|value| value == personal_top);
                if matched {
                    report.matched_expectations += 1;
                    "expectation-matched".to_owned()
                } else {
                    format!(
                        "expectation-mismatch:expected={},actual={personal_top}",
                        event.expected
                    )
                }
            }
            "select" | "private-select" => match personalizer.select(
                event.step,
                &event.context,
                &event.pinyin,
                &event.candidates,
                &event.selected,
                private,
            )? {
                UpdateOutcome::CorrectionApplied => {
                    report.corrections += 1;
                    "correction-applied".to_owned()
                }
                UpdateOutcome::NoCorrection => {
                    report.no_corrections += 1;
                    "no-correction".to_owned()
                }
                UpdateOutcome::SuppressedPrivate => {
                    report.suppressed_private += 1;
                    "suppressed-private".to_owned()
                }
                UpdateOutcome::SuppressedNoContext => {
                    report.suppressed_no_context += 1;
                    "suppressed-no-context".to_owned()
                }
            },
            "undo" => {
                if personalizer.undo_last_correction() {
                    report.undos += 1;
                    "correction-undone".to_owned()
                } else {
                    "nothing-to-undo".to_owned()
                }
            }
            "clear" => {
                let removed = personalizer.clear_learning();
                report.clears += 1;
                format!("learning-cleared:{removed}")
            }
            other => return Err(invalid(format!("unknown scenario action: {other}"))),
        };
        trace.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            event.step,
            event.action,
            clean_tsv(&event.context),
            clean_tsv(&event.pinyin),
            clean_tsv(&base_top),
            clean_tsv(&personal_top),
            clean_tsv(&event.selected),
            clean_tsv(&event.expected),
            clean_tsv(&disposition),
            personalizer.entry_count()
        ));
    }
    report.final_entries = personalizer.entry_count();
    report.max_abs_effective_weight = personalizer.max_abs_effective_weight(last_step);
    fs::create_dir_all(output_dir)?;
    fs::write(output_dir.join("personalization-trace.tsv"), trace)?;
    fs::write(
        output_dir.join("personalization-report.json"),
        format!(
            concat!(
                "{{\n  \"schema_version\":1,\n  \"success\":{},\n",
                "  \"events\":{},\n  \"expectations\":{},\n",
                "  \"matched_expectations\":{},\n  \"corrections\":{},\n",
                "  \"no_corrections\":{},\n  \"suppressed_private\":{},\n",
                "  \"suppressed_no_context\":{},\n  \"undos\":{},\n  \"clears\":{},\n",
                "  \"final_entries\":{},\n",
                "  \"max_abs_effective_weight\":{:.8},\n",
                "  \"snapshot_contains_raw_text\":false\n}}\n"
            ),
            report.success(),
            report.events,
            report.expectations,
            report.matched_expectations,
            report.corrections,
            report.no_corrections,
            report.suppressed_private,
            report.suppressed_no_context,
            report.undos,
            report.clears,
            report.final_entries,
            report.max_abs_effective_weight
        ),
    )?;
    personalizer.write_snapshot(snapshot)?;
    Ok(report)
}

fn read_scenario(path: &Path) -> io::Result<Vec<ScenarioEvent>> {
    let reader = BufReader::new(File::open(path)?);
    let mut events = Vec::new();
    for (line_index, raw_line) in reader.lines().enumerate() {
        let line = raw_line?;
        if line_index == 0 && line.starts_with("step\taction\t") {
            continue;
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if events.len() >= MAX_SCENARIO_EVENTS {
            return Err(invalid("scenario exceeds event limit"));
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 7 {
            return Err(invalid(format!(
                "{}:{} expected 7 TSV columns",
                path.display(),
                line_index + 1
            )));
        }
        let step = fields[0].parse::<u64>().map_err(|error| {
            invalid(format!(
                "{}:{} invalid step: {error}",
                path.display(),
                line_index + 1
            ))
        })?;
        let candidates = parse_candidates(fields[4])
            .map_err(|error| invalid(format!("{}:{} {error}", path.display(), line_index + 1)))?;
        events.push(ScenarioEvent {
            step,
            action: fields[1].to_owned(),
            context: fields[2].to_owned(),
            pinyin: fields[3].to_owned(),
            candidates,
            selected: fields[5].to_owned(),
            expected: fields[6].to_owned(),
        });
    }
    if events.is_empty() {
        return Err(invalid("scenario contains no events"));
    }
    Ok(events)
}

fn parse_candidates(value: &str) -> io::Result<Vec<Candidate>> {
    let mut candidates = Vec::new();
    for item in value.split('|').filter(|item| !item.is_empty()) {
        let (term, raw_score) = item
            .split_once('=')
            .ok_or_else(|| invalid("candidate must use term=base_score"))?;
        let score = raw_score
            .parse::<f32>()
            .map_err(|error| invalid(format!("invalid candidate score: {error}")))?;
        if term.is_empty() || !score.is_finite() {
            return Err(invalid("candidate term/score is invalid"));
        }
        candidates.push(Candidate {
            term: term.to_owned(),
            base_score: score,
        });
    }
    if candidates.len() < 2 || candidates.len() > MAX_CANDIDATES {
        return Err(invalid(format!(
            "candidate count must be between 2 and {MAX_CANDIDATES}"
        )));
    }
    Ok(candidates)
}

fn feature_keys(context: &str, pinyin: &str, candidate: &str) -> Vec<u64> {
    let chars: Vec<char> = context.chars().collect();
    let candidate_id = stable_candidate_id(candidate, pinyin);
    [1_usize, 2, 3, 4, 6, 8]
        .into_iter()
        .filter(|length| chars.len() >= *length)
        .map(|length| {
            let suffix: String = chars[chars.len() - length..].iter().collect();
            let mut value = Vec::new();
            value.extend_from_slice(pinyin.as_bytes());
            value.push(0x1f);
            value.extend_from_slice(suffix.as_bytes());
            value.push(0x1f);
            value.extend_from_slice(&candidate_id.to_le_bytes());
            fnv1a(&value)
        })
        .collect()
}

fn stable_candidate_id(term: &str, pinyin: &str) -> u64 {
    let mut value = Vec::new();
    value.extend_from_slice(term.as_bytes());
    value.push(0x1f);
    value.extend_from_slice(pinyin.as_bytes());
    fnv1a(&value)
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn effective_weight(entry: &StateEntry, step: u64, half_life_steps: f32) -> f32 {
    let elapsed = step.saturating_sub(entry.last_step) as f32;
    entry.weight * 2.0_f32.powf(-elapsed / half_life_steps)
}

fn validate_request(context: &str, pinyin: &str, candidates: &[Candidate]) -> io::Result<()> {
    if context.chars().count() > MAX_CONTEXT_CHARS {
        return Err(invalid(format!(
            "context exceeds {MAX_CONTEXT_CHARS} character limit"
        )));
    }
    if pinyin.is_empty()
        || !pinyin.split_whitespace().all(|syllable| {
            syllable
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch == 'v')
        })
    {
        return Err(invalid("pinyin is empty or invalid"));
    }
    if candidates.len() < 2 || candidates.len() > MAX_CANDIDATES {
        return Err(invalid("candidate count is outside supported range"));
    }
    if candidates
        .iter()
        .any(|candidate| candidate.term.is_empty() || !candidate.base_score.is_finite())
    {
        return Err(invalid("candidate contains invalid values"));
    }
    Ok(())
}

fn validate_config(config: &Config) -> io::Result<()> {
    if !config.learning_rate.is_finite()
        || config.learning_rate <= 0.0
        || !config.half_life_steps.is_finite()
        || config.half_life_steps <= 0.0
        || !config.max_abs_weight.is_finite()
        || config.max_abs_weight <= 0.0
        || config.max_entries == 0
        || config.max_entries > MAX_STATE_ENTRIES
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid personalization configuration",
        ));
    }
    Ok(())
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0_u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn clean_tsv(value: &str) -> String {
    value.replace(['\t', '\r', '\n'], " ")
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn candidates() -> Vec<Candidate> {
        vec![
            Candidate {
                term: "先进".into(),
                base_score: 3.0,
            },
            Candidate {
                term: "现金".into(),
                base_score: 2.0,
            },
            Candidate {
                term: "现今".into(),
                base_score: 1.0,
            },
        ]
    }

    fn temporary_file() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "cnime-personalize-{}-{}-{}.bin",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn correction_is_context_local_and_decays() {
        let mut model = Personalizer::new(Config::default()).unwrap();
        assert_eq!(
            model
                .select(1, "付款只接受", "xian jin", &candidates(), "现金", false)
                .unwrap(),
            UpdateOutcome::CorrectionApplied
        );
        assert_eq!(
            model
                .rank(2, "付款只接受", "xian jin", &candidates(), false)
                .unwrap()[0]
                .term,
            "现金"
        );
        assert_eq!(
            model
                .rank(2, "这个系统使用", "xian jin", &candidates(), false)
                .unwrap()[0]
                .term,
            "先进"
        );
        assert_eq!(
            model
                .rank(1001, "付款只接受", "xian jin", &candidates(), false)
                .unwrap()[0]
                .term,
            "先进"
        );
    }

    #[test]
    fn privacy_and_empty_context_never_write() {
        let mut model = Personalizer::new(Config::default()).unwrap();
        assert_eq!(
            model
                .select(1, "秘密支付", "xian jin", &candidates(), "现金", true)
                .unwrap(),
            UpdateOutcome::SuppressedPrivate
        );
        assert_eq!(
            model
                .select(2, "", "xian jin", &candidates(), "现金", false)
                .unwrap(),
            UpdateOutcome::SuppressedNoContext
        );
        assert_eq!(model.entry_count(), 0);
    }

    #[test]
    fn correction_can_be_undone_and_all_learning_can_be_cleared() {
        let mut model = Personalizer::new(Config::default()).unwrap();
        model
            .select(1, "付款只接受", "xian jin", &candidates(), "现金", false)
            .unwrap();
        assert!(model.entry_count() > 0);
        assert!(model.undo_last_correction());
        assert_eq!(model.entry_count(), 0);
        assert!(!model.undo_last_correction());
        assert_eq!(
            model
                .rank(2, "付款只接受", "xian jin", &candidates(), false)
                .unwrap()[0]
                .term,
            "先进"
        );

        model
            .select(3, "付款只接受", "xian jin", &candidates(), "现金", false)
            .unwrap();
        assert!(model.clear_learning() > 0);
        assert_eq!(model.entry_count(), 0);
        assert!(!model.undo_last_correction());
    }

    #[test]
    fn snapshot_round_trips_numeric_state_and_rejects_corruption() {
        let mut model = Personalizer::new(Config::default()).unwrap();
        model
            .select(1, "付款只接受", "xian jin", &candidates(), "现金", false)
            .unwrap();
        let path = temporary_file();
        model.write_snapshot(&path).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("付款"));
        let loaded = Personalizer::read_snapshot(&path).unwrap();
        assert_eq!(loaded.entry_count(), model.entry_count());

        let mut damaged = bytes;
        let last = damaged.len() - 1;
        damaged[last] ^= 1;
        fs::write(&path, damaged).unwrap();
        assert!(Personalizer::read_snapshot(&path).is_err());
        fs::remove_file(path).unwrap();
    }
}
