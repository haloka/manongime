use ime_lexicon::Candidate;
use ime_model_api::{
    ModelApiError, StructuredCorrectionKind, StructuredRankCandidate, StructuredRankRequest,
};
use ime_types::CandidateId;

pub const ACTIVE_DECODER_RECALL_BUDGET: usize = 64;
pub const MAX_STRUCTURED_CANDIDATE_PATHS: usize = 128;

/// Validated paths are not UI rows: several paths may share a surface ID.
/// Consumers score the paths before selecting the single row shown for that surface.
pub(super) fn exact_primary_paths<'a>(
    raw: &str,
    candidates: &'a [Candidate],
) -> Vec<&'a Candidate> {
    let mut paths: Vec<&Candidate> = Vec::new();
    for candidate in candidates.iter().take(ACTIVE_DECODER_RECALL_BUDGET) {
        if !candidate.source_role.is_trusted()
            || candidate.score_kind != ime_lexicon::CandidateScoreKind::DecoderLogScore
            || !candidate.weight.is_finite()
            || candidate.terms.len() != candidate.term_pinyin.len()
            || candidate.terms.concat() != candidate.term
            || candidate.term_pinyin.join(" ") != candidate.pinyin
            || candidate
                .pinyin
                .split_ascii_whitespace()
                .collect::<String>()
                != raw
            || !candidate
                .terms
                .iter()
                .zip(&candidate.term_pinyin)
                .all(|(term, reading)| {
                    term.chars().count() == reading.split_ascii_whitespace().count()
                })
            || paths
                .iter()
                .any(|old| old.term == candidate.term && old.term_pinyin == candidate.term_pinyin)
        {
            continue;
        }
        paths.push(candidate);
    }
    paths
}

pub fn trace_training_request(raw: &str, context_id: u64) -> bool {
    if std::env::var_os("CNIME_TRACE_STRUCTURED_DATASET").as_deref()
        != Some(std::ffi::OsStr::new("1"))
    {
        return false;
    }
    static INPUTS: std::sync::OnceLock<Option<Vec<String>>> = std::sync::OnceLock::new();
    let inputs = INPUTS.get_or_init(|| {
        std::env::var_os("CNIME_TRACE_STRUCTURED_CASES").map(|path| {
            std::fs::read_to_string(path)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or_default()
        })
    });
    inputs.as_ref().is_none_or(|inputs| {
        context_id
            .checked_sub(1)
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| inputs.get(index))
            .is_some_and(|input| input == raw)
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyllableSpan {
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CandidateCorrectionPath {
    pub kind: String,
    pub cost: u16,
    pub count: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StructuredCandidatePath {
    pub stable_id: u64,
    pub text: String,
    pub normalized_pinyin: String,
    pub terms: Vec<String>,
    pub term_pinyin: Vec<String>,
    pub term_syllable_spans: Vec<SyllableSpan>,
    pub lexical_covered_syllables: usize,
    pub total_syllables: usize,
    pub correction: CandidateCorrectionPath,
    pub base_score: f32,
    pub base_log_score: f64,
    pub score_kind: ime_lexicon::CandidateScoreKind,
    pub consumed_input_bytes: usize,
    pub generation_rank: usize,
    pub decoder_rank: Option<usize>,
    pub product_rank: Option<usize>,
}

impl StructuredCandidatePath {
    fn from_candidate(
        candidate: &Candidate,
        consumed_input_bytes: usize,
        correction: &CandidateCorrectionPath,
        generation_rank: usize,
        decoder_rank: Option<usize>,
    ) -> Self {
        let mut syllable_offset = 0_usize;
        let term_syllable_spans = candidate
            .term_pinyin
            .iter()
            .map(|reading| {
                let start = syllable_offset;
                syllable_offset =
                    syllable_offset.saturating_add(reading.split_ascii_whitespace().count());
                SyllableSpan {
                    start,
                    end: syllable_offset,
                }
            })
            .collect();
        Self {
            stable_id: candidate.stable_id,
            text: candidate.term.clone(),
            normalized_pinyin: candidate.pinyin.clone(),
            terms: candidate.terms.clone(),
            term_pinyin: candidate.term_pinyin.clone(),
            term_syllable_spans,
            lexical_covered_syllables: candidate.lexical_coverage.covered_syllables,
            total_syllables: candidate.lexical_coverage.total_syllables,
            correction: correction.clone(),
            base_score: candidate.weight,
            base_log_score: candidate.base_log_score(),
            score_kind: candidate.score_kind,
            consumed_input_bytes,
            generation_rank,
            decoder_rank,
            product_rank: None,
        }
    }

    #[must_use]
    pub fn word_boundary_after(&self) -> Vec<bool> {
        let mut boundaries = vec![false; self.total_syllables];
        for span in &self.term_syllable_spans {
            if let Some(boundary) = span.end.checked_sub(1)
                && let Some(value) = boundaries.get_mut(boundary)
            {
                *value = true;
            }
        }
        boundaries
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CandidateRecallLedger {
    raw_pinyin: String,
    decoder_recall_budget: usize,
    default_correction: CandidateCorrectionPath,
    paths: Vec<StructuredCandidatePath>,
}

impl CandidateRecallLedger {
    pub fn clear_product_ranks(&mut self) {
        for path in &mut self.paths {
            path.product_rank = None;
        }
    }
    #[must_use]
    pub fn from_decoder_candidates(
        raw_pinyin: &str,
        candidates: &[Candidate],
        consumed_input_bytes: usize,
        correction: CandidateCorrectionPath,
    ) -> Self {
        let mut ledger = Self {
            raw_pinyin: raw_pinyin.to_owned(),
            decoder_recall_budget: ACTIVE_DECODER_RECALL_BUDGET,
            default_correction: correction.clone(),
            paths: Vec::with_capacity(MAX_STRUCTURED_CANDIDATE_PATHS),
        };
        for (index, candidate) in candidates
            .iter()
            .take(ACTIVE_DECODER_RECALL_BUDGET)
            .enumerate()
        {
            ledger.insert_if_new(
                candidate,
                consumed_input_bytes,
                &correction,
                Some(index + 1),
            );
        }
        ledger
    }

    pub fn record_product_candidate(
        &mut self,
        candidate: &Candidate,
        consumed_input_bytes: usize,
        product_rank: usize,
    ) {
        for path in self
            .paths
            .iter_mut()
            .filter(|path| path.stable_id == candidate.stable_id)
        {
            path.product_rank = None;
        }
        if let Some(existing) = self.paths.iter_mut().find(|path| {
            path.stable_id == candidate.stable_id
                && path.normalized_pinyin == candidate.pinyin
                && path.terms == candidate.terms
                && path.term_pinyin == candidate.term_pinyin
                && path.consumed_input_bytes == consumed_input_bytes
        }) {
            existing.product_rank = Some(product_rank);
            existing.consumed_input_bytes = consumed_input_bytes;
            return;
        }
        if self.paths.len() == MAX_STRUCTURED_CANDIDATE_PATHS {
            return;
        }
        let correction = self.default_correction.clone();
        self.insert_if_new(candidate, consumed_input_bytes, &correction, None);
        if let Some(inserted) = self.paths.last_mut() {
            inserted.product_rank = Some(product_rank);
        }
    }

    /// Adds a path from another decode of the same keystroke (the literal row a repair keeps),
    /// counted as covering `consumed_input_bytes` of this ledger's input.
    pub fn adopt(&mut self, path: &StructuredCandidatePath, consumed_input_bytes: usize) {
        if self.paths.len() == MAX_STRUCTURED_CANDIDATE_PATHS
            || self.paths.iter().any(|existing| {
                existing.stable_id == path.stable_id
                    && existing.normalized_pinyin == path.normalized_pinyin
            })
        {
            return;
        }
        let mut adopted = path.clone();
        adopted.consumed_input_bytes = consumed_input_bytes;
        adopted.decoder_rank = None;
        self.paths.push(adopted);
    }

    /// Gives every path of `stable_id` its own correction: a row decoded under another correction
    /// than the resolution it was merged into must not be learned as typed.
    pub fn set_correction(&mut self, stable_id: u64, correction: &CandidateCorrectionPath) {
        for path in self
            .paths
            .iter_mut()
            .filter(|path| path.stable_id == stable_id)
        {
            path.correction = correction.clone();
        }
    }

    #[must_use]
    pub fn selected(&self, stable_id: u64) -> Option<&StructuredCandidatePath> {
        self.paths
            .iter()
            .filter(|path| path.stable_id == stable_id)
            .min_by_key(|path| {
                (
                    path.product_rank.unwrap_or(usize::MAX),
                    path.generation_rank,
                )
            })
    }

    #[must_use]
    pub const fn decoder_recall_budget(&self) -> usize {
        self.decoder_recall_budget
    }

    #[must_use]
    pub fn paths(&self) -> &[StructuredCandidatePath] {
        &self.paths
    }

    #[must_use]
    pub fn raw_pinyin(&self) -> &str {
        &self.raw_pinyin
    }

    pub fn structured_rank_request(
        &self,
        request_id: u64,
        left_context: &str,
        maximum_candidates: usize,
        deadline_ms: u16,
    ) -> Result<StructuredRankRequest, ModelApiError> {
        let mut surface_ids = std::collections::BTreeSet::new();
        let mut surface_texts = std::collections::BTreeSet::new();
        let candidates = self
            .paths
            .iter()
            // The model compares complete readings of this composition. Partial choice rows
            // have different input coverage and frequency scales, and cannot substitute for it.
            .filter(|path| path.consumed_input_bytes == self.raw_pinyin.len())
            .filter_map(|path| {
                StructuredRankCandidate::new(
                    CandidateId(path.stable_id),
                    path.text.clone(),
                    path.normalized_pinyin.clone(),
                    path.word_boundary_after(),
                    path.base_score,
                    path.generation_rank,
                    path.decoder_rank,
                    path.product_rank,
                    path.consumed_input_bytes,
                    path.lexical_covered_syllables,
                    path.total_syllables,
                    path.terms.len(),
                    correction_kind(&path.correction.kind),
                    path.correction.cost,
                    path.correction.count,
                )
                .ok()
            })
            // Preserve every path in the ledger; the current model protocol takes one row per
            // surface. Deduplicate only after path validation so a bad alternate cannot hide it.
            .filter(|candidate| {
                !surface_ids.contains(&candidate.stable_id())
                    && !surface_texts.contains(candidate.text())
                    && surface_ids.insert(candidate.stable_id())
                    && surface_texts.insert(candidate.text().to_owned())
            })
            // One unsupported alternate segmentation must not cancel every valid model path.
            .take(maximum_candidates.min(ime_model_api::MAX_STRUCTURED_CANDIDATES))
            .collect::<Vec<_>>();
        StructuredRankRequest::new(
            request_id,
            left_context,
            self.raw_pinyin.clone(),
            self.raw_pinyin.len(),
            candidates,
            deadline_ms,
        )
    }

    pub fn runtime_training_record(
        &self,
        request: &StructuredRankRequest,
        context_id: u64,
    ) -> serde_json::Value {
        let candidates = request.candidates().iter().map(|candidate| {
            let path = self.paths.iter().find(|path| path.generation_rank == candidate.generation_rank())
                .expect("model projection keeps an existing path identity");
            serde_json::json!({
                "stable_id": format!("{:016x}", candidate.stable_id().0),
                "text": candidate.text(), "normalized_pinyin": candidate.normalized_pinyin(),
                "terms": path.terms, "term_pinyin": path.term_pinyin,
                "word_boundary_after": candidate.word_boundary_after(), "base_score": candidate.base_score(),
                "base_log_score": path.base_log_score, "score_kind": format!("{:?}", path.score_kind),
                "generation_rank": candidate.generation_rank(), "decoder_rank": candidate.decoder_rank().unwrap_or(0),
                "product_rank": candidate.product_rank().unwrap_or(0), "consumed_input_bytes": candidate.consumed_input_bytes(),
                "lexical_covered_syllables": candidate.lexical_covered_syllables(), "total_syllables": candidate.total_syllables(),
                "term_count": candidate.term_count(), "correction_kind": path.correction.kind,
                "correction_cost": candidate.correction_cost(), "correction_count": candidate.correction_count()
            })
        }).collect::<Vec<_>>();
        serde_json::json!({"schema":"cnime-runtime-training-paths-v1", "context_id":context_id,
            "raw_pinyin":request.raw_pinyin(), "context":request.left_context(),
            "retained_path_count":self.paths.len(), "runtime_candidates":candidates})
    }

    fn insert_if_new(
        &mut self,
        candidate: &Candidate,
        consumed_input_bytes: usize,
        correction: &CandidateCorrectionPath,
        decoder_rank: Option<usize>,
    ) {
        if self.paths.len() == MAX_STRUCTURED_CANDIDATE_PATHS
            || self.paths.iter().any(|path| {
                path.stable_id == candidate.stable_id
                    && path.text == candidate.term
                    && path.normalized_pinyin == candidate.pinyin
                    && path.terms == candidate.terms
                    && path.term_pinyin == candidate.term_pinyin
                    && path.consumed_input_bytes == consumed_input_bytes
                    && path.correction == *correction
            })
        {
            return;
        }
        let generation_rank = self.paths.len() + 1;
        self.paths.push(StructuredCandidatePath::from_candidate(
            candidate,
            consumed_input_bytes,
            correction,
            generation_rank,
            decoder_rank,
        ));
    }
}

fn correction_kind(value: &str) -> StructuredCorrectionKind {
    match value {
        "keyboardneighbor" | "keyboard-neighbor" => StructuredCorrectionKind::KeyboardNeighbor,
        "transposedletters" | "transposition" => StructuredCorrectionKind::Transposition,
        "missingletter" | "missing-letter" => StructuredCorrectionKind::MissingLetter,
        "extraletter" | "extra-letter" => StructuredCorrectionKind::ExtraLetter,
        "fuzzyinitial" | "fuzzy-initial" => StructuredCorrectionKind::FuzzyInitial,
        "fuzzyfinal" | "fuzzy-final" => StructuredCorrectionKind::FuzzyFinal,
        _ => StructuredCorrectionKind::None,
    }
}

#[cfg(test)]
mod tests {
    use ime_lexicon::DecodedLexicalCoverage;

    use super::*;

    fn candidate(stable_id: u64, term: &str, terms: &[&str], readings: &[&str]) -> Candidate {
        Candidate {
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            stable_id,
            term: term.to_owned(),
            pinyin: readings.join(" "),
            weight: 3.0,
            source_role: ime_lexicon::LexiconLayerRole::Trusted,
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: readings
                    .iter()
                    .map(|reading| reading.split_ascii_whitespace().count())
                    .sum(),
                total_syllables: readings
                    .iter()
                    .map(|reading| reading.split_ascii_whitespace().count())
                    .sum(),
            },
            terms: terms.iter().map(|term| (*term).to_owned()).collect(),
            term_pinyin: readings
                .iter()
                .map(|reading| (*reading).to_owned())
                .collect(),
        }
    }

    #[test]
    fn primary_pool_preserves_alternative_paths_and_their_own_scores() {
        let mut split = candidate(
            1,
            "甲乙丙丁",
            &["甲", "乙丙", "丁"],
            &["jia", "yi bing", "ding"],
        );
        split.weight = 9.0;
        let mut lexical = candidate(
            1,
            "甲乙丙丁",
            &["甲乙", "丙", "丁"],
            &["jia yi", "bing", "ding"],
        );
        lexical.weight = 7.0;
        let mut invalid = split.clone();
        invalid.weight = f32::NAN;
        let input = vec![split.clone(), lexical.clone(), split.clone(), invalid];
        let paths = exact_primary_paths("jiayibingding", &input);
        assert_eq!(paths, vec![&split, &lexical]);
        assert_eq!(paths[0].weight, 9.0);
        assert_eq!(paths[1].weight, 7.0);
        assert!(exact_primary_paths("jiayibingdin", &input).is_empty());
    }

    #[test]
    fn structured_request_excludes_partials_and_skips_oversized_alternates() {
        let raw = "zhan".repeat(16);
        let invalid = candidate(1, &"啊".repeat(17), &["啊"; 17], &["a"; 17]);
        let first = candidate(2, &"战".repeat(16), &["战"; 16], &["zhan"; 16]);
        let second = candidate(3, &"站".repeat(16), &["站"; 16], &["zhan"; 16]);
        let mut ledger = CandidateRecallLedger::from_decoder_candidates(
            &raw,
            &[invalid, first, second],
            raw.len(),
            CandidateCorrectionPath {
                kind: "none".into(),
                cost: 0,
                count: 0,
            },
        );
        let partial = candidate(4, "战", &["战"], &["zhan"]);
        ledger.record_product_candidate(&partial, 4, 1);
        let request = ledger.structured_rank_request(1, "", 2, 45).unwrap();
        assert_eq!(request.candidates().len(), 2);
        assert_eq!(request.candidates()[0].stable_id().0, 2);
        assert_eq!(request.candidates()[1].stable_id().0, 3);
        assert_eq!(
            ledger.paths().len(),
            4,
            "diagnostic ledger must retain all paths"
        );
    }

    #[test]
    fn structured_path_preserves_word_boundaries_and_stage_ranks() {
        let decoded = candidate(1, "请细说", &["请", "细说"], &["qing", "xi shuo"]);
        let product_only = candidate(2, "清晰说", &["清晰", "说"], &["qing xi", "shuo"]);
        let mut ledger = CandidateRecallLedger::from_decoder_candidates(
            "qingxishuo",
            std::slice::from_ref(&decoded),
            10,
            CandidateCorrectionPath {
                kind: "none".to_owned(),
                cost: 0,
                count: 0,
            },
        );
        ledger.record_product_candidate(&decoded, 10, 1);
        ledger.record_product_candidate(&product_only, 10, 2);

        let decoded = ledger.selected(1).expect("decoded path");
        assert_eq!(
            decoded.term_syllable_spans[0],
            SyllableSpan { start: 0, end: 1 }
        );
        assert_eq!(
            decoded.term_syllable_spans[1],
            SyllableSpan { start: 1, end: 3 }
        );
        assert_eq!(decoded.decoder_rank, Some(1));
        assert_eq!(decoded.product_rank, Some(1));
        let product_only = ledger.selected(2).expect("product path");
        assert_eq!(product_only.decoder_rank, None);
        assert_eq!(product_only.generation_rank, 2);
        assert_eq!(product_only.product_rank, Some(2));
        let request = ledger
            .structured_rank_request(9, "请", 64, 45)
            .expect("structured request");
        assert_eq!(request.candidates().len(), 2);
        assert_eq!(
            request.candidates()[0].word_boundary_after(),
            [true, false, true]
        );
    }

    #[test]
    fn recall_ledger_is_bounded_and_deduplicated() {
        let candidates = (1..=ACTIVE_DECODER_RECALL_BUDGET as u64 + 4)
            .map(|stable_id| {
                candidate(
                    stable_id,
                    &format!("候选{stable_id}"),
                    &["候选"],
                    &["hou xuan"],
                )
            })
            .collect::<Vec<_>>();
        let ledger = CandidateRecallLedger::from_decoder_candidates(
            "houxuan",
            &candidates,
            7,
            CandidateCorrectionPath {
                kind: "none".to_owned(),
                cost: 0,
                count: 0,
            },
        );
        assert_eq!(ledger.paths().len(), ACTIVE_DECODER_RECALL_BUDGET);
        assert_eq!(ledger.decoder_recall_budget(), ACTIVE_DECODER_RECALL_BUDGET);
    }

    #[test]
    fn surface_paths_survive_until_model_projection_and_selection_uses_the_product_path() {
        let first = candidate(
            1,
            "来判断下",
            &["来", "判断", "下"],
            &["lai", "pan duan", "xia"],
        );
        let second = candidate(1, "来判断下", &["来判断", "下"], &["lai pan duan", "xia"]);
        let other = candidate(
            2,
            "来判断夏",
            &["来", "判断", "夏"],
            &["lai", "pan duan", "xia"],
        );
        let mut ledger = CandidateRecallLedger::from_decoder_candidates(
            "laipanduanxia",
            &[first, second.clone(), other],
            13,
            CandidateCorrectionPath {
                kind: "none".into(),
                cost: 0,
                count: 0,
            },
        );
        assert_eq!(ledger.paths().len(), 3);
        ledger.record_product_candidate(&second, 13, 1);
        assert_eq!(ledger.paths().len(), 3);
        assert_eq!(ledger.selected(1).unwrap().terms, ["来判断", "下"]);
        assert_eq!(ledger.selected(1).unwrap().decoder_rank, Some(2));
        let request = ledger.structured_rank_request(1, "", 64, 45).unwrap();
        assert_eq!(request.candidates().len(), 2);
        assert_eq!(request.candidates()[0].generation_rank(), 1);
        assert_eq!(request.candidates()[1].generation_rank(), 3);
        assert_eq!(
            request.candidates()[0].word_boundary_after(),
            [true, false, true, true]
        );
    }
}
