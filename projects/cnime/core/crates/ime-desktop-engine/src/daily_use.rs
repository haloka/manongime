use serde::{Deserialize, Serialize};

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

/// Platform-agnostic sink for daily-use observations (Windows DPAPI recorder or no-op).
pub trait DailyUseSink: Send + Sync {
    fn try_record(&self, record: DailyUseObservation);
    fn clear(&self) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "daily-use clear not implemented",
        ))
    }
    fn export_encrypted(&self, _path: std::path::PathBuf) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "daily-use export not implemented",
        ))
    }
}
