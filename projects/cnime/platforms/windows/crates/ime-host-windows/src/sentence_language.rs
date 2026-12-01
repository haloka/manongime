use std::sync::Arc;

use ime_lexicon::WordTransitionModel;

/// Lock-free completion adapter backed by `WordAssociations` (Phase 1: decoupled from retired nextword runtime).
pub(super) struct SentenceLanguageModel {
    associations: Option<Arc<super::word_associations::WordAssociations>>,
}

impl SentenceLanguageModel {
    pub fn with_associations(
        associations: Option<Arc<super::word_associations::WordAssociations>>,
    ) -> Self {
        Self { associations }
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
    fn bonus(&self, _previous: &str, _next: &str) -> f32 {
        0.0
    }
}
