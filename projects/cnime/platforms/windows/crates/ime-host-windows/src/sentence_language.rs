use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use cnime_phrase_index::batch::ProductNextwordRuntime;
use ime_lexicon::WordTransitionModel;

const CACHE_ENTRIES: usize = 1024;
const MAX_WORD_CHARS: usize = 8;
const TRANSITION_SCALE: f32 = 18.0;

/// Data-backed composition-internal transitions. No editor context, candidate target,
/// personal feedback or structured-model rerank is consumed by this adapter.
pub(super) struct SentenceLanguageModel {
    runtime: Arc<ProductNextwordRuntime>,
    cache: Mutex<TransitionCache>,
    associations: Option<Arc<super::word_associations::WordAssociations>>,
}

#[derive(Default)]
struct TransitionCache {
    scores: HashMap<String, HashMap<String, f32>>,
    order: VecDeque<String>,
}

impl SentenceLanguageModel {
    pub fn with_associations(
        runtime: Arc<ProductNextwordRuntime>,
        associations: Option<Arc<super::word_associations::WordAssociations>>,
    ) -> Self {
        Self {
            runtime,
            cache: Mutex::new(TransitionCache::default()),
            associations,
        }
    }
}

impl WordTransitionModel for SentenceLanguageModel {
    fn supports_completion(&self) -> bool {
        self.associations.is_some()
    }
    fn completion_bonus(&self, previous: &str, next: &str) -> f32 {
        self.associations
            .as_ref()
            .map_or(0.0, |model| model.bonus(previous, next))
    }
    fn minimum_input_bytes(&self) -> usize {
        22
    }
    fn bonus(&self, previous: &str, next: &str) -> f32 {
        // High-frequency function words are not positive evidence for a content-word
        // boundary (e.g. almost any noun can be followed by a copula in some document).
        if matches!(
            next,
            "的" | "了"
                | "是"
                | "和"
                | "与"
                | "及"
                | "或"
                | "也"
                | "都"
                | "在"
                | "有"
                | "就"
                | "而"
                | "等"
                | "个"
                | "之"
        ) {
            return 0.0;
        }
        if !(2..=MAX_WORD_CHARS).contains(&previous.chars().count()) || next.chars().count() != 1 {
            return 0.0;
        }
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(scores) = cache.scores.get(previous) {
            return scores.get(next).copied().unwrap_or(0.0);
        }
        let mut scores = HashMap::<String, f32>::new();
        if let Ok(predictions) = self.runtime.continuation_scores(&[previous.to_owned()]) {
            for prediction in predictions {
                if !prediction.heuristic_score.is_finite() {
                    continue;
                }
                let score = (prediction.heuristic_score as f32 * TRANSITION_SCALE).clamp(0.0, 3.0);
                scores
                    .entry(prediction.term)
                    .and_modify(|value| *value = value.max(score))
                    .or_insert(score);
            }
        }
        let result = scores.get(next).copied().unwrap_or(0.0);
        if cache.scores.len() == CACHE_ENTRIES {
            if let Some(oldest) = cache.order.pop_front() {
                cache.scores.remove(&oldest);
            }
        }
        cache.order.push_back(previous.to_owned());
        cache.scores.insert(previous.to_owned(), scores);
        result
    }
}
