//! Desktop runtime loader, test ablation flags, and L4 slang filtering facade for `CNIMESC1`.
//!
//! Pure filtering helpers accept `Option<&SpokenCollocationsIndex>`. Under `#[cfg(test)]`,
//! [`with_test_index`] provides a `thread_local!` override so parallel `--test-threads=4`
//! unit tests run with full isolation and zero global `OnceLock` contention (`SA-P2-06`).

use std::io;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

pub use ime_engine::spoken_collocations::{
    PHRASE_FLAG_ALLOW_STAGE1_RECALL, PHRASE_FLAG_SUBSTR_SLANG_GUARD, RegisterTier, SeparableVoHit,
    SeparableVoSourceRecord, SpokenCollocationScorer, SpokenCollocationsIndex, SpokenPhraseHit,
    SpokenPhraseSourceRecord,
};

/// `CNIME_TEST_SPOKEN_COLLOCATIONS_OFF=1` on an isolated test endpoint: disables the L3/L4
/// spoken-collocations layer for exact Phase 1 vs Phase 2 ablation (`G4e`).
pub static SPOKEN_COLLOCATIONS_OFF: AtomicBool = AtomicBool::new(false);

/// `CNIME_TEST_SPOKEN_RECALL_OFF=1` on an isolated test endpoint: disables Stage-1 recall
/// inside `CNIMESC1` while retaining L3 scoring and L4 filtering.
pub static SPOKEN_RECALL_OFF: AtomicBool = AtomicBool::new(false);

static INDEX: OnceLock<SpokenCollocationsIndex> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static TEST_INDEX_OVERRIDE: std::cell::RefCell<Option<std::sync::Arc<SpokenCollocationsIndex>>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs `f` with a thread-local `SpokenCollocationsIndex` override (test-only, RAII restored).
#[cfg(test)]
pub fn with_test_index<R>(
    index: std::sync::Arc<SpokenCollocationsIndex>,
    f: impl FnOnce() -> R,
) -> R {
    struct RestoreGuard(Option<std::sync::Arc<SpokenCollocationsIndex>>);
    impl Drop for RestoreGuard {
        fn drop(&mut self) {
            TEST_INDEX_OVERRIDE.with(|cell| {
                *cell.borrow_mut() = self.0.take();
            });
        }
    }
    let prev = TEST_INDEX_OVERRIDE.with(|cell| cell.borrow_mut().replace(index));
    let _guard = RestoreGuard(prev);
    f()
}

pub fn initialize_from_path(path: &Path) -> io::Result<()> {
    if INDEX.get().is_some() {
        return Ok(());
    }
    let loaded = SpokenCollocationsIndex::load_from_path(path)?;
    let _ = INDEX.set(loaded);
    Ok(())
}

#[cfg(any(test, feature = "test-fixtures"))]
pub fn initialize_test_fixture() {
    let _ = INDEX.get_or_init(|| {
        SpokenCollocationsIndex::from_synthetic_records(
            &[
                SpokenPhraseSourceRecord {
                    reading: "shuai guo".into(),
                    surface: "甩锅".into(),
                    register_tier: RegisterTier::ColloquialInformal,
                    flags: PHRASE_FLAG_ALLOW_STAGE1_RECALL,
                    llr_q20: 36,
                },
                SpokenPhraseSourceRecord {
                    reading: "cao dan".into(),
                    surface: "操蛋".into(),
                    register_tier: RegisterTier::BluntEmotionalSlang,
                    flags: PHRASE_FLAG_SUBSTR_SLANG_GUARD,
                    llr_q20: 0,
                },
            ],
            &[SeparableVoSourceRecord {
                v_char: '帮',
                o_char: '忙',
                v_syl: "bang".into(),
                o_syl: "mang".into(),
                max_gap_syls: 4,
                register_tier: RegisterTier::Neutral,
                pmi_centinats: 150,
            }],
        )
        .expect("valid synthetic CNIMESC1 test fixture")
    });
}

#[must_use]
pub fn try_global_index() -> Option<&'static SpokenCollocationsIndex> {
    if SPOKEN_COLLOCATIONS_OFF.load(Ordering::Relaxed) {
        return None;
    }
    INDEX.get()
}

/// Pure L4 check against an explicitly provided index (zero global state).
#[must_use]
pub fn is_blunt_slang_blocked_in(index: Option<&SpokenCollocationsIndex>, text: &str) -> bool {
    index.is_some_and(|idx| idx.is_blunt_emotional_slang_blocked(text))
}

/// L4 guard checking the active index (respecting `#[cfg(test)]` `with_test_index` override).
#[must_use]
pub fn is_blunt_slang_blocked(text: &str) -> bool {
    if SPOKEN_COLLOCATIONS_OFF.load(Ordering::Relaxed) {
        return false;
    }
    #[cfg(test)]
    if let Some(res) = TEST_INDEX_OVERRIDE.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|idx| idx.is_blunt_emotional_slang_blocked(text))
    }) {
        return res;
    }
    is_blunt_slang_blocked_in(try_global_index(), text)
}

/// Pure L4 filter helper for any slice/Vec of candidate-like items.
pub fn retain_non_slang_in<T>(
    index: Option<&SpokenCollocationsIndex>,
    items: &mut Vec<T>,
    mut text_of: impl FnMut(&T) -> &str,
) {
    let Some(idx) = index else {
        return;
    };
    items.retain(|item| !idx.is_blunt_emotional_slang_blocked(text_of(item)));
}

/// Scorer wrapper passed into `ime_engine::EngineRequest.spoken_collocations`.
pub struct GlobalSpokenScorer {
    #[cfg(test)]
    override_index: Option<std::sync::Arc<SpokenCollocationsIndex>>,
    global_index: Option<&'static SpokenCollocationsIndex>,
    allow_recall: bool,
}

impl GlobalSpokenScorer {
    #[must_use]
    fn active_index(&self) -> Option<&SpokenCollocationsIndex> {
        #[cfg(test)]
        if let Some(ref idx) = self.override_index {
            return Some(idx.as_ref());
        }
        self.global_index
    }
}

#[must_use]
pub fn try_global_scorer() -> Option<GlobalSpokenScorer> {
    if SPOKEN_COLLOCATIONS_OFF.load(Ordering::Relaxed) {
        return None;
    }
    let allow_recall = !SPOKEN_RECALL_OFF.load(Ordering::Relaxed);
    #[cfg(test)]
    {
        let override_index = TEST_INDEX_OVERRIDE.with(|cell| cell.borrow().clone());
        if override_index.is_some() {
            return Some(GlobalSpokenScorer {
                override_index,
                global_index: None,
                allow_recall,
            });
        }
    }
    let global_index = INDEX.get()?;
    Some(GlobalSpokenScorer {
        #[cfg(test)]
        override_index: None,
        global_index: Some(global_index),
        allow_recall,
    })
}

impl SpokenCollocationScorer for GlobalSpokenScorer {
    fn has_reading(&self, reading_space_sep: &str) -> bool {
        self.active_index()
            .is_some_and(|idx| idx.has_reading(reading_space_sep))
    }

    fn has_any_vo_pair(&self, syls: &[&str]) -> bool {
        self.active_index()
            .is_some_and(|idx| idx.has_any_vo_pair(syls))
    }

    fn collect_vo_pairs_for_syls(
        &self,
        syls: &[&str],
        out: &mut Vec<(usize, usize, SeparableVoHit)>,
    ) {
        if let Some(idx) = self.active_index() {
            idx.collect_vo_pairs_for_syls(syls, out);
        } else {
            out.clear();
        }
    }

    fn phrase_llr_bonus(&self, reading_space_sep: &str, surface: &str) -> (f32, RegisterTier) {
        self.active_index()
            .map_or((0.0, RegisterTier::Neutral), |idx| {
                idx.phrase_llr_bonus(reading_space_sep, surface)
            })
    }

    fn phrase_record(&self, reading_space_sep: &str, surface: &str) -> Option<SpokenPhraseHit<'_>> {
        self.active_index()
            .and_then(|idx| idx.phrase_record(reading_space_sep, surface))
    }

    fn lookup_recall_phrases<'a>(
        &'a self,
        reading_space_sep: &str,
        out: &mut Vec<SpokenPhraseHit<'a>>,
    ) {
        if let Some(idx) = self.active_index() {
            idx.lookup_recall_phrases(reading_space_sep, out);
        } else {
            out.clear();
        }
    }

    fn lookup_vo_skip_pairs(&self, v_syl: &str, o_syl: &str, out: &mut Vec<SeparableVoHit>) {
        if let Some(idx) = self.active_index() {
            idx.lookup_vo_skip_pairs(v_syl, o_syl, out);
        } else {
            out.clear();
        }
    }

    fn separable_vo_skip_bonus(&self, terms: &[String], term_pinyin: &[String]) -> f32 {
        self.active_index()
            .map_or(0.0, |idx| idx.separable_vo_skip_bonus(terms, term_pinyin))
    }

    fn separable_vo_skip_bonus_and_anchors(
        &self,
        terms: &[String],
        term_pinyin: &[String],
    ) -> ime_engine::spoken_collocations::SeparableVoMatch {
        self.active_index().map_or_else(
            ime_engine::spoken_collocations::SeparableVoMatch::default,
            |idx| idx.separable_vo_skip_bonus_and_anchors(terms, term_pinyin),
        )
    }

    fn is_blunt_emotional_slang_blocked(&self, text: &str) -> bool {
        self.active_index()
            .is_some_and(|idx| idx.is_blunt_emotional_slang_blocked(text))
    }

    fn allows_stage1_recall(&self) -> bool {
        self.allow_recall
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn thread_local_test_index_isolates_parallel_l4_checks() {
        let idx_a = Arc::new(
            SpokenCollocationsIndex::from_synthetic_records(
                &[SpokenPhraseSourceRecord {
                    reading: "cao dan".into(),
                    surface: "操蛋".into(),
                    register_tier: RegisterTier::BluntEmotionalSlang,
                    flags: PHRASE_FLAG_SUBSTR_SLANG_GUARD,
                    llr_q20: 0,
                }],
                &[],
            )
            .unwrap(),
        );
        let idx_b = Arc::new(
            SpokenCollocationsIndex::from_synthetic_records(
                &[SpokenPhraseSourceRecord {
                    reading: "che dan".into(),
                    surface: "扯淡".into(),
                    register_tier: RegisterTier::BluntEmotionalSlang,
                    flags: PHRASE_FLAG_SUBSTR_SLANG_GUARD,
                    llr_q20: 0,
                }],
                &[],
            )
            .unwrap(),
        );
        with_test_index(idx_a, || {
            assert!(is_blunt_slang_blocked("操蛋"));
            assert!(!is_blunt_slang_blocked("扯淡"));
            with_test_index(idx_b, || {
                assert!(is_blunt_slang_blocked("扯淡"));
                assert!(!is_blunt_slang_blocked("操蛋"));
            });
            assert!(is_blunt_slang_blocked("操蛋"));
        });
    }

    #[test]
    fn real_cnime_spoken_collocations_bin_loads_cleanly_when_present() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/lexicon/cnime-spoken-collocations.bin");
        if !path.is_file() {
            return;
        }
        let idx = SpokenCollocationsIndex::load_from_path(&path)
            .expect("cnime-spoken-collocations.bin must parse cleanly under CNIMESC1 v1");
        assert!(idx.syllable_count() > 0);
        assert!(idx.phrase_count() > 0);
        assert!(idx.vo_skip_count() > 0);
    }
}
