//! Non-locking CC0 Wikidata residual proper-name supplement layer (`CNIMEWN1`).
//!
//! Inserts high-pageview simplified Chinese Wikidata proper names absent from `system.lexicon`
//! onto Page 1 without overriding strong literal/personal/model #1 winners, and rescues
//! 3+ syllable weak fragmented `Decoded` Top-1s under strict fluency gating.

use crate::primary_personalization::Promotion;
use crate::product_candidates::ProductDecodeCandidate;
use crate::standalone_characters::context_has_han_tail;
use ime_ipc_protocol::DecodeResolutionKind;
use ime_lexicon::{
    Candidate, CandidateResolutionKind, CandidateScoreKind, DecodedLexicalCoverage,
    LexiconLayerRole, stable_candidate_id,
};
use std::error::Error;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;

/// `CNIME_TEST_WORLD_NAMES_OFF` on an isolated test endpoint: disables the residual proper-name layer.
pub static WORLD_NAMES_OFF: AtomicBool = AtomicBool::new(false);
/// `CNIME_TEST_WORLD_NAMES_TOP1_OFF` on an isolated test endpoint: disables guarded Top-1 promotion
/// while retaining Page-1 recall insertion.
pub static WORLD_NAMES_TOP1_OFF: AtomicBool = AtomicBool::new(false);

const MAGIC: &[u8; 8] = b"CNIMEWN1";
const VERSION: u32 = 1;
const HEADER_LEN: usize = 32;
const KEY_RECORD_LEN: usize = 12;
const ENTRY_RECORD_LEN: usize = 16;

const MIN_PROMOTE_VIEWS: u32 = 2_000;
const MIN_REPLACE_THIRD_VIEWS: u32 = 5_000;
/// Any insertion, first or second page (the layer keeps names from 300 monthly views).
const MIN_INSERT_VIEWS: u32 = 1_000;
const MIN_EXACT_2SYL_INSERT_VIEWS: u32 = 10_000;
const MIN_EXACT_3PLUS_INSERT_VIEWS: u32 = 5_000;
const WORLD_NAME_CONTEXT_MARGIN: f64 = 2.5;
const WORLD_NAME_WEAK_TOP1_LP_PER_CHAR: f64 = -4.3;
const WORLD_NAME_NOCTX_FLOOR_OFFSET: f64 = 1.5;

static INDEX: OnceLock<WorldNamesIndex> = OnceLock::new();

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorldNameEntry<'a> {
    pub term: &'a str,
    pub pinyin: &'a str,
    pub views: u32,
}

#[derive(Clone, Copy)]
struct KeyRecord {
    raw_off: usize,
    raw_len: usize,
    count: usize,
    first: usize,
}

#[derive(Clone, Copy)]
struct EntryRecord {
    term_off: usize,
    term_len: usize,
    pinyin_off: usize,
    pinyin_len: usize,
    views: u32,
}

pub struct WorldNamesIndex {
    bytes: Vec<u8>,
    blob_off: usize,
    key_count: usize,
}

fn read_u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

impl WorldNamesIndex {
    pub fn from_bytes(bytes: Vec<u8>) -> Option<Self> {
        if bytes.len() < HEADER_LEN || bytes.get(..8)? != MAGIC {
            return None;
        }
        let version = read_u32_le(&bytes, 8)?;
        let key_count = usize::try_from(read_u32_le(&bytes, 12)?).ok()?;
        let entry_count = usize::try_from(read_u32_le(&bytes, 16)?).ok()?;
        let blob_off = usize::try_from(read_u32_le(&bytes, 20)?).ok()?;
        let stored_crc = read_u32_le(&bytes, 24)?;
        let reserved = read_u32_le(&bytes, 28)?;
        if version != VERSION || reserved != 0 {
            return None;
        }
        let expected_blob_off = HEADER_LEN
            .checked_add(key_count.checked_mul(KEY_RECORD_LEN)?)?
            .checked_add(entry_count.checked_mul(ENTRY_RECORD_LEN)?)?;
        if blob_off != expected_blob_off || blob_off > bytes.len() {
            return None;
        }
        if crc32_ieee(&bytes[HEADER_LEN..]) != stored_crc {
            return None;
        }
        let blob = &bytes[blob_off..];
        let mut prev_key: Option<&str> = None;
        let mut running_entry = 0_usize;
        for idx in 0..key_count {
            let rec = Self::read_key_record(&bytes, idx)?;
            if rec.count == 0 || rec.first != running_entry {
                return None;
            }
            let key_bytes = blob.get(rec.raw_off..rec.raw_off.checked_add(rec.raw_len)?)?;
            let key = std::str::from_utf8(key_bytes).ok()?;
            if prev_key.is_some_and(|prev| prev >= key) {
                return None;
            }
            prev_key = Some(key);
            running_entry = running_entry.checked_add(rec.count)?;
        }
        if running_entry != entry_count {
            return None;
        }
        for idx in 0..entry_count {
            let rec = Self::read_entry_record(&bytes, blob_off, key_count, idx)?;
            let term_bytes = blob.get(rec.term_off..rec.term_off.checked_add(rec.term_len)?)?;
            let py_bytes = blob.get(rec.pinyin_off..rec.pinyin_off.checked_add(rec.pinyin_len)?)?;
            let term = std::str::from_utf8(term_bytes).ok()?;
            let py = std::str::from_utf8(py_bytes).ok()?;
            if term.is_empty() || py.is_empty() {
                return None;
            }
        }
        Some(Self {
            bytes,
            blob_off,
            key_count,
        })
    }

    pub fn load_from_path(path: &Path) -> Result<Self, Box<dyn Error>> {
        let bytes = std::fs::read(path)
            .map_err(|error| format!("failed to read world names layer {}: {error}", path.display()))?;
        Self::from_bytes(bytes)
            .ok_or_else(|| format!("invalid world names layer {}", path.display()).into())
    }

    fn read_key_record(bytes: &[u8], idx: usize) -> Option<KeyRecord> {
        let base = HEADER_LEN + idx * KEY_RECORD_LEN;
        Some(KeyRecord {
            raw_off: usize::try_from(read_u32_le(bytes, base)?).ok()?,
            raw_len: usize::from(read_u16_le(bytes, base + 4)?),
            count: usize::from(read_u16_le(bytes, base + 6)?),
            first: usize::try_from(read_u32_le(bytes, base + 8)?).ok()?,
        })
    }

    fn read_entry_record(
        bytes: &[u8],
        _blob_off: usize,
        key_count: usize,
        idx: usize,
    ) -> Option<EntryRecord> {
        let base = HEADER_LEN + key_count * KEY_RECORD_LEN + idx * ENTRY_RECORD_LEN;
        Some(EntryRecord {
            term_off: usize::try_from(read_u32_le(bytes, base)?).ok()?,
            term_len: usize::from(read_u16_le(bytes, base + 4)?),
            pinyin_off: usize::try_from(read_u32_le(bytes, base + 6)?).ok()?,
            pinyin_len: usize::from(read_u16_le(bytes, base + 10)?),
            views: read_u32_le(bytes, base + 12)?,
        })
    }

    pub fn lookup(&self, raw_key: &str) -> Vec<WorldNameEntry<'_>> {
        if self.key_count == 0 {
            return Vec::new();
        }
        let blob = &self.bytes[self.blob_off..];
        let mut lo = 0_usize;
        let mut hi = self.key_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let Some(rec) = Self::read_key_record(&self.bytes, mid) else {
                return Vec::new();
            };
            let key = &blob[rec.raw_off..rec.raw_off + rec.raw_len];
            match key.cmp(raw_key.as_bytes()) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let mut out = Vec::with_capacity(rec.count);
                    for entry_idx in rec.first..rec.first + rec.count {
                        let Some(e) = Self::read_entry_record(
                            &self.bytes,
                            self.blob_off,
                            self.key_count,
                            entry_idx,
                        ) else {
                            return Vec::new();
                        };
                        let term =
                            std::str::from_utf8(&blob[e.term_off..e.term_off + e.term_len])
                                .unwrap_or_default();
                        let pinyin =
                            std::str::from_utf8(&blob[e.pinyin_off..e.pinyin_off + e.pinyin_len])
                                .unwrap_or_default();
                        out.push(WorldNameEntry {
                            term,
                            pinyin,
                            views: e.views,
                        });
                    }
                    return out;
                }
            }
        }
        Vec::new()
    }
}

pub fn initialize_from_path(path: &Path) -> Result<(), Box<dyn Error>> {
    let index = WorldNamesIndex::load_from_path(path)?;
    if INDEX.get().is_none() {
        let _ = INDEX.set(index);
    }
    Ok(())
}

#[cfg(any(test, feature = "test-fixtures"))]
pub fn initialize_test_fixture() {
    let _ = INDEX.get_or_init(|| {
        let mut header = Vec::with_capacity(HEADER_LEN);
        header.extend_from_slice(MAGIC);
        header.extend_from_slice(&VERSION.to_le_bytes());
        header.extend_from_slice(&0_u32.to_le_bytes());
        header.extend_from_slice(&0_u32.to_le_bytes());
        header.extend_from_slice(&(HEADER_LEN as u32).to_le_bytes());
        header.extend_from_slice(&crc32_ieee(&[]).to_le_bytes());
        header.extend_from_slice(&0_u32.to_le_bytes());
        WorldNamesIndex::from_bytes(header).expect("valid empty test world names fixture")
    });
}

pub fn try_global_index() -> Option<&'static WorldNamesIndex> {
    INDEX.get()
}

pub fn global_index() -> &'static WorldNamesIndex {
    INDEX
        .get()
        .expect("world names index must be initialized from engine-current.json")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApplyOutcome {
    None,
    Inserted,
    Promoted,
}

fn entry_weight(views: u32) -> f32 {
    (views.max(1) as f32).ln().clamp(5.0, 14.0)
}

/// Adds one supplement name to the list without taking a first that the user's own choices or
/// the decision layer hold, and without deleting rows.
///
/// - A name becomes the first only when the user chose it before, or when the first is a weak
///   composed reading the character model can judge and the name reads clearly better. A first
///   the user chose (personal word, learned choice, contextual correction: `learned`) keeps its
///   place, so correcting back to it sticks (docs/155 review).
/// - Otherwise a name of an uncovered reading (`Decoded`) joins the first page after the leading
///   complete rows, and a name sharing its reading with a dictionary word (`Exact`: 因为 for
///   殷玮) waits at the start of the second page, where it is reachable without crowding the
///   first page of an everyday word.
/// - Complete rows pushed past three on the first page move to the start of the second page:
///   the composed alternatives docs/146 keeps there and the user's own words stay reachable.
pub type WorldNameLanguageScorer<'a> = &'a mut dyn FnMut(&str, &str) -> (f64, bool);

#[allow(clippy::too_many_arguments)]
pub fn apply(
    index: &WorldNamesIndex,
    raw_pinyin: &str,
    context: &str,
    baseline_kind: CandidateResolutionKind,
    resolution_kind: DecodeResolutionKind,
    correction_count: usize,
    decision_locked: bool,
    primary_promotion: Promotion,
    learned: impl Fn(&Candidate) -> bool,
    language_scorer: Option<WorldNameLanguageScorer<'_>>,
    product_limit: usize,
    page_size: usize,
    primary: &mut Vec<ProductDecodeCandidate>,
) -> ApplyOutcome {
    apply_with_enabled(
        !WORLD_NAMES_OFF.load(std::sync::atomic::Ordering::Relaxed),
        index,
        raw_pinyin,
        context,
        baseline_kind,
        resolution_kind,
        correction_count,
        decision_locked,
        primary_promotion,
        learned,
        language_scorer,
        product_limit,
        page_size,
        primary,
    )
}

#[allow(clippy::too_many_arguments)]
fn apply_with_enabled(
    enabled: bool,
    index: &WorldNamesIndex,
    raw_pinyin: &str,
    context: &str,
    baseline_kind: CandidateResolutionKind,
    resolution_kind: DecodeResolutionKind,
    correction_count: usize,
    decision_locked: bool,
    primary_promotion: Promotion,
    learned: impl Fn(&Candidate) -> bool,
    mut language_scorer: Option<WorldNameLanguageScorer<'_>>,
    product_limit: usize,
    page_size: usize,
    primary: &mut Vec<ProductDecodeCandidate>,
) -> ApplyOutcome {
    if !enabled
        || correction_count != 0
        || !matches!(
            resolution_kind,
            DecodeResolutionKind::Decoded | DecodeResolutionKind::Exact
        )
        || raw_pinyin.is_empty()
        || product_limit == 0
    {
        return ApplyOutcome::None;
    }

    let compact_raw: std::borrow::Cow<'_, str> =
        if raw_pinyin.bytes().all(|b| b.is_ascii_lowercase()) {
            std::borrow::Cow::Borrowed(raw_pinyin)
        } else if !raw_pinyin.starts_with('\'')
            && raw_pinyin
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'\'')
        {
            std::borrow::Cow::Owned(
                raw_pinyin
                    .bytes()
                    .filter(|b| b.is_ascii_lowercase())
                    .map(char::from)
                    .collect(),
            )
        } else {
            return ApplyOutcome::None;
        };
    if compact_raw.is_empty() {
        return ApplyOutcome::None;
    }

    let entries = index.lookup(&compact_raw);
    let Some(entry) = entries.into_iter().find(|e| {
        ime_lexicon::pinyin_matches_raw_input(e.pinyin, raw_pinyin)
            && !primary.iter().any(|c| c.candidate.term == e.term)
    }) else {
        return ApplyOutcome::None;
    };

    let n_syl = entry.pinyin.split_ascii_whitespace().count();
    let cand = ProductDecodeCandidate {
        candidate: Candidate {
            stable_id: stable_candidate_id(entry.term, entry.pinyin),
            term: entry.term.to_owned(),
            pinyin: entry.pinyin.to_owned(),
            weight: entry_weight(entry.views),
            score_kind: CandidateScoreKind::LexiconFrequency,
            source_role: LexiconLayerRole::RecallOnly,
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: n_syl,
                total_syllables: n_syl,
            },
            terms: vec![entry.term.to_owned()],
            term_pinyin: vec![entry.pinyin.to_owned()],
        },
        consumed_input_bytes: raw_pinyin.len(),
        subtitle: None,
    };

    let raw_len = raw_pinyin.len();
    let first_is_complete = primary
        .first()
        .is_some_and(|first| first.consumed_input_bytes == raw_len);
    let first_is_learned = primary.first().is_some_and(|first| learned(&first.candidate));
    if !WORLD_NAMES_TOP1_OFF.load(std::sync::atomic::Ordering::Relaxed)
        && baseline_kind == CandidateResolutionKind::Decoded
        && !decision_locked
        && primary_promotion == Promotion::None
        && first_is_complete
        && !first_is_learned
    {
        let promotes = learned(&cand.candidate)
            || (n_syl >= 3
                && primary[0].candidate.terms.len() >= 2
                && entry.views >= MIN_PROMOTE_VIEWS
                && language_scorer.as_deref_mut().is_some_and(|scorer| {
                    let (top0_lp, top0_unk) = scorer(context, &primary[0].candidate.term);
                    let (name_lp, name_unk) = scorer(context, entry.term);
                    // A first the model cannot score is no weaker for it (character_language.rs).
                    if name_unk || top0_unk {
                        return false;
                    }
                    let top0_chars = primary[0].candidate.term.chars().count().max(1) as f64;
                    if context_has_han_tail(context) {
                        name_lp - top0_lp >= WORLD_NAME_CONTEXT_MARGIN
                    } else {
                        top0_lp / top0_chars <= WORLD_NAME_WEAK_TOP1_LP_PER_CHAR
                            && name_lp >= top0_lp - WORLD_NAME_NOCTX_FLOOR_OFFSET
                    }
                }));
        if promotes {
            primary.insert(0, cand);
            keep_first_page_complete_rows(primary, raw_len, 3, page_size);
            primary.truncate(product_limit);
            return ApplyOutcome::Promoted;
        }
    }

    // Insertion never makes a name the first.
    if !first_is_complete || entry.views < MIN_INSERT_VIEWS {
        return ApplyOutcome::None;
    }
    let complete_count = primary
        .iter()
        .take_while(|c| c.consumed_input_bytes == raw_len)
        .count();
    match baseline_kind {
        CandidateResolutionKind::Decoded => {
            if complete_count < 3 && complete_count < product_limit {
                primary.insert(complete_count, cand);
            } else if complete_count >= 3
                && entry.views >= MIN_REPLACE_THIRD_VIEWS
                && !learned(&primary[2].candidate)
            {
                // Takes the third place; the row it displaces moves to the second page.
                primary.insert(2, cand);
                keep_first_page_complete_rows(primary, raw_len, 3, page_size);
            } else {
                return ApplyOutcome::None;
            }
            primary.truncate(product_limit);
            ApplyOutcome::Inserted
        }
        CandidateResolutionKind::Exact => {
            let min_exact_views = if n_syl <= 2 {
                MIN_EXACT_2SYL_INSERT_VIEWS
            } else {
                MIN_EXACT_3PLUS_INSERT_VIEWS
            };
            if entry.views < min_exact_views {
                return ApplyOutcome::None;
            }
            let after_last_trusted_complete = primary
                .iter()
                .enumerate()
                .take_while(|(_, c)| c.consumed_input_bytes == raw_len)
                .filter(|(_, c)| c.candidate.source_role == LexiconLayerRole::Trusted)
                .map(|(idx, _)| idx + 1)
                .last()
                .unwrap_or(0);
            let insert_pos = page_size.max(after_last_trusted_complete);
            if primary.len() < page_size || insert_pos >= product_limit {
                return ApplyOutcome::None;
            }
            let pos = insert_pos.min(primary.len());
            primary.insert(pos, cand);
            primary.truncate(product_limit);
            ApplyOutcome::Inserted
        }
        CandidateResolutionKind::Completion => ApplyOutcome::None,
    }
}

/// Moves complete rows past `max_complete` on the first page to the start of the second page, so
/// the first page keeps rows that take part of the input; nothing is deleted.
fn keep_first_page_complete_rows(
    primary: &mut Vec<ProductDecodeCandidate>,
    raw_len: usize,
    max_complete: usize,
    page_size: usize,
) {
    let mut moved = Vec::new();
    let mut complete_seen = 0_usize;
    let mut idx = 0_usize;
    while idx < primary.len() && idx < page_size {
        if primary[idx].consumed_input_bytes == raw_len {
            complete_seen += 1;
            if complete_seen > max_complete {
                moved.push(primary.remove(idx));
                continue;
            }
        }
        idx += 1;
    }
    let at = page_size.min(primary.len());
    for (offset, row) in moved.into_iter().enumerate() {
        primary.insert(at + offset, row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_synthetic(rows: &[(&str, &str, &str, u32)]) -> Vec<u8> {
        use std::collections::BTreeMap;
        let mut by_key: BTreeMap<&str, Vec<(&str, &str, u32)>> = BTreeMap::new();
        for &(raw, term, py, views) in rows {
            by_key.entry(raw).or_default().push((term, py, views));
        }
        let mut blob = Vec::new();
        let mut key_recs = Vec::new();
        let mut entry_recs = Vec::new();
        let mut first_entry = 0_u32;
        for (raw, entries) in &by_key {
            let rk_off = blob.len() as u32;
            blob.extend_from_slice(raw.as_bytes());
            key_recs.extend_from_slice(&rk_off.to_le_bytes());
            key_recs.extend_from_slice(&(raw.len() as u16).to_le_bytes());
            key_recs.extend_from_slice(&(entries.len() as u16).to_le_bytes());
            key_recs.extend_from_slice(&first_entry.to_le_bytes());
            for &(term, py, views) in entries {
                let t_off = blob.len() as u32;
                blob.extend_from_slice(term.as_bytes());
                let p_off = blob.len() as u32;
                blob.extend_from_slice(py.as_bytes());
                entry_recs.extend_from_slice(&t_off.to_le_bytes());
                entry_recs.extend_from_slice(&(term.len() as u16).to_le_bytes());
                entry_recs.extend_from_slice(&p_off.to_le_bytes());
                entry_recs.extend_from_slice(&(py.len() as u16).to_le_bytes());
                entry_recs.extend_from_slice(&views.to_le_bytes());
                first_entry += 1;
            }
        }
        let blob_off = (HEADER_LEN + key_recs.len() + entry_recs.len()) as u32;
        let mut body = Vec::new();
        body.extend_from_slice(&key_recs);
        body.extend_from_slice(&entry_recs);
        body.extend_from_slice(&blob);
        let crc = crc32_ieee(&body);
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(by_key.len() as u32).to_le_bytes());
        out.extend_from_slice(&first_entry.to_le_bytes());
        out.extend_from_slice(&blob_off.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn binary_loads_from_file_and_missing_or_malformed_bytes_fail_closed() {
        let directory = std::env::temp_dir().join(format!(
            "cnime-world-names-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        assert!(WorldNamesIndex::load_from_path(&directory.join("missing.bin")).is_err());

        let valid = encode_synthetic(&[
            ("laihuiyuan", "赖惠员", "lai hui yuan", 15_000),
            ("zhuyu", "逐玉", "zhu yu", 10_000),
        ]);
        let path = directory.join("cnime-world-names.bin");
        std::fs::write(&path, &valid).unwrap();
        let index = WorldNamesIndex::load_from_path(&path).expect("valid world-names file loads");
        assert_eq!(index.key_count, 2);
        assert_eq!(index.lookup("zhuyu")[0].term, "逐玉");

        assert!(WorldNamesIndex::from_bytes(b"BAD".to_vec()).is_none());
        let mut corrupt = valid;
        let last = corrupt.len() - 1;
        corrupt[last] ^= 0xFF;
        std::fs::write(&path, &corrupt).unwrap();
        assert!(WorldNamesIndex::load_from_path(&path).is_err());
        assert!(WorldNamesIndex::from_bytes(corrupt).is_none());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn non_locking_insertion_respects_complete_cap_and_existing_top_rows() {
        let bytes = encode_synthetic(&[("laihuiyuan", "赖惠员", "lai hui yuan", 15_000)]);
        let index = WorldNamesIndex::from_bytes(bytes).unwrap();
        let make = |term: &str, consumed: usize| ProductDecodeCandidate {
            candidate: Candidate {
                stable_id: stable_candidate_id(term, "lai hui yuan"),
                term: term.into(),
                pinyin: "lai hui yuan".into(),
                weight: 10.0,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables: 3,
                    total_syllables: 3,
                },
                terms: vec![term.into()],
                term_pinyin: vec!["lai hui yuan".into()],
            },
            consumed_input_bytes: consumed,
            subtitle: None,
        };
        let run = |kind: CandidateResolutionKind,
                   learned: &dyn Fn(&Candidate) -> bool,
                   primary: &mut Vec<ProductDecodeCandidate>| {
            apply(
                &index,
                "laihuiyuan",
                "",
                kind,
                DecodeResolutionKind::Decoded,
                0,
                false,
                Promotion::None,
                learned,
                None,
                8,
                5,
                primary,
            )
        };
        let nothing_learned = |_: &Candidate| false;
        let mut primary = vec![make("来会员", 10), make("来", 3)];
        let outcome = run(CandidateResolutionKind::Decoded, &nothing_learned, &mut primary);
        assert_eq!(outcome, ApplyOutcome::Inserted);
        let texts: Vec<&str> = primary.iter().map(|c| c.candidate.term.as_str()).collect();
        assert_eq!(texts, ["来会员", "赖惠员", "来"]);

        // With 3 complete rows and high views the name takes the third place; the row it
        // displaces moves to the second page instead of being deleted.
        let mut full3 = vec![
            make("来会员", 10),
            make("来回源", 10),
            make("来回园", 10),
            make("来", 3),
            make("莱", 3),
            make("赖", 3),
        ];
        let outcome2 = run(CandidateResolutionKind::Decoded, &nothing_learned, &mut full3);
        assert_eq!(outcome2, ApplyOutcome::Inserted);
        let texts: Vec<&str> = full3.iter().map(|c| c.candidate.term.as_str()).collect();
        assert_eq!(texts, ["来会员", "来回源", "赖惠员", "来", "莱", "来回园", "赖"]);

        // A third row the user chose is not displaced.
        let mut learned_third = vec![
            make("来会员", 10),
            make("来回源", 10),
            make("来回园", 10),
            make("来", 3),
        ];
        let chose_laihuiyuan = |candidate: &Candidate| candidate.term == "来回园";
        assert_eq!(
            run(CandidateResolutionKind::Decoded, &chose_laihuiyuan, &mut learned_third),
            ApplyOutcome::None
        );

        // A first row that takes only part of the input never yields its place to a name.
        let mut partial_first = vec![make("来", 3), make("来会员", 10)];
        assert_eq!(
            run(CandidateResolutionKind::Decoded, &nothing_learned, &mut partial_first),
            ApplyOutcome::None
        );

        // A name sharing its reading with a dictionary word waits on the second page.
        let mut exact = vec![
            make("来会员", 10),
            make("来回源", 10),
            make("来", 3),
            make("莱", 3),
            make("赖", 3),
            make("籁", 3),
        ];
        assert_eq!(
            run(CandidateResolutionKind::Exact, &nothing_learned, &mut exact),
            ApplyOutcome::Inserted
        );
        assert_eq!(exact[5].candidate.term, "赖惠员");

        // A name the user chose before becomes the first, unless the first is the user's choice.
        let chose_name = |candidate: &Candidate| candidate.term == "赖惠员";
        let mut composed = vec![make("来会员", 10), make("来", 3)];
        assert_eq!(
            run(CandidateResolutionKind::Decoded, &chose_name, &mut composed),
            ApplyOutcome::Promoted
        );
        assert_eq!(composed[0].candidate.term, "赖惠员");
        let chose_both = |candidate: &Candidate| matches!(candidate.term.as_str(), "赖惠员" | "来会员");
        let mut corrected_back = vec![make("来会员", 10), make("来", 3)];
        assert_eq!(
            run(CandidateResolutionKind::Decoded, &chose_both, &mut corrected_back),
            ApplyOutcome::Inserted
        );
        assert_eq!(corrected_back[0].candidate.term, "来会员");
    }

    #[test]
    fn exact_world_name_respects_tiered_views_and_defers_past_trusted_complete_words() {
        let idx = WorldNamesIndex::from_bytes(encode_synthetic(&[
            ("jishi", "祭弑", "ji shi", 3_000),
            ("mashi", "马氏", "ma shi", 15_000),
            ("sanziming", "三子名", "san zi ming", 4_999),
            ("sangaoming", "三高名", "san gao ming", 5_000),
        ]))
        .unwrap();
        let make_trusted = |term: &str, pinyin: &str, consumed: usize| ProductDecodeCandidate {
            candidate: Candidate {
                stable_id: stable_candidate_id(term, pinyin),
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight: 50_000.0,
                score_kind: CandidateScoreKind::LexiconFrequency,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables: 2,
                    total_syllables: 2,
                },
                terms: vec![term.to_owned()],
                term_pinyin: vec![pinyin.to_owned()],
            },
            consumed_input_bytes: consumed,
            subtitle: None,
        };
        let nothing_learned = |_: &Candidate| false;

        // 1. 2-syllable Exact entry below 10_000 views (`祭弑`, views=3_000) must NOT insert at #6.
        let mut jishi = vec![
            make_trusted("及时", "ji shi", 5),
            make_trusted("即使", "ji shi", 5),
            make_trusted("既是", "ji shi", 5),
            make_trusted("计时", "ji shi", 5),
            make_trusted("即时", "ji shi", 5),
            make_trusted("技师", "ji shi", 5),
            make_trusted("急事", "ji shi", 5),
        ];
        let out_jishi = apply(
            &idx,
            "jishi",
            "",
            CandidateResolutionKind::Exact,
            DecodeResolutionKind::Exact,
            0,
            false,
            Promotion::None,
            nothing_learned,
            None,
            12,
            5,
            &mut jishi,
        );
        assert_eq!(out_jishi, ApplyOutcome::None);
        assert!(jishi.iter().all(|c| c.candidate.term != "祭弑"));

        // 2. High-view 2-syllable Exact entry (>= 10_000) still defers AFTER all Trusted complete words.
        let mut mashi = vec![
            make_trusted("马市", "ma shi", 5),
            make_trusted("马诗", "ma shi", 5),
            make_trusted("麻石", "ma shi", 5),
            make_trusted("码诗", "ma shi", 5),
            make_trusted("玛石", "ma shi", 5),
            make_trusted("马师", "ma shi", 5),
            make_trusted("马石", "ma shi", 5),
            make_trusted("马", "ma", 2),
        ];
        let out_mashi = apply(
            &idx,
            "mashi",
            "",
            CandidateResolutionKind::Exact,
            DecodeResolutionKind::Exact,
            0,
            false,
            Promotion::None,
            nothing_learned,
            None,
            12,
            5,
            &mut mashi,
        );
        assert_eq!(out_mashi, ApplyOutcome::Inserted);
        assert_eq!(
            mashi[7].candidate.term, "马氏",
            "Exact world name must land after all 7 Trusted complete words, never at index 5"
        );

        // 3. 3-syllable Exact entry requires >= 5_000 views (`4_999` rejected, `5_000` accepted).
        let mut s_low = vec![
            make_trusted("三子名一", "san zi ming", 9),
            make_trusted("三", "san", 3),
            make_trusted("散", "san", 3),
            make_trusted("伞", "san", 3),
            make_trusted("叁", "san", 3),
            make_trusted("飒", "san", 3),
        ];
        assert_eq!(
            apply(
                &idx,
                "sanziming",
                "",
                CandidateResolutionKind::Exact,
                DecodeResolutionKind::Exact,
                0,
                false,
                Promotion::None,
                nothing_learned,
                None,
                10,
                5,
                &mut s_low,
            ),
            ApplyOutcome::None
        );
        let mut s_ok = vec![
            make_trusted("三高名一", "san gao ming", 10),
            make_trusted("三", "san", 3),
            make_trusted("散", "san", 3),
            make_trusted("伞", "san", 3),
            make_trusted("叁", "san", 3),
            make_trusted("飒", "san", 3),
        ];
        assert_eq!(
            apply(
                &idx,
                "sangaoming",
                "",
                CandidateResolutionKind::Exact,
                DecodeResolutionKind::Exact,
                0,
                false,
                Promotion::None,
                nothing_learned,
                None,
                10,
                5,
                &mut s_ok,
            ),
            ApplyOutcome::Inserted
        );
        assert_eq!(s_ok[5].candidate.term, "三高名");

        // 4. Interleaved RecallOnly in complete prefix (`[T0, R1, T2..T5]`) must still defer
        //    past the last Trusted complete row (index 6, not count 5).
        let make_recall = |term: &str, pinyin: &str, consumed: usize| ProductDecodeCandidate {
            candidate: Candidate {
                stable_id: stable_candidate_id(term, pinyin),
                term: term.to_owned(),
                pinyin: pinyin.to_owned(),
                weight: 200.0,
                score_kind: CandidateScoreKind::LexiconFrequency,
                source_role: LexiconLayerRole::RecallOnly,
                lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables: pinyin.split_ascii_whitespace().count(),
                    total_syllables: pinyin.split_ascii_whitespace().count(),
                },
                terms: vec![term.to_owned()],
                term_pinyin: vec![pinyin.to_owned()],
            },
            consumed_input_bytes: consumed,
            subtitle: None,
        };
        let mut s_interleaved = vec![
            make_trusted("马市一", "ma shi", 5),
            make_recall("马石", "ma shi", 5),
            make_trusted("马市二", "ma shi", 5),
            make_trusted("马市三", "ma shi", 5),
            make_trusted("马市四", "ma shi", 5),
            make_trusted("马市五", "ma shi", 5),
            make_trusted("马", "ma", 2),
        ];
        assert_eq!(
            apply(
                &idx,
                "mashi",
                "",
                CandidateResolutionKind::Exact,
                DecodeResolutionKind::Exact,
                0,
                false,
                Promotion::None,
                nothing_learned,
                None,
                12,
                5,
                &mut s_interleaved,
            ),
            ApplyOutcome::Inserted
        );
        assert_eq!(s_interleaved[5].candidate.term, "马市五");
        assert_eq!(s_interleaved[6].candidate.term, "马氏");

        // 5. Disabled bypass guard (`enabled = false` / `WORLD_NAMES_OFF`): no global atomic mutation race.
        let mut s_off = vec![make_trusted("马市", "ma shi", 5); 6];
        let out_off = apply_with_enabled(
            false,
            &idx,
            "mashi",
            "",
            CandidateResolutionKind::Exact,
            DecodeResolutionKind::Exact,
            0,
            false,
            Promotion::None,
            nothing_learned,
            None,
            12,
            5,
            &mut s_off,
        );
        assert_eq!(out_off, ApplyOutcome::None);
    }
}
