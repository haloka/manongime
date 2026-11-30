//! One accidentally repeated key (docs/132).
//!
//! A letter typed twice can leave the input impossible to split into pinyin (`haiishi`,
//! `qquderen`). The lexicon's own repair runs only up to 14 letters and its result skips the
//! decision layer, so it is ranked by dictionary weights alone. When deleting one repeated letter
//! makes the input split, the Host instead decodes that input exactly as if it had been typed
//! cleanly (the decision layer and the user's learning rank it) and maps the consumed bytes back
//! to what was typed.
//!
//! An input that already splits is left alone, even when a repeated a, o or e reads as an extra
//! 啊/哦/额: in continuous typing those particles are often meant (他啊总是这样), and the language
//! model cannot tell the two apart (docs/132).
//!
//! The comparison column (the reranking chain's list, docs/48) still describes the typed input
//! where the lexicon repairs it itself: only the primary list changes.

use ime_ipc_protocol::{
    DecodeCandidatePayload, DecodeCorrectionKind, DecodeResponsePayload, RerankPreviewPayload,
};
use ime_lexicon::Lexicon;

/// At most this many adjacent equal pairs are tried.
const MAX_PAIRS: usize = 4;

/// The vowels whose doubling the input can absorb as a syllable of its own (xue e sheng).
const VOWELS: &[u8] = b"aoe";

/// The first complete candidate of a decode: its text, its reading and the reading of each of its
/// dictionary words (aligned one-to-one, docs of `ime_lexicon::Candidate`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reading {
    pub(crate) text: String,
    pub(crate) pinyin: String,
    pub(crate) term_pinyin: Vec<String>,
}

/// Byte offsets of the syllable ends of `pinyin` when it spells exactly `raw`.
fn syllable_ends(raw: &str, pinyin: &str) -> Option<Vec<usize>> {
    let mut ends = Vec::new();
    let mut at = 0;
    for syllable in pinyin.split_ascii_whitespace() {
        if !raw.get(at..)?.starts_with(syllable) {
            return None;
        }
        at += syllable.len();
        ends.push(at);
    }
    (at == raw.len()).then_some(ends)
}

/// Rule B′ (docs/132): the typed input splits, but its first reads the second letter of a repeated
/// a, o or e as a syllable of its own (学额生 for xueesheng). The first such pair, as a rewrite to
/// decode; whether to keep it is `joins_a_word`'s call.
pub(crate) fn vowel_rewrite(raw: &str, first: &Reading) -> Option<Rewrite> {
    if !plain_letters(raw) {
        return None;
    }
    let ends = syllable_ends(raw, &first.pinyin)?;
    pairs(raw)
        .find(|&index| {
            VOWELS.contains(&raw.as_bytes()[index])
                && ends.contains(&index)
                && ends.contains(&(index + 1))
        })
        .map(|removed| {
            let mut corrected = raw.to_owned();
            corrected.remove(removed);
            Rewrite { corrected, removed }
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rewrite {
    pub(crate) corrected: String,
    /// Index in the typed input of the deleted letter, the second of the pair.
    pub(crate) removed: usize,
}

/// Index of the second letter of each adjacent equal pair, leftmost first. A pair that ends the
/// input is left alone: its second letter usually starts the next syllable (`zhongg`).
fn pairs(raw: &str) -> impl Iterator<Item = usize> + '_ {
    let bytes = raw.as_bytes();
    (1..bytes.len().saturating_sub(1))
        .filter(move |&index| bytes[index] == bytes[index - 1])
        .take(MAX_PAIRS)
}

fn plain_letters(raw: &str) -> bool {
    !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_lowercase())
}

fn splits(lexicon: &Lexicon, input: &str) -> bool {
    lexicon
        .segment(input, 1)
        .is_ok_and(|paths| !paths.is_empty())
}

/// The typed input does not split into pinyin and deleting one repeated letter makes it split.
/// When several deletions do, the one nearest the point where the typed input stops splitting.
pub(crate) fn rewrite(lexicon: &Lexicon, raw: &str) -> Option<Rewrite> {
    if !plain_letters(raw) || splits(lexicon, raw) {
        return None;
    }
    let stop = lexicon.exact_prefix_bytes(raw);
    pairs(raw)
        .filter_map(|removed| {
            let mut corrected = raw.to_owned();
            corrected.remove(removed);
            splits(lexicon, &corrected).then_some((removed, corrected))
        })
        .min_by_key(|(removed, _)| (removed.abs_diff(stop), *removed))
        .map(|(removed, corrected)| Rewrite { corrected, removed })
}

pub(crate) fn has_complete_candidate(response: &DecodeResponsePayload, input_bytes: usize) -> bool {
    response
        .candidates
        .iter()
        .any(|candidate| usize::from(candidate.consumed_input_bytes) == input_bytes)
}

/// Another decode's comparison list, each row placed in `shown` (one-based, zero when the shown
/// list does not have it), as the protocol checks.
pub(crate) fn rank_in(
    mut preview: RerankPreviewPayload,
    shown: &[DecodeCandidatePayload],
) -> RerankPreviewPayload {
    preview.primary_ranks = preview
        .candidates
        .iter()
        .map(|candidate| {
            shown
                .iter()
                .position(|row| row.stable_id == candidate.stable_id)
                .and_then(|index| u8::try_from(index + 1).ok())
                .unwrap_or(0)
        })
        .collect();
    preview
}

impl Rewrite {
    /// The repaired input's first keeps one dictionary word across the deleted letter: the
    /// deletion falls between two syllables of the same word (学|生 in 学生人数), not at a word
    /// boundary (他|总是, where 啊 is usually meant) nor inside a syllable (faan → fan).
    pub(crate) fn joins_a_word(&self, first: &Reading) -> bool {
        let Some(ends) = syllable_ends(&self.corrected, &first.pinyin) else {
            return false;
        };
        if !ends.contains(&self.removed) || first.term_pinyin.is_empty() {
            return false;
        }
        let mut start = 0;
        for term in &first.term_pinyin {
            let end = start
                + term
                    .split_ascii_whitespace()
                    .map(str::len)
                    .sum::<usize>();
            if start < self.removed && self.removed < end {
                return true;
            }
            start = end;
        }
        false
    }

    /// Byte count in the typed input of `bytes` of the repaired input: a span that reaches the
    /// deleted letter also covers it (it repeats the letter before it).
    fn typed_bytes(&self, bytes: u16) -> u16 {
        if usize::from(bytes) >= self.removed {
            bytes.saturating_add(1)
        } else {
            bytes
        }
    }

    /// Maps a decode of the repaired input back to the typed input. Without another correction
    /// the response reports this one; protocol v1 carries an extra letter as `MissingLetter`
    /// (the resolver does the same), with the typed span of the repaired syllable.
    pub(crate) fn map_back(&self, lexicon: &Lexicon, response: &mut DecodeResponsePayload) {
        response.consumed_input_bytes = self.typed_bytes(response.consumed_input_bytes);
        for candidate in &mut response.candidates {
            candidate.consumed_input_bytes = self.typed_bytes(candidate.consumed_input_bytes);
        }
        if let Some(preview) = response.rerank_preview.as_mut() {
            for candidate in &mut preview.candidates {
                candidate.consumed_input_bytes = self.typed_bytes(candidate.consumed_input_bytes);
            }
        }
        if response.correction != DecodeCorrectionKind::None {
            response.correction_start = self.typed_bytes(response.correction_start);
            response.correction_end = self.typed_bytes(response.correction_end);
            return;
        }
        let Some(path) = lexicon
            .segment(&self.corrected, 1)
            .ok()
            .and_then(|paths| paths.into_iter().next())
        else {
            return;
        };
        let mut start = 0;
        for syllable in path {
            let end = start + syllable.len();
            if self.removed <= end {
                response.correction = DecodeCorrectionKind::MissingLetter;
                response.correction_start = u16::try_from(start).unwrap_or(u16::MAX);
                response.correction_end = u16::try_from(end + 1).unwrap_or(u16::MAX);
                response.corrected_syllable = syllable;
                return;
            }
            start = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_skip_the_pair_that_ends_the_input() {
        assert_eq!(pairs("haiishi").collect::<Vec<_>>(), vec![3]);
        assert_eq!(pairs("zhongg").count(), 0);
        assert_eq!(pairs("aaa").collect::<Vec<_>>(), vec![1]);
        assert_eq!(pairs("qquderen").collect::<Vec<_>>(), vec![1]);
    }

    fn reading(text: &str, terms: &[&str]) -> Reading {
        Reading {
            text: text.into(),
            pinyin: terms.join(" "),
            term_pinyin: terms.iter().map(|term| (*term).to_owned()).collect(),
        }
    }

    #[test]
    fn a_vowel_read_as_its_own_syllable_is_tried_and_kept_only_inside_a_word() {
        let literal = reading("学额生人数", &["xue", "e", "sheng", "ren shu"]);
        let rewrite = vowel_rewrite("xueeshengrenshu", &literal).unwrap();
        assert_eq!(rewrite.corrected, "xueshengrenshu");
        assert!(rewrite.joins_a_word(&reading("学生人数", &["xue sheng", "ren shu"])));
        // 他啊总是这样: the deletion falls between two words, so the particle stays.
        let literal = reading("他啊总是这样", &["ta", "a", "zong shi", "zhe yang"]);
        let rewrite = vowel_rewrite("taazongshizheyang", &literal).unwrap();
        assert!(!rewrite.joins_a_word(&reading("他总是这样", &["ta", "zong shi", "zhe yang"])));
        // 答案 reads the second a as the start of an, not as a syllable of its own.
        assert_eq!(vowel_rewrite("daanshi", &reading("答案是", &["da an", "shi"])), None);
        // The pair that ends the input is never tried.
        assert_eq!(vowel_rewrite("haoo", &reading("好哦", &["hao", "o"])), None);
    }

    #[test]
    fn a_comparison_list_is_placed_in_the_shown_list_by_identity() {
        let row = |stable_id: u64, text: &str| DecodeCandidatePayload {
            stable_id,
            text: text.into(),
            score: 1.0,
            base_rank: 0,
            consumed_input_bytes: 14,
        };
        let preview = RerankPreviewPayload {
            candidates: vec![row(7, "我到处一份"), row(9, "我导出一份")],
            primary_ranks: vec![1, 2],
        };
        let shown = [row(9, "我导出一份"), row(3, "我导出")];
        assert_eq!(rank_in(preview, &shown).primary_ranks, vec![0, 1]);
    }

    #[test]
    fn typed_bytes_cover_the_deleted_letter_once_reached() {
        let rewrite = Rewrite {
            corrected: "haishi".into(),
            removed: 3,
        };
        assert_eq!(rewrite.typed_bytes(2), 2);
        assert_eq!(rewrite.typed_bytes(3), 4);
        assert_eq!(rewrite.typed_bytes(6), 7);
    }
}
