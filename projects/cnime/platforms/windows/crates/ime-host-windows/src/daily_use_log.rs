use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;
use std::path::PathBuf;
use std::slice;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};

use ime_context::ContextFeaturesV2;
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::PCWSTR;

const FILE_MAGIC: &[u8; 8] = b"CNIMEOB1";
const DPAPI_ENTROPY: &[u8] = b"CNIME|daily-use-observation|v1";
const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
const MAX_RECORD_BYTES: usize = 1024 * 1024;
const WRITE_QUEUE_CAPACITY: usize = 512;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct DailyUseCandidatePath {
    pub stable_id: u64,
    pub text: String,
    pub normalized_pinyin: String,
    pub word_boundary_after: Vec<bool>,
    pub base_score: f32,
    pub generation_rank: usize,
    pub decoder_rank: usize,
    pub product_rank: usize,
    pub consumed_input_bytes: usize,
    pub lexical_covered_syllables: usize,
    pub total_syllables: usize,
    pub term_count: usize,
    pub correction_kind: String,
    pub correction_cost: u16,
    pub correction_count: u8,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct DailyUseObservation {
    #[serde(default)]
    pub primary_auto_rerank_paused: bool,
    #[serde(default)]
    pub reranked_top1: String,
    pub schema: String,
    pub recorded_unix_ms: u64,
    pub engine_generation: String,
    pub raw_pinyin: String,
    pub input_bytes: usize,
    pub left_context_chars: usize,
    #[serde(default)]
    pub document_context: String,
    #[serde(default)]
    pub context_source: String,
    #[serde(default)]
    pub context_snapshot_chars: usize,
    #[serde(default)]
    pub context_immediate_chars: usize,
    #[serde(default)]
    pub context_recent_clause_chars: usize,
    #[serde(default)]
    pub context_model_suffix_chars: usize,
    #[serde(default)]
    pub context_character_backoff_chars: usize,
    #[serde(default)]
    pub context_topic_feature_count: usize,
    #[serde(default)]
    pub context_content_epoch_current: bool,
    #[serde(default)]
    pub context_feature_schema: String,
    #[serde(default)]
    pub context_normalized_clause_chars: usize,
    #[serde(default)]
    pub context_unit_count: usize,
    #[serde(default)]
    pub context_semantic_token_count: usize,
    #[serde(default)]
    pub context_ascii_runs: usize,
    #[serde(default)]
    pub context_numeric_runs: usize,
    #[serde(default)]
    pub context_sentence_boundary_found: bool,
    #[serde(default)]
    pub contextual_full_candidate_count: usize,
    #[serde(default)]
    pub source_group_hash: u64,
    #[serde(default)]
    pub decode_elapsed_us: u64,
    #[serde(default)]
    pub structured_shadow_submitted: bool,
    #[serde(default)]
    pub structured_shadow_available: bool,
    #[serde(default)]
    pub structured_shadow_top1_stable_id: u64,
    #[serde(default)]
    pub structured_shadow_selected_rank: usize,
    #[serde(default)]
    pub structured_shadow_inference_us: u64,
    #[serde(default)]
    pub head_boundary_shadow_available: bool,
    #[serde(default)]
    pub head_boundary_shadow_top1_stable_id: u64,
    #[serde(default)]
    pub head_boundary_shadow_selected_rank: usize,
    #[serde(default)]
    pub head_boundary_promoted: bool,
    pub resolution: String,
    pub correction: String,
    pub candidate_count: usize,
    pub selected_stable_id: u64,
    pub selected_text: String,
    pub selected_consumed_input_bytes: usize,
    #[serde(default)]
    pub composition_end_observed: bool,
    #[serde(default)]
    pub complete_candidate_count: usize,
    #[serde(default)]
    pub selected_complete_rank: usize,
    pub selected_before_nextword_rank: usize,
    pub selected_before_personalization_rank: usize,
    pub selected_shown_rank: usize,
    #[serde(default)]
    pub decoder_top1: String,
    pub before_nextword_top1: String,
    pub before_personalization_top1: String,
    pub shown_top1: String,
    #[serde(default)]
    pub composition_promoted: bool,
    #[serde(default)]
    pub exact_context_promoted: bool,
    #[serde(default)]
    pub surface_recency_promoted: bool,
    #[serde(default)]
    pub nextword_promoted: bool,
    #[serde(default)]
    pub personalization_changed_top1: bool,
    pub personalization_learning_enabled: bool,
    #[serde(default)]
    pub recall_budget: usize,
    #[serde(default)]
    pub generation_recall_count: usize,
    #[serde(default)]
    pub selected_generation_rank: usize,
    #[serde(default)]
    pub selected_decoder_rank: usize,
    #[serde(default)]
    pub selected_product_rank: usize,
    #[serde(default)]
    pub selected_in_top64: bool,
    #[serde(default)]
    pub selected_in_top128: bool,
    #[serde(default)]
    pub selected_path_terms: Vec<String>,
    #[serde(default)]
    pub selected_path_readings: Vec<String>,
    #[serde(default)]
    pub selected_correction_cost: u16,
    #[serde(default)]
    pub selected_correction_count: u8,
    #[serde(default)]
    pub selected_lexical_covered_syllables: usize,
    #[serde(default)]
    pub selected_total_syllables: usize,
    #[serde(default)]
    pub candidate_paths: Vec<DailyUseCandidatePath>,
}

impl DailyUseObservation {
    #[must_use]
    pub const fn needs_rerank(&self) -> bool {
        self.selected_shown_rank > 1
    }
}

pub struct DailyUseRecorder {
    sender: Option<mpsc::SyncSender<RecorderMessage>>,
    writer: Option<JoinHandle<()>>,
    dropped: Arc<AtomicU64>,
}
enum RecorderMessage {
    Record(DailyUseObservation),
    Clear(mpsc::SyncSender<io::Result<()>>),
    Export(PathBuf, mpsc::SyncSender<io::Result<()>>),
}

impl DailyUseRecorder {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_owned();
        let (sender, receiver) = mpsc::sync_channel::<RecorderMessage>(WRITE_QUEUE_CAPACITY);
        let (initialized_tx, initialized_rx) = mpsc::sync_channel(1);
        let dropped = Arc::new(AtomicU64::new(0));
        let writer = thread::Builder::new()
            .name("cnime-daily-use-writer".to_owned())
            .spawn(move || {
                let mut file = match open_log(&path) {
                    Ok(file) => {
                        let _ = initialized_tx.send(Ok(()));
                        file
                    }
                    Err(error) => {
                        let _ = initialized_tx.send(Err(error));
                        return;
                    }
                };
                while let Ok(record) = receiver.recv() {
                    match record {
                        RecorderMessage::Record(record) => {
                            if ime_preferences_windows::active()
                                && !ime_preferences_windows::current()
                                    .preferences
                                    .privacy
                                    .observations
                            {
                                continue;
                            }
                            if let Err(error) =
                                append_record(&mut file, &path, &record, observation_limit_bytes())
                            {
                                eprintln!("daily-use observation persistence failed: {error}");
                            }
                        }
                        RecorderMessage::Clear(reply) => {
                            let result = (|| {
                                file.flush()?;
                                let mut cleared =
                                    OpenOptions::new().write(true).truncate(true).open(&path)?;
                                cleared.write_all(FILE_MAGIC)?;
                                cleared.flush()?;
                                cleared.sync_all()
                            })();
                            let _ = reply.send(result);
                        }
                        RecorderMessage::Export(destination, reply) => {
                            let result = (|| {
                                file.flush()?;
                                if destination.exists()
                                    && destination.canonicalize()? == path.canonicalize()?
                                {
                                    return Err(io::Error::other("不能覆盖当前记录文件"));
                                }
                                fs::copy(&path, destination)?;
                                Ok(())
                            })();
                            let _ = reply.send(result);
                        }
                    }
                }
                let _ = file.flush();
            })?;
        initialized_rx
            .recv()
            .map_err(|_| io::Error::other("daily-use writer stopped during startup"))??;
        Ok(Self {
            sender: Some(sender),
            writer: Some(writer),
            dropped,
        })
    }

    pub fn try_record(&self, record: DailyUseObservation) {
        if ime_preferences_windows::active()
            && !ime_preferences_windows::current()
                .preferences
                .privacy
                .observations
        {
            return;
        }
        let Some(sender) = self.sender.as_ref() else {
            return;
        };
        if sender.try_send(RecorderMessage::Record(record)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub fn clear(&self) -> io::Result<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.sender
            .as_ref()
            .ok_or_else(|| io::Error::other("记录服务未启动"))?
            .send(RecorderMessage::Clear(tx))
            .map_err(|_| io::Error::other("记录服务已停止"))?;
        rx.recv()
            .map_err(|_| io::Error::other("记录服务未返回结果"))?
    }
    pub fn export_encrypted(&self, path: PathBuf) -> io::Result<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.sender
            .as_ref()
            .ok_or_else(|| io::Error::other("记录服务未启动"))?
            .send(RecorderMessage::Export(path, tx))
            .map_err(|_| io::Error::other("记录服务已停止"))?;
        rx.recv()
            .map_err(|_| io::Error::other("记录服务未返回结果"))?
    }
}

impl Drop for DailyUseRecorder {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        let dropped = self.dropped.load(Ordering::Relaxed);
        if dropped > 0 {
            eprintln!("daily-use observation queue dropped {dropped} records");
        }
    }
}

pub fn print_report(path: impl AsRef<Path>) -> io::Result<()> {
    let observations = read_records(path.as_ref())?;
    let selected = observations.len();
    let needs_rerank = observations
        .iter()
        .filter(|record| record.needs_rerank())
        .count();
    let top1_accepted = selected.saturating_sub(needs_rerank);
    let rerank_rate = if selected == 0 {
        0.0
    } else {
        needs_rerank as f64 * 100.0 / selected as f64
    };
    let personalization_helped = observations
        .iter()
        .filter(|record| record.selected_shown_rank < record.selected_before_personalization_rank)
        .count();
    let personalization_hurt = observations
        .iter()
        .filter(|record| record.selected_shown_rank > record.selected_before_personalization_rank)
        .count();
    let nextword_helped = observations
        .iter()
        .filter(|record| {
            record.selected_before_personalization_rank < record.selected_before_nextword_rank
        })
        .count();
    let nextword_hurt = observations
        .iter()
        .filter(|record| {
            record.selected_before_personalization_rank > record.selected_before_nextword_rank
        })
        .count();
    let composition_promoted = observations
        .iter()
        .filter(|record| record.composition_promoted)
        .count();
    let head_boundary_promoted = observations
        .iter()
        .filter(|record| record.head_boundary_promoted)
        .count();
    let exact_context_promoted = observations
        .iter()
        .filter(|record| record.exact_context_promoted)
        .count();
    let surface_recency_promoted = observations
        .iter()
        .filter(|record| record.surface_recency_promoted)
        .count();
    let nextword_promoted = observations
        .iter()
        .filter(|record| record.nextword_promoted)
        .count();
    let personalization_changed_top1 = observations
        .iter()
        .filter(|record| record.personalization_changed_top1)
        .count();
    let mut context_sources = BTreeMap::<&str, usize>::new();
    for record in &observations {
        *context_sources
            .entry(record.context_source.as_str())
            .or_default() += 1;
    }
    let composition_end_records = observations
        .iter()
        .filter(|record| record.composition_end_observed)
        .count();
    let complete_selections = observations
        .iter()
        .filter(|record| record.composition_end_observed && record.selected_complete_rank > 0)
        .count();
    let partial_selections = composition_end_records.saturating_sub(complete_selections);
    let complete_candidate_rerank_needs = observations
        .iter()
        .filter(|record| record.composition_end_observed && record.selected_complete_rank > 1)
        .count();
    let recall_records = observations
        .iter()
        .filter(|record| record.recall_budget > 0)
        .count();
    let selected_missing_generation = observations
        .iter()
        .filter(|record| record.recall_budget > 0 && record.selected_generation_rank == 0)
        .count();
    let selected_in_top64 = observations
        .iter()
        .filter(|record| record.recall_budget > 0 && record.selected_in_top64)
        .count();
    let selected_in_top128 = observations
        .iter()
        .filter(|record| record.recall_budget > 0 && record.selected_in_top128)
        .count();
    let selected_product_only = observations
        .iter()
        .filter(|record| {
            record.recall_budget > 0
                && record.selected_decoder_rank == 0
                && record.selected_product_rank > 0
        })
        .count();
    let structured_shadow_records = observations
        .iter()
        .filter(|record| record.structured_shadow_available)
        .count();
    let structured_shadow_submitted = observations
        .iter()
        .filter(|record| record.structured_shadow_submitted)
        .count();
    let structured_shadow_top1_selected = observations
        .iter()
        .filter(|record| {
            record.structured_shadow_available && record.structured_shadow_selected_rank == 1
        })
        .count();
    let structured_shadow_missing_selected = observations
        .iter()
        .filter(|record| {
            record.structured_shadow_available && record.structured_shadow_selected_rank == 0
        })
        .count();
    let structured_shadow_improved = observations
        .iter()
        .filter(|record| {
            record.structured_shadow_available
                && record.structured_shadow_selected_rank > 0
                && record.structured_shadow_selected_rank < record.selected_generation_rank
        })
        .count();
    let structured_shadow_hurt = observations
        .iter()
        .filter(|record| {
            record.structured_shadow_available
                && record.structured_shadow_selected_rank > record.selected_generation_rank
                && record.selected_generation_rank > 0
        })
        .count();
    let head_boundary_shadow_records = observations
        .iter()
        .filter(|record| record.head_boundary_shadow_available)
        .count();
    let head_boundary_shadow_top1_selected = observations
        .iter()
        .filter(|record| {
            record.head_boundary_shadow_available && record.head_boundary_shadow_selected_rank == 1
        })
        .count();
    let head_boundary_shadow_missing_selected = observations
        .iter()
        .filter(|record| {
            record.head_boundary_shadow_available && record.head_boundary_shadow_selected_rank == 0
        })
        .count();
    let head_boundary_shadow_improved = observations
        .iter()
        .filter(|record| {
            record.head_boundary_shadow_available
                && record.head_boundary_shadow_selected_rank > 0
                && record.head_boundary_shadow_selected_rank < record.selected_generation_rank
        })
        .count();
    let head_boundary_shadow_hurt = observations
        .iter()
        .filter(|record| {
            record.head_boundary_shadow_available
                && record.head_boundary_shadow_selected_rank > record.selected_generation_rank
                && record.selected_generation_rank > 0
        })
        .count();
    let mut rank_histogram = BTreeMap::<usize, usize>::new();
    for record in &observations {
        *rank_histogram
            .entry(record.selected_shown_rank)
            .or_default() += 1;
    }
    let mut complete_rank_histogram = BTreeMap::<usize, usize>::new();
    for record in observations
        .iter()
        .filter(|record| record.composition_end_observed)
    {
        *complete_rank_histogram
            .entry(record.selected_complete_rank)
            .or_default() += 1;
    }

    println!("schema=cnime-daily-use-report-v4");
    println!("recorded_candidate_selections={selected}");
    println!("top1_accepted={top1_accepted}");
    println!("observed_rerank_needs={needs_rerank}");
    println!("observed_rerank_rate_percent={rerank_rate:.2}");
    println!("nextword_helped_selected_rank={nextword_helped}");
    println!("nextword_hurt_selected_rank={nextword_hurt}");
    println!("personalization_helped_selected_rank={personalization_helped}");
    println!("personalization_hurt_selected_rank={personalization_hurt}");
    println!("composition_promoted={composition_promoted}");
    println!("head_boundary_promoted={head_boundary_promoted}");
    println!("exact_context_promoted={exact_context_promoted}");
    println!("surface_recency_promoted={surface_recency_promoted}");
    println!("nextword_promoted={nextword_promoted}");
    println!("personalization_changed_top1={personalization_changed_top1}");
    for (source, count) in context_sources {
        println!("context_source_{}={count}", source.replace('-', "_"));
    }
    println!("composition_end_records={composition_end_records}");
    println!("complete_candidate_selections={complete_selections}");
    println!("partial_candidate_selections={partial_selections}");
    println!("complete_candidate_rerank_needs={complete_candidate_rerank_needs}");
    println!("recall_ledger_records={recall_records}");
    println!("selected_missing_generation_pool={selected_missing_generation}");
    println!("selected_present_top64={selected_in_top64}");
    println!("selected_present_top128={selected_in_top128}");
    println!("selected_recalled_only_by_product_tier={selected_product_only}");
    println!("structured_shadow_records={structured_shadow_records}");
    println!("structured_shadow_submitted={structured_shadow_submitted}");
    println!(
        "structured_shadow_unavailable_at_selection={}",
        structured_shadow_submitted.saturating_sub(structured_shadow_records)
    );
    println!("structured_shadow_top1_selected={structured_shadow_top1_selected}");
    println!("structured_shadow_missing_selected={structured_shadow_missing_selected}");
    println!("structured_shadow_improved_selected_rank={structured_shadow_improved}");
    println!("structured_shadow_hurt_selected_rank={structured_shadow_hurt}");
    println!("head_boundary_shadow_records={head_boundary_shadow_records}");
    println!("head_boundary_shadow_top1_selected={head_boundary_shadow_top1_selected}");
    println!("head_boundary_shadow_missing_selected={head_boundary_shadow_missing_selected}");
    println!("head_boundary_shadow_improved_selected_rank={head_boundary_shadow_improved}");
    println!("head_boundary_shadow_hurt_selected_rank={head_boundary_shadow_hurt}");
    let mut decode_latencies = observations
        .iter()
        .map(|record| record.decode_elapsed_us)
        .filter(|value| *value > 0)
        .collect::<Vec<_>>();
    let mut structured_latencies = observations
        .iter()
        .map(|record| record.structured_shadow_inference_us)
        .filter(|value| *value > 0)
        .collect::<Vec<_>>();
    decode_latencies.sort_unstable();
    structured_latencies.sort_unstable();
    println!(
        "decode_latency_p50_us={}",
        percentile(&decode_latencies, 50)
    );
    println!(
        "decode_latency_p95_us={}",
        percentile(&decode_latencies, 95)
    );
    println!(
        "decode_latency_p99_us={}",
        percentile(&decode_latencies, 99)
    );
    println!(
        "structured_shadow_latency_p50_us={}",
        percentile(&structured_latencies, 50)
    );
    println!(
        "structured_shadow_latency_p95_us={}",
        percentile(&structured_latencies, 95)
    );
    println!(
        "structured_shadow_latency_p99_us={}",
        percentile(&structured_latencies, 99)
    );
    println!(
        "shown_rank_histogram={}",
        rank_histogram
            .iter()
            .map(|(rank, count)| format!("{rank}:{count}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    println!(
        "selected_complete_rank_histogram={}",
        complete_rank_histogram
            .iter()
            .map(|(rank, count)| format!("{rank}:{count}"))
            .collect::<Vec<_>>()
            .join(",")
    );

    let mut grouped = BTreeMap::<(String, String, String, usize), usize>::new();
    for record in observations.iter().filter(|record| record.needs_rerank()) {
        *grouped
            .entry((
                record.raw_pinyin.clone(),
                record.selected_text.clone(),
                record.shown_top1.clone(),
                record.selected_shown_rank,
            ))
            .or_default() += 1;
    }
    let mut examples = grouped.into_iter().collect::<Vec<_>>();
    examples.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.0.cmp(&right.0.0)));
    println!("rerank_examples_begin");
    for ((pinyin, selected_text, shown_top1, selected_rank), count) in examples.into_iter().take(50)
    {
        println!(
            "count={count}\tpinyin={pinyin}\tselected={selected_text}\tshown_top1={shown_top1}\tselected_rank={selected_rank}"
        );
    }
    println!("rerank_examples_end");
    Ok(())
}

fn percentile(sorted: &[u64], percentile: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let index = (sorted.len() - 1).saturating_mul(percentile).div_ceil(100);
    sorted[index.min(sorted.len() - 1)]
}

pub fn export_structured_cases(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
) -> io::Result<()> {
    let observations = read_records(input.as_ref())?;
    let output = output.as_ref();
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(output)?;
    let mut writer = BufWriter::new(file);
    let mut exported = 0_usize;
    let mut skipped = 0_usize;
    let mut splits = BTreeMap::<&'static str, usize>::new();

    for (record_index, record) in observations.iter().enumerate() {
        let context_features = ContextFeaturesV2::extract(&record.document_context);
        let mut candidates = record
            .candidate_paths
            .iter()
            .filter(|candidate| exportable_candidate(candidate))
            .collect::<Vec<_>>();
        candidates.sort_by_key(|candidate| candidate.generation_rank);
        candidates.truncate(64);
        let valid = record.source_group_hash != 0
            && !record.document_context.is_empty()
            && record.document_context.chars().count() <= 512
            && !record.raw_pinyin.is_empty()
            && record.raw_pinyin.len() <= 64
            && record
                .raw_pinyin
                .bytes()
                .all(|byte| byte.is_ascii_lowercase())
            && candidates.len() >= 2
            && candidates
                .iter()
                .enumerate()
                .all(|(index, candidate)| candidate.generation_rank == index + 1)
            && candidates
                .iter()
                .any(|candidate| candidate.stable_id == record.selected_stable_id);
        if !valid {
            skipped += 1;
            continue;
        }

        let split = split_for_source_group(record.source_group_hash);
        *splits.entry(split).or_default() += 1;
        let source_group = format!("local-{:016x}", record.source_group_hash);
        let value = serde_json::json!({
            "schema": "cnime-structured-rank-case-v2",
            "case_id": format!(
                "{}-{}-{record_index}",
                source_group,
                record.recorded_unix_ms
            ),
            "split": split,
            "source_group": source_group,
            "source_class": "local-private",
            "context": record.document_context,
            "normalized_context_v2": context_features.normalized_clause(),
            "context_units_v2": context_features.units(),
            "context_diagnostics": {
                "primary_auto_rerank_paused": record.primary_auto_rerank_paused,
                "reranked_top1": record.reranked_top1,
                "source": record.context_source,
                "snapshot_chars": record.context_snapshot_chars,
                "immediate_chars": record.context_immediate_chars,
                "recent_clause_chars": record.context_recent_clause_chars,
                "model_suffix_chars": record.context_model_suffix_chars,
                "character_backoff_chars": record.context_character_backoff_chars,
                "topic_feature_count": record.context_topic_feature_count,
                "content_epoch_current": record.context_content_epoch_current,
                "feature_schema": record.context_feature_schema,
                "normalized_clause_chars": record.context_normalized_clause_chars,
                "unit_count": record.context_unit_count,
                "semantic_token_count": record.context_semantic_token_count,
                "ascii_runs": record.context_ascii_runs,
                "numeric_runs": record.context_numeric_runs,
                "sentence_boundary_found": record.context_sentence_boundary_found,
                "contextual_full_candidate_count": record.contextual_full_candidate_count,
                "composition_promoted": record.composition_promoted,
                "exact_context_promoted": record.exact_context_promoted,
                "surface_recency_promoted": record.surface_recency_promoted,
                "nextword_promoted": record.nextword_promoted,
                "personalization_changed_top1": record.personalization_changed_top1,
                "head_boundary_shadow_available": record.head_boundary_shadow_available,
                "head_boundary_shadow_top1_stable_id": record.head_boundary_shadow_top1_stable_id.to_string(),
                "head_boundary_shadow_selected_rank": record.head_boundary_shadow_selected_rank,
                "head_boundary_promoted": record.head_boundary_promoted,
            },
            "raw_pinyin": record.raw_pinyin,
            "target_stable_id": record.selected_stable_id.to_string(),
            "candidates": candidates
                .into_iter()
                .map(|candidate| serde_json::json!({
                    "stable_id": candidate.stable_id.to_string(),
                    "text": candidate.text,
                    "normalized_pinyin": candidate.normalized_pinyin,
                    "word_boundary_after": candidate.word_boundary_after,
                    "base_score": candidate.base_score,
                    "generation_rank": candidate.generation_rank,
                    "decoder_rank": candidate.decoder_rank,
                    "product_rank": candidate.product_rank,
                    "consumed_input_bytes": candidate.consumed_input_bytes,
                    "lexical_covered_syllables": candidate.lexical_covered_syllables,
                    "total_syllables": candidate.total_syllables,
                    "term_count": candidate.term_count,
                    "correction_kind": candidate.correction_kind,
                    "correction_cost": candidate.correction_cost,
                    "correction_count": candidate.correction_count,
                }))
                .collect::<Vec<_>>(),
        });
        serde_json::to_writer(&mut writer, &value).map_err(invalid_json)?;
        writer.write_all(b"\n")?;
        exported += 1;
    }
    writer.flush()?;

    println!("schema=cnime-structured-export-v2");
    println!("input_observations={}", observations.len());
    println!("exported_cases={exported}");
    println!("skipped_cases={skipped}");
    println!("train_cases={}", splits.get("train").copied().unwrap_or(0));
    println!(
        "validation_cases={}",
        splits.get("validation").copied().unwrap_or(0)
    );
    println!("test_cases={}", splits.get("test").copied().unwrap_or(0));
    println!("privacy=plaintext-local-private-output");
    Ok(())
}

fn split_for_source_group(source_group_hash: u64) -> &'static str {
    let mut mixed = source_group_hash;
    mixed ^= mixed >> 30;
    mixed = mixed.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    mixed ^= mixed >> 27;
    mixed = mixed.wrapping_mul(0x94D0_49BB_1331_11EB);
    mixed ^= mixed >> 31;
    match mixed % 100 {
        0..=79 => "train",
        80..=89 => "validation",
        _ => "test",
    }
}

fn exportable_candidate(candidate: &DailyUseCandidatePath) -> bool {
    let syllables = candidate
        .normalized_pinyin
        .split_ascii_whitespace()
        .collect::<Vec<_>>();
    !candidate.text.is_empty()
        && candidate.text.chars().count() <= 64
        && candidate.base_score.is_finite()
        && candidate.generation_rank > 0
        && !syllables.is_empty()
        && syllables.len() <= 16
        && syllables.len() == candidate.total_syllables
        && syllables
            .iter()
            .all(|syllable| syllable.bytes().all(|byte| byte.is_ascii_lowercase()))
        && candidate.word_boundary_after.len() == candidate.total_syllables
        && candidate.word_boundary_after.last() == Some(&true)
        && candidate
            .word_boundary_after
            .iter()
            .filter(|boundary| **boundary)
            .count()
            == candidate.term_count
        && candidate.lexical_covered_syllables <= candidate.total_syllables
        && matches!(
            candidate.correction_kind.as_str(),
            "none"
                | "keyboardneighbor"
                | "keyboard-neighbor"
                | "transposedletters"
                | "transposition"
                | "missingletter"
                | "missing-letter"
                | "extraletter"
                | "extra-letter"
                | "fuzzyinitial"
                | "fuzzy-initial"
                | "fuzzyfinal"
                | "fuzzy-final"
        )
        && ((candidate.correction_count == 0) == (candidate.correction_cost == 0))
}

fn open_log(path: &Path) -> io::Result<File> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid_data("daily-use log path has no parent"))?;
    fs::create_dir_all(parent)?;
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    let length = file.metadata()?.len();
    if length == 0 {
        file.write_all(FILE_MAGIC)?;
        file.flush()?;
    } else {
        // Only the header is read: the log grows to its limit (100 MB unless the user lowers it),
        // and this runs on every Host start.
        let mut header = [0_u8; FILE_MAGIC.len()];
        match File::open(path)?.read_exact(&mut header) {
            Ok(()) if &header == FILE_MAGIC => {}
            Ok(()) => return Err(invalid_data("daily-use log has an invalid header")),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                return Err(invalid_data("daily-use log has an invalid header"));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(file)
}

fn observation_limit_bytes() -> u64 {
    if ime_preferences_windows::active() {
        u64::from(
            ime_preferences_windows::current()
                .preferences
                .privacy
                .observation_limit_mb,
        ) * 1024
            * 1024
    } else {
        MAX_FILE_BYTES
    }
}

fn append_record(
    file: &mut File,
    path: &Path,
    record: &DailyUseObservation,
    limit: u64,
) -> io::Result<()> {
    if file.metadata()?.len() >= limit {
        // A full log keeps the newest records within three quarters of the limit and goes on,
        // so recent use is never missing. Appends continue at the end of the rewritten file.
        file.flush()?;
        let bytes = fs::read(path)?;
        let newest = newest_records(&bytes, limit / 4 * 3)?;
        let mut rolled = OpenOptions::new().write(true).truncate(true).open(path)?;
        rolled.write_all(FILE_MAGIC)?;
        rolled.write_all(newest)?;
        rolled.flush()?;
    }
    let plain = serde_json::to_vec(record).map_err(invalid_json)?;
    let protected = protect(&plain)?;
    if protected.len() > MAX_RECORD_BYTES {
        return Err(invalid_data("daily-use record exceeds the size limit"));
    }
    let length =
        u32::try_from(protected.len()).map_err(|_| invalid_data("daily-use record exceeds u32"))?;
    file.write_all(&length.to_le_bytes())?;
    file.write_all(&protected)?;
    file.flush()
}

/// The records after the header, from the first whole record whose tail fits in `keep` bytes.
fn newest_records(bytes: &[u8], keep: u64) -> io::Result<&[u8]> {
    if bytes.get(..FILE_MAGIC.len()) != Some(FILE_MAGIC.as_slice()) {
        return Err(invalid_data("daily-use log has an invalid header"));
    }
    let mut offset = FILE_MAGIC.len();
    while (bytes.len() - offset) as u64 > keep && offset + size_of::<u32>() <= bytes.len() {
        let length = u32::from_le_bytes(
            bytes[offset..offset + size_of::<u32>()]
                .try_into()
                .map_err(|_| invalid_data("invalid daily-use record length"))?,
        ) as usize;
        offset = offset
            .saturating_add(size_of::<u32>())
            .saturating_add(length)
            .min(bytes.len());
    }
    Ok(&bytes[offset..])
}

pub(crate) fn read_records(path: &Path) -> io::Result<Vec<DailyUseObservation>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let bytes = fs::read(path)?;
    if bytes.get(..FILE_MAGIC.len()) != Some(FILE_MAGIC.as_slice()) {
        return Err(invalid_data("daily-use log has an invalid header"));
    }
    let mut records = Vec::new();
    let mut offset = FILE_MAGIC.len();
    while offset + size_of::<u32>() <= bytes.len() {
        let length = u32::from_le_bytes(
            bytes[offset..offset + size_of::<u32>()]
                .try_into()
                .map_err(|_| invalid_data("invalid daily-use record length"))?,
        ) as usize;
        offset += size_of::<u32>();
        if length > MAX_RECORD_BYTES {
            return Err(invalid_data("daily-use record exceeds the size limit"));
        }
        let Some(protected) = bytes.get(offset..offset.saturating_add(length)) else {
            // A report may race the append-only writer. Ignore only the incomplete tail.
            break;
        };
        offset += length;
        let plain = unprotect(protected)?;
        let record = serde_json::from_slice(&plain).map_err(invalid_json)?;
        records.push(record);
    }
    Ok(records)
}

fn protect(plain: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(plain)?;
    let entropy = blob(DPAPI_ENTROPY)?;
    let description = "CNIME daily-use observation"
        .encode_utf16()
        .chain([0])
        .collect::<Vec<_>>();
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: the input and entropy buffers remain live, and the returned LocalAlloc buffer is
    // copied and freed by copy_and_free.
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR(description.as_ptr()),
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(win_error)?;
        copy_and_free(output)
    }
}

fn unprotect(protected: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(protected)?;
    let entropy = blob(DPAPI_ENTROPY)?;
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: the input and entropy buffers remain live, and the returned LocalAlloc buffer is
    // copied and freed by copy_and_free.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(win_error)?;
        copy_and_free(output)
    }
}

fn blob(bytes: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).map_err(|_| invalid_data("DPAPI input exceeds u32"))?,
        pbData: bytes.as_ptr().cast_mut(),
    })
}

unsafe fn copy_and_free(blob: CRYPT_INTEGER_BLOB) -> io::Result<Vec<u8>> {
    if blob.cbData == 0 {
        return Ok(Vec::new());
    }
    if blob.pbData.is_null() {
        return Err(invalid_data("DPAPI returned a null buffer"));
    }
    // SAFETY: DPAPI returned cbData initialized bytes at pbData.
    let bytes = unsafe { slice::from_raw_parts(blob.pbData, blob.cbData as usize) }.to_vec();
    // SAFETY: DPAPI allocates the output with LocalAlloc.
    let remaining = unsafe { LocalFree(Some(HLOCAL(blob.pbData.cast()))) };
    if !remaining.is_invalid() {
        return Err(io::Error::other("LocalFree failed for DPAPI buffer"));
    }
    Ok(bytes)
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn invalid_json(error: serde_json::Error) -> io::Error {
    invalid_data(error.to_string())
}

fn win_error(error: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(error.code().0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "cnime-daily-use-{name}-{}-{}.dpapi",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn observation() -> DailyUseObservation {
        DailyUseObservation {
            primary_auto_rerank_paused: false,
            reranked_top1: String::new(),
            schema: "cnime-daily-use-observation-v6".to_owned(),
            recorded_unix_ms: 1,
            engine_generation: "generation".to_owned(),
            raw_pinyin: "lai".to_owned(),
            input_bytes: 3,
            left_context_chars: 4,
            document_context: "现在请".to_owned(),
            context_source: "snapshot-current".to_owned(),
            context_snapshot_chars: 4,
            context_immediate_chars: 4,
            context_recent_clause_chars: 4,
            context_model_suffix_chars: 4,
            context_character_backoff_chars: 2,
            context_topic_feature_count: 2,
            context_content_epoch_current: true,
            context_feature_schema: "cnime-context-features-v2".to_owned(),
            context_normalized_clause_chars: 3,
            context_unit_count: 3,
            context_semantic_token_count: 2,
            context_ascii_runs: 0,
            context_numeric_runs: 0,
            context_sentence_boundary_found: false,
            contextual_full_candidate_count: 2,
            source_group_hash: 0x1234,
            decode_elapsed_us: 700,
            structured_shadow_submitted: false,
            structured_shadow_available: false,
            structured_shadow_top1_stable_id: 0,
            structured_shadow_selected_rank: 0,
            structured_shadow_inference_us: 0,
            head_boundary_shadow_available: true,
            head_boundary_shadow_top1_stable_id: 8,
            head_boundary_shadow_selected_rank: 2,
            head_boundary_promoted: false,
            resolution: "exact".to_owned(),
            correction: "none".to_owned(),
            candidate_count: 3,
            selected_stable_id: 7,
            selected_text: "来".to_owned(),
            selected_consumed_input_bytes: 3,
            composition_end_observed: true,
            complete_candidate_count: 3,
            selected_complete_rank: 2,
            selected_before_nextword_rank: 2,
            selected_before_personalization_rank: 2,
            selected_shown_rank: 2,
            decoder_top1: "赖".to_owned(),
            before_nextword_top1: "赖".to_owned(),
            before_personalization_top1: "赖".to_owned(),
            shown_top1: "赖".to_owned(),
            composition_promoted: false,
            exact_context_promoted: false,
            surface_recency_promoted: false,
            nextword_promoted: false,
            personalization_changed_top1: false,
            personalization_learning_enabled: false,
            recall_budget: 64,
            generation_recall_count: 3,
            selected_generation_rank: 2,
            selected_decoder_rank: 2,
            selected_product_rank: 2,
            selected_in_top64: true,
            selected_in_top128: true,
            selected_path_terms: vec!["来".to_owned()],
            selected_path_readings: vec!["lai".to_owned()],
            selected_correction_cost: 0,
            selected_correction_count: 0,
            selected_lexical_covered_syllables: 0,
            selected_total_syllables: 1,
            candidate_paths: vec![
                DailyUseCandidatePath {
                    stable_id: 8,
                    text: "赖".to_owned(),
                    normalized_pinyin: "lai".to_owned(),
                    word_boundary_after: vec![true],
                    base_score: 2.0,
                    generation_rank: 1,
                    decoder_rank: 1,
                    product_rank: 1,
                    consumed_input_bytes: 3,
                    lexical_covered_syllables: 1,
                    total_syllables: 1,
                    term_count: 1,
                    correction_kind: "none".to_owned(),
                    correction_cost: 0,
                    correction_count: 0,
                },
                DailyUseCandidatePath {
                    stable_id: 7,
                    text: "来".to_owned(),
                    normalized_pinyin: "lai".to_owned(),
                    word_boundary_after: vec![true],
                    base_score: 1.0,
                    generation_rank: 2,
                    decoder_rank: 2,
                    product_rank: 2,
                    consumed_input_bytes: 3,
                    lexical_covered_syllables: 1,
                    total_syllables: 1,
                    term_count: 1,
                    correction_kind: "none".to_owned(),
                    correction_cost: 0,
                    correction_count: 0,
                },
            ],
        }
    }

    #[test]
    fn encrypted_append_log_round_trips_observations() {
        let path = temporary_path("roundtrip");
        {
            let recorder = DailyUseRecorder::open(&path).unwrap();
            recorder.try_record(observation());
        }
        let records = read_records(&path).unwrap();
        assert_eq!(records, vec![observation()]);
        assert!(
            !fs::read(&path)
                .unwrap()
                .windows("lai".len())
                .any(|window| window == b"lai")
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn settings_can_export_and_clear_the_live_recording_without_disabling_future_writes() {
        let path = temporary_path("settings-actions");
        let exported = temporary_path("settings-export");
        let recorder = DailyUseRecorder::open(&path).unwrap();
        recorder.try_record(observation());
        recorder.export_encrypted(exported.clone()).unwrap();
        assert_eq!(read_records(&exported).unwrap().len(), 1);
        recorder.clear().unwrap();
        assert!(read_records(&path).unwrap().is_empty());
        recorder.try_record(observation());
        drop(recorder);
        assert_eq!(read_records(&path).unwrap().len(), 1);
        fs::remove_file(path).unwrap();
        fs::remove_file(exported).unwrap();
    }

    #[test]
    fn a_full_log_rolls_on_and_keeps_its_newest_whole_records() {
        let mut bytes = FILE_MAGIC.to_vec();
        for record in [&b"first"[..], b"second", b"third"] {
            bytes.extend_from_slice(&(record.len() as u32).to_le_bytes());
            bytes.extend_from_slice(record);
        }
        let tail = |keep: u64| newest_records(&bytes, keep).unwrap().to_vec();
        assert_eq!(tail(1000), bytes[FILE_MAGIC.len()..].to_vec());
        assert_eq!(tail(19), bytes[17..].to_vec());
        assert_eq!(tail(9), bytes[27..].to_vec());
        assert!(tail(3).is_empty());
        assert!(newest_records(b"not a log", 10).is_err());

        let path = temporary_path("rolling");
        let mut file = open_log(&path).unwrap();
        let mut numbered = observation();
        let record_bytes = |record: &DailyUseObservation| {
            4 + protect(&serde_json::to_vec(record).unwrap()).unwrap().len() as u64
        };
        let limit = FILE_MAGIC.len() as u64 + 4 * record_bytes(&numbered);
        for index in 0..10 {
            numbered.recorded_unix_ms = index;
            append_record(&mut file, &path, &numbered, limit).unwrap();
        }
        drop(file);
        let kept = read_records(&path).unwrap();
        assert!(fs::metadata(&path).unwrap().len() <= limit + record_bytes(&numbered));
        assert_eq!(kept.last().unwrap().recorded_unix_ms, 9);
        assert!(kept.len() >= 3, "kept {} records", kept.len());
        assert!(
            kept.windows(2)
                .all(|pair| pair[1].recorded_unix_ms == pair[0].recorded_unix_ms + 1)
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn opening_a_log_checks_its_header_whatever_follows_it() {
        let valid = temporary_path("header-valid");
        let mut bytes = FILE_MAGIC.to_vec();
        bytes.extend_from_slice(&[0xA5; 4096]);
        fs::write(&valid, &bytes).unwrap();
        drop(open_log(&valid).unwrap());
        assert_eq!(fs::read(&valid).unwrap(), bytes, "opening must not rewrite");

        for (name, content) in [
            ("header-wrong", &b"NOTALOG1 and then some"[..]),
            ("header-short", &FILE_MAGIC[..3]),
        ] {
            let path = temporary_path(name);
            fs::write(&path, content).unwrap();
            let error = open_log(&path).expect_err(name);
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{name}");
            assert_eq!(fs::read(&path).unwrap(), content, "{name} was rewritten");
            fs::remove_file(path).unwrap();
        }
        fs::remove_file(valid).unwrap();
    }

    #[test]
    fn second_rank_selection_is_an_observed_rerank_need() {
        assert!(observation().needs_rerank());
        let mut top1 = observation();
        top1.selected_shown_rank = 1;
        assert!(!top1.needs_rerank());
    }

    #[test]
    fn structured_export_is_explicit_plaintext_and_preserves_the_recall_ledger() {
        let input = temporary_path("structured-input");
        let output = temporary_path("structured-output").with_extension("jsonl");
        {
            let recorder = DailyUseRecorder::open(&input).unwrap();
            recorder.try_record(observation());
        }

        export_structured_cases(&input, &output).unwrap();
        let lines = fs::read_to_string(&output).unwrap();
        let case: serde_json::Value = serde_json::from_str(lines.trim()).unwrap();
        assert_eq!(case["schema"], "cnime-structured-rank-case-v2");
        assert_eq!(case["source_class"], "local-private");
        assert_eq!(case["context"], "现在请");
        assert_eq!(case["target_stable_id"], "7");
        assert_eq!(case["candidates"].as_array().unwrap().len(), 2);
        assert_eq!(case["candidates"][0]["generation_rank"], 1);
        assert_eq!(case["candidates"][1]["generation_rank"], 2);

        fs::remove_file(input).unwrap();
        fs::remove_file(output).unwrap();
    }

    #[test]
    fn version_one_observations_default_new_composition_end_fields_to_unknown() {
        let mut value = serde_json::to_value(observation()).unwrap();
        let object = value.as_object_mut().unwrap();
        object.insert(
            "schema".to_owned(),
            serde_json::Value::String("cnime-daily-use-observation-v1".to_owned()),
        );
        object.remove("composition_end_observed");
        object.remove("complete_candidate_count");
        object.remove("selected_complete_rank");
        object.remove("document_context");
        object.remove("context_source");
        object.remove("context_snapshot_chars");
        object.remove("context_immediate_chars");
        object.remove("context_recent_clause_chars");
        object.remove("context_model_suffix_chars");
        object.remove("context_character_backoff_chars");
        object.remove("context_topic_feature_count");
        object.remove("context_content_epoch_current");
        object.remove("context_feature_schema");
        object.remove("context_normalized_clause_chars");
        object.remove("context_unit_count");
        object.remove("context_semantic_token_count");
        object.remove("context_ascii_runs");
        object.remove("context_numeric_runs");
        object.remove("context_sentence_boundary_found");
        object.remove("contextual_full_candidate_count");
        object.remove("source_group_hash");
        object.remove("decode_elapsed_us");
        object.remove("structured_shadow_submitted");
        object.remove("structured_shadow_available");
        object.remove("structured_shadow_top1_stable_id");
        object.remove("structured_shadow_selected_rank");
        object.remove("structured_shadow_inference_us");
        object.remove("head_boundary_shadow_available");
        object.remove("head_boundary_shadow_top1_stable_id");
        object.remove("head_boundary_shadow_selected_rank");
        object.remove("head_boundary_promoted");
        for field in [
            "recall_budget",
            "generation_recall_count",
            "selected_generation_rank",
            "selected_decoder_rank",
            "selected_product_rank",
            "selected_in_top64",
            "selected_in_top128",
            "selected_path_terms",
            "selected_path_readings",
            "selected_correction_cost",
            "selected_correction_count",
            "selected_lexical_covered_syllables",
            "selected_total_syllables",
            "candidate_paths",
            "decoder_top1",
            "composition_promoted",
            "exact_context_promoted",
            "surface_recency_promoted",
            "nextword_promoted",
            "personalization_changed_top1",
        ] {
            object.remove(field);
        }

        let restored: DailyUseObservation = serde_json::from_value(value).unwrap();
        assert!(!restored.composition_end_observed);
        assert_eq!(restored.complete_candidate_count, 0);
        assert_eq!(restored.selected_complete_rank, 0);
        assert!(restored.document_context.is_empty());
        assert_eq!(restored.context_snapshot_chars, 0);
        assert_eq!(restored.context_immediate_chars, 0);
        assert!(!restored.context_content_epoch_current);
        assert!(restored.context_feature_schema.is_empty());
        assert_eq!(restored.context_unit_count, 0);
        assert_eq!(restored.context_semantic_token_count, 0);
        assert_eq!(restored.contextual_full_candidate_count, 0);
        assert_eq!(restored.source_group_hash, 0);
        assert_eq!(restored.decode_elapsed_us, 0);
        assert!(!restored.structured_shadow_submitted);
        assert!(!restored.structured_shadow_available);
        assert!(!restored.head_boundary_shadow_available);
        assert_eq!(restored.head_boundary_shadow_top1_stable_id, 0);
        assert_eq!(restored.head_boundary_shadow_selected_rank, 0);
        assert!(!restored.head_boundary_promoted);
        assert_eq!(restored.recall_budget, 0);
        assert_eq!(restored.selected_generation_rank, 0);
        assert!(restored.selected_path_terms.is_empty());
        assert!(restored.decoder_top1.is_empty());
        assert!(!restored.exact_context_promoted);
        assert!(!restored.surface_recency_promoted);
        assert!(restored.candidate_paths.is_empty());
    }
}
